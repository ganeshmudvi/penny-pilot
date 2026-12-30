//! CSV and PDF statement import: detect, map, stage, review, commit, undo.
//! Nothing reaches `transactions` until the user commits a reviewed batch, and a committed batch can be undone.
//! Uploaded files are parsed in memory and never stored; only the staged rows are kept.

use std::collections::HashMap;

use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    balances::{self, Ends},
    error::{AppError, AppResult},
    AppState,
};

const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
const MAX_ROWS: usize = 20_000;

// ---------- Decoding and CSV parsing ----------

const CP1252_HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

/// UTF-8 (with or without BOM), UTF-16 (BOM), otherwise Windows-1252.
pub fn decode(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    for (bom, be) in [([0xFF, 0xFE], false), ([0xFE, 0xFF], true)] {
        if let Some(rest) = bytes.strip_prefix(&bom) {
            let units: Vec<u16> = rest
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| {
                    if be {
                        u16::from_be_bytes([c[0], c[1]])
                    } else {
                        u16::from_le_bytes([c[0], c[1]])
                    }
                })
                .collect();
            return String::from_utf16_lossy(&units);
        }
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9F => CP1252_HIGH[(b - 0x80) as usize],
                _ => b as char,
            })
            .collect(),
    }
}

/// Reject files that are clearly not CSV text, with a message that says what to do instead.
pub fn sniff(bytes: &[u8]) -> AppResult<()> {
    if bytes.is_empty() {
        return Err(AppError::BadRequest(
            "That file is empty. Download the statement again and retry.".into(),
        ));
    }
    if bytes.starts_with(b"%PDF") {
        return Err(AppError::BadRequest(
            "That looks like a PDF. PDF statements aren't supported yet. Most banks also offer a CSV download in the same place.".into(),
        ));
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        return Err(AppError::BadRequest(
            "That looks like an Excel file. Save it as CSV first (File, Save As, CSV) and upload that.".into(),
        ));
    }
    let head = &bytes[..bytes.len().min(4096)];
    let utf16 = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
    if !utf16 && head.contains(&0) {
        return Err(AppError::BadRequest(
            "That doesn't look like a text file. Upload the CSV your bank provides.".into(),
        ));
    }
    Ok(())
}

pub fn detect_delimiter(text: &str) -> char {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(15)
        .collect();
    let mut best = (',', 0usize);
    for d in [',', ';', '\t', '|'] {
        let counts: Vec<usize> = lines.iter().map(|l| l.matches(d).count()).collect();
        let max = counts.iter().copied().max().unwrap_or(0);
        if max == 0 {
            continue;
        }
        // Favor the delimiter that appears the same number of times on most lines.
        let modal = counts.iter().filter(|&&c| c == max).count();
        let score = max * modal;
        if score > best.1 {
            best = (d, score);
        }
    }
    best.0
}

/// RFC 4180-style parser: quoted fields, doubled quotes, embedded delimiters and newlines.
pub fn parse_csv(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows = vec![];
    let mut row: Vec<String> = vec![];
    let mut field = String::new();
    let mut in_q = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_q {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_q = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            in_q = true;
        } else if c == delim {
            row.push(field.trim().to_string());
            field = String::new();
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(field.trim().to_string());
            field = String::new();
            if row.iter().any(|f| !f.is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            field.push(c);
        }
    }
    row.push(field.trim().to_string());
    if row.iter().any(|f| !f.is_empty()) {
        rows.push(row);
    }
    rows
}

// ---------- Mapping and value parsing ----------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Mapping {
    /// Zero-based index of the header row (rows above it are preamble and ignored).
    pub header_row: usize,
    pub date_col: usize,
    pub description_col: usize,
    pub amount_col: Option<usize>,
    pub debit_col: Option<usize>,
    pub credit_col: Option<usize>,
    pub reference_col: Option<usize>,
    /// A column that says "Cr" for money in; blank or "Dr" means money out (used with one unsigned amount column,
    /// as in many credit card statements).
    #[serde(default)]
    pub indicator_col: Option<usize>,
    /// dmy | mdy | ymd
    pub date_format: String,
    /// "." or ","
    pub decimal: String,
    /// Flip the sign (card statements often list purchases as positive).
    pub invert: bool,
    /// Fingerprint of the header row this mapping was made for; a saved mapping is reused only on the same layout.
    #[serde(default)]
    pub signature: Option<String>,
}

fn header_signature(header: &[String]) -> String {
    let joined = header
        .iter()
        .map(|h| h.to_lowercase())
        .collect::<Vec<_>>()
        .join("\u{1f}");
    format!("{:x}", Sha256::digest(joined.as_bytes()))
}

fn find_col(header: &[String], keys: &[&str]) -> Option<usize> {
    header.iter().position(|h| {
        let h = h.to_lowercase();
        keys.iter().any(|k| h.contains(k))
    })
}

/// Like `find_col`, but earlier keys win ("description" beats "name" even if "name" sits further left).
fn find_col_prio(header: &[String], keys: &[&str]) -> Option<usize> {
    keys.iter()
        .find_map(|k| header.iter().position(|h| h.to_lowercase().contains(k)))
}

/// The header is the first row that names a date column plus a description or amount column; failing that,
/// the first wide row that is followed by rows of a similar width.
fn find_header(rows: &[Vec<String>]) -> usize {
    let named = rows.iter().take(80).position(|r| {
        r.iter().filter(|c| !c.is_empty()).count() >= 3
            && find_col(r, &["date"]).is_some()
            && (find_col(
                r,
                &[
                    "description",
                    "narration",
                    "details",
                    "particulars",
                    "merchant",
                    "payee",
                ],
            )
            .is_some()
                || find_col(
                    r,
                    &["amount", "amt", "debit", "credit", "withdraw", "deposit"],
                )
                .is_some())
    });
    if let Some(i) = named {
        return i;
    }
    let widest = rows.iter().take(30).map(|r| r.len()).max().unwrap_or(0);
    rows.iter()
        .take(30)
        .position(|r| {
            r.len() >= 3.max(widest * 8 / 10) && r.iter().filter(|c| !c.is_empty()).count() >= 3
        })
        .unwrap_or(0)
}

pub fn guess_mapping(rows: &[Vec<String>]) -> Option<Mapping> {
    let header_row = find_header(rows);
    let header = rows.get(header_row)?;
    let date_col = find_col(header, &["date"])?;
    let description_col = find_col_prio(
        header,
        &[
            "description",
            "narration",
            "details",
            "particulars",
            "memo",
            "payee",
            "remarks",
            "merchant",
            "name",
        ],
    )
    .or_else(|| (0..header.len()).find(|&i| i != date_col))?;
    let debit = find_col(header, &["debit", "withdraw", "money out", "paid out"]);
    let credit = find_col(header, &["credit", "deposit", "money in", "paid in"]);
    let amount = find_col(header, &["amount", "amt"]);
    let reference_col = find_col(
        header,
        &[
            "reference",
            "ref no",
            "ref.",
            "utr",
            "cheque",
            "transaction id",
            "txn id",
        ],
    );
    let sample: Vec<&str> = rows
        .iter()
        .skip(header_row + 1)
        .take(50)
        .filter_map(|r| r.get(date_col).map(|s| s.as_str()))
        .collect();
    let date_format = guess_date_format(&sample);
    let decimal = guess_decimal(rows, header_row, amount.or(debit).or(credit));
    // One column called "Debit / Credit" next to an amount column is a Cr/Dr marker, not two money columns.
    let mut indicator_col = None;
    let (debit, credit) = match (debit, credit, amount) {
        (Some(d), Some(c), Some(_)) if d == c => {
            indicator_col = Some(d);
            (None, None)
        }
        other => (other.0, other.1),
    };
    // The same marker under any other heading ("Type", "Dr/Cr"): known by what is in it.
    if let (None, Some(a)) = (indicator_col, amount) {
        if debit.is_none() || credit.is_none() {
            indicator_col = (0..header.len())
                .find(|&c| c != a && c != date_col && is_marker_col(rows, header_row, c));
        }
    }
    let (amount_col, debit_col, credit_col) = match (amount, debit, credit) {
        (_, Some(d), Some(c)) => (None, Some(d), Some(c)),
        (Some(a), _, _) => (Some(a), None, None),
        (None, Some(d), None) => (Some(d), None, None),
        (None, None, Some(c)) => (Some(c), None, None),
        _ => return None,
    };
    Some(Mapping {
        header_row,
        date_col,
        description_col,
        amount_col,
        debit_col,
        credit_col,
        reference_col,
        indicator_col,
        date_format,
        decimal,
        invert: false,
        signature: None,
    })
}

/// What a cell saying only "Cr" or "Dr" means: true for money in, false for money out.
fn marker(cell: &str) -> Option<bool> {
    match cell
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "cr" | "c" | "credit" | "credited" => Some(true),
        "dr" | "d" | "db" | "debit" | "debited" => Some(false),
        _ => None,
    }
}

/// The marker written after an amount in the same cell ("1,250.00 Cr").
fn amount_marker(cell: &str) -> Option<bool> {
    let c = cell.trim();
    let word = c.trim_start_matches(|ch: char| !ch.is_ascii_digit());
    marker(word.trim_start_matches(|ch: char| !ch.is_alphabetic()))
}

/// Every cell that isn't blank is a Cr/Dr marker, and there is at least one.
fn is_marker_col(rows: &[Vec<String>], header_row: usize, col: usize) -> bool {
    let (mut marked, mut other) = (0, 0);
    for r in rows.iter().skip(header_row + 1) {
        // Totals and footnotes under the table are narrower than its rows.
        match r.get(col).map(|c| c.trim()).filter(|c| !c.is_empty()) {
            Some(c) if marker(c).is_some() => marked += 1,
            Some(_) => other += 1,
            None => {}
        }
    }
    marked > 0 && other * 10 <= marked
}

/// Card statements often list purchases as plain positive numbers. When nothing in the file says which way the money
/// went, most rows being positive means those are the purchases.
fn lists_spending_as_positive(rows: &[Vec<String>], m: &Mapping, digits: u32) -> bool {
    let (Some(a), None) = (m.amount_col, m.indicator_col) else {
        return false;
    };
    let (mut plus, mut minus) = (0, 0);
    for r in rows.iter().skip(m.header_row + 1) {
        let cell = r.get(a).map(String::as_str).unwrap_or("");
        if parse_date(
            r.get(m.date_col).map(String::as_str).unwrap_or(""),
            &m.date_format,
        )
        .is_none()
        {
            continue;
        }
        if amount_marker(cell).is_some() {
            return false;
        }
        match parse_amount(cell, &m.decimal, digits) {
            Some(v) if v > 0 => plus += 1,
            Some(v) if v < 0 => minus += 1,
            _ => {}
        }
    }
    plus > minus
}

fn guess_decimal(rows: &[Vec<String>], header_row: usize, col: Option<usize>) -> String {
    let Some(col) = col else { return ".".into() };
    let (mut comma, mut dot) = (0, 0);
    for r in rows.iter().skip(header_row + 1).take(50) {
        let s = r.get(col).map(|s| s.as_str()).unwrap_or("");
        // "1.234,56" or "12,5": the last separator is the decimal one when followed by 1-2 digits at the end.
        let trimmed = s.trim_end_matches(|c: char| !c.is_ascii_digit());
        let b = trimmed.as_bytes();
        let n = b.len();
        let tail = |ch: u8| (n >= 3 && b[n - 3] == ch) || (n >= 2 && b[n - 2] == ch);
        if tail(b',') {
            comma += 1;
        } else if tail(b'.') {
            dot += 1;
        }
    }
    if comma > dot {
        ",".into()
    } else {
        ".".into()
    }
}

fn guess_date_format(samples: &[&str]) -> String {
    let (mut first_gt12, mut second_gt12, mut ymd) = (false, false, false);
    for s in samples {
        let parts: Vec<&str> = s
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            if parts[0].len() == 4 {
                ymd = true;
            } else if let (Ok(a), Ok(b)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
                first_gt12 |= a > 12;
                second_gt12 |= b > 12;
            }
        }
    }
    if ymd {
        "ymd".into()
    } else if second_gt12 && !first_gt12 {
        "mdy".into()
    } else {
        // Day-first is the more common convention worldwide; ambiguous files are surfaced in the preview.
        "dmy".into()
    }
}

/// True when every sampled date is valid in both day-first and month-first readings.
fn date_ambiguous(samples: &[&str]) -> bool {
    let mut any = false;
    for s in samples {
        let parts: Vec<&str> = s
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 && parts[0].len() <= 2 {
            if let (Ok(a), Ok(b)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
                if a > 12 || b > 12 {
                    return false;
                }
                if a != b {
                    any = true;
                }
            }
        }
    }
    any
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Drops a time-of-day from a date cell ("2026-01-05T10:30:00Z", "05 Dec 2026 10:30", "Dec 5, 2026 3:04 PM"),
/// keeping every other word, so month names and years survive.
fn strip_time(s: &str) -> String {
    if !s.contains(':') {
        return s.to_string();
    }
    // ISO: the T between the date and the time.
    if let Some(i) = s.find('T') {
        let b = s.as_bytes();
        if i > 0 && b[i - 1].is_ascii_digit() && b.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
            return s[..i].to_string();
        }
    }
    s.split_whitespace()
        .filter(|t| {
            let low = t.to_ascii_lowercase();
            !t.contains(':') && low != "am" && low != "pm" && low != "utc" && low != "gmt"
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_date(raw: &str, fmt: &str) -> Option<NaiveDate> {
    let s = strip_time(raw.trim());
    let s = s.as_str();
    let mut nums: Vec<u32> = vec![];
    let mut month_name: Option<u32> = None;
    let mut tokens: Vec<String> = vec![];
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let mut order: Vec<char> = vec![];
    for t in &tokens {
        if let Ok(n) = t.parse::<u32>() {
            nums.push(n);
            order.push(if t.len() == 4 { 'y' } else { 'n' });
        } else if t.len() >= 3 {
            let low = t.to_lowercase();
            if let Some(i) = MONTHS.iter().position(|m| low.starts_with(m)) {
                month_name = Some(i as u32 + 1);
                order.push('m');
            }
        }
    }
    let year_of = |y: u32| if y < 100 { 2000 + y as i32 } else { y as i32 };
    if let Some(m) = month_name {
        // 05 Dec 2026 / Dec 5, 2026 / 2026-Dec-05
        let others: Vec<(usize, u32)> = order
            .iter()
            .enumerate()
            .filter(|(_, c)| **c != 'm')
            .map(|(i, _)| i)
            .zip(nums.iter().copied())
            .collect();
        if others.len() != 2 {
            return None;
        }
        let (a, b) = (others[0].1, others[1].1);
        let (d, y) = if order.first() == Some(&'y') || a > 31 {
            (b, a)
        } else {
            (a, b)
        };
        return NaiveDate::from_ymd_opt(year_of(y), m, d)
            .filter(|d| (1970..=2100).contains(&d.year()));
    }
    if nums.len() != 3 {
        return None;
    }
    let (y, m, d) = match fmt {
        "ymd" => (nums[0], nums[1], nums[2]),
        "mdy" => (nums[2], nums[0], nums[1]),
        _ => (nums[2], nums[1], nums[0]),
    };
    let date = NaiveDate::from_ymd_opt(year_of(y), m, d)?;
    (1970..=2100).contains(&date.year()).then_some(date)
}

/// Parses "1,234.56", "(1,234.56)", "1.234,56", "₹ 500 Dr", "12.50-" into signed minor units.
/// Returns None when the text is not an amount; Some(0) for an empty cell.
pub fn parse_amount(raw: &str, decimal: &str, digits: u32) -> Option<i64> {
    let mut s = raw.trim().to_string();
    if s.is_empty() || s == "-" {
        return Some(0);
    }
    let lower = s.to_lowercase();
    let mut neg = false;
    if lower.ends_with("dr") || lower.ends_with("dr.") || lower.ends_with(" d") {
        neg = true;
    }
    if s.contains('(') && s.contains(')') {
        neg = true;
    }
    if s.contains(['-', '\u{2212}', '\u{2013}']) {
        neg = true;
    }
    let dec = if decimal == "," { ',' } else { '.' };
    let mut cleaned = String::new();
    for c in s.drain(..) {
        if c.is_ascii_digit() || c == dec {
            cleaned.push(c);
        }
    }
    if cleaned.is_empty() || cleaned.matches(dec).count() > 1 {
        return None;
    }
    let (int_part, frac_part) = match cleaned.split_once(dec) {
        Some((i, f)) => (i.to_string(), f.to_string()),
        None => (cleaned, String::new()),
    };
    if frac_part.len() > digits as usize && frac_part[digits as usize..].chars().any(|c| c != '0') {
        return None; // more precision than the currency allows
    }
    let mut frac = frac_part;
    frac.truncate(digits as usize);
    while frac.len() < digits as usize {
        frac.push('0');
    }
    let int: i64 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().ok()?
    };
    let minor = int
        .checked_mul(10i64.pow(digits))?
        .checked_add(if frac.is_empty() {
            0
        } else {
            frac.parse().ok()?
        })?;
    if minor > 100_000_000_000_000 {
        return None; // beyond the app-wide money cap
    }
    Some(if neg { -minor } else { minor })
}

/// True when `kw` appears in `text` starting at a word boundary (so "shell" doesn't match "shellfish"
/// and "rent" doesn't match "current").
fn contains_word(text: &str, kw: &str) -> bool {
    text.match_indices(kw).any(|(i, _)| {
        let before_ok = text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after = text[i + kw.len()..].chars().next();
        // Allow plural/trailing letters only for the first word boundary check: require boundary before.
        before_ok && after.is_none_or(|c| !c.is_alphabetic() || kw.len() >= 6)
    })
}

/// Cleans noisy bank descriptions into something readable.
pub fn normalize_payee(desc: &str) -> String {
    let mut parts: Vec<String> = desc
        .split(['/', '|', '*', '-', '_'])
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    const NOISE: [&str; 14] = [
        "upi", "neft", "imps", "rtgs", "pos", "ach", "ecom", "atm", "debit", "credit", "card",
        "payment", "purchase", "txn",
    ];
    parts.retain(|p| {
        let low = p.to_lowercase();
        let digits = p.chars().filter(|c| c.is_ascii_digit()).count();
        !NOISE.contains(&low.as_str()) && digits * 2 < p.chars().count().max(1)
    });
    // "PAYMENT FROM PHONE" is the app's remark and "shop@bank" an address: neither names who was paid, so they only count
    // when there is nothing better.
    const FILLER: [&str; 10] = [
        "from", "to", "by", "via", "for", "phone", "mobile", "app", "using", "transfer",
    ];
    let names: Vec<String> = parts
        .iter()
        .filter(|p| {
            !p.contains('@')
                && !p.split_whitespace().all(|w| {
                    let low = w.to_lowercase();
                    NOISE.contains(&low.as_str()) || FILLER.contains(&low.as_str())
                })
        })
        .cloned()
        .collect();
    if !names.is_empty() {
        parts = names;
    }
    let best = parts
        .into_iter()
        .max_by_key(|p| p.chars().filter(|c| c.is_alphabetic()).count());
    let base = best.unwrap_or_else(|| desc.trim().to_string());
    let kept: Vec<&str> = base
        .split_whitespace()
        .filter(|w| {
            let digits = w.chars().filter(|c| c.is_ascii_digit()).count();
            !NOISE.contains(&w.to_lowercase().as_str()) && digits * 2 < w.chars().count().max(1)
        })
        .collect();
    let base = if kept.is_empty() {
        base.clone()
    } else {
        kept.join(" ")
    };
    let words: Vec<String> = base
        .split_whitespace()
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                Some(f)
                    if w.chars().all(|c| !c.is_lowercase())
                        || w.chars().all(|c| !c.is_uppercase()) =>
                {
                    f.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase()
                }
                _ => w.to_string(),
            }
        })
        .collect();
    let out = words.join(" ");
    out.chars().take(120).collect()
}

struct Parsed {
    date: NaiveDate,
    amount: i64,
    description: String,
    reference: Option<String>,
    /// The running balance printed beside it, if the file has one.
    balance: Option<i64>,
}

struct ParseOutcome {
    rows: Vec<Parsed>,
    /// (1-based row number in the file, reason)
    rejected: Vec<(usize, String)>,
}

fn apply_mapping(rows: &[Vec<String>], m: &Mapping, digits: u32) -> AppResult<ParseOutcome> {
    let need = |c: usize| c;
    let width = rows.get(m.header_row).map(|r| r.len()).unwrap_or(0);
    for c in [
        Some(m.date_col),
        Some(m.description_col),
        m.amount_col,
        m.debit_col,
        m.credit_col,
        m.reference_col,
        m.indicator_col,
    ]
    .into_iter()
    .flatten()
    {
        if need(c) >= width {
            return Err(AppError::BadRequest(
                "a mapped column is outside the file's columns; check the mapping".into(),
            ));
        }
    }
    if m.amount_col.is_none() && m.debit_col.is_none() && m.credit_col.is_none() {
        return Err(AppError::BadRequest(
            "choose an amount column, or debit and credit columns".into(),
        ));
    }
    if !["dmy", "mdy", "ymd"].contains(&m.date_format.as_str())
        || ![".", ","].contains(&m.decimal.as_str())
    {
        return Err(AppError::BadRequest(
            "date format or decimal separator is not valid".into(),
        ));
    }
    let mut out = ParseOutcome {
        rows: vec![],
        rejected: vec![],
    };
    let balance_col = rows.get(m.header_row).and_then(|h| {
        h.iter().position(|c| {
            let c = c.to_lowercase();
            contains_word(&c, "balance") || contains_word(&c, "bal")
        })
    });
    // "Cr" after some amounts and nothing after the rest: the rest are money out.
    let only_credits_marked = m.amount_col.is_some_and(|a| {
        let mut marks = rows
            .iter()
            .skip(m.header_row + 1)
            .filter_map(|r| amount_marker(r.get(a)?))
            .peekable();
        marks.peek().is_some() && marks.all(|cr| cr)
    });
    for (i, r) in rows.iter().enumerate().skip(m.header_row + 1) {
        let line = i + 1;
        let get = |c: usize| r.get(c).map(|s| s.as_str()).unwrap_or("");
        if r.iter().all(|c| c.is_empty()) {
            continue;
        }
        // A lone cell after data has started is a section title or footnote ("Reward Points Summary"): the table is over.
        if !out.rows.is_empty() && r.iter().filter(|c| !c.is_empty()).count() <= 1 {
            break;
        }
        let Some(date) = parse_date(get(m.date_col), &m.date_format) else {
            // Trailing totals / disclaimers have no date; skip quietly unless they look like data.
            if r.iter().filter(|c| !c.is_empty()).count() >= 3 {
                out.rejected.push((
                    line,
                    format!("couldn't read the date “{}”", get(m.date_col)),
                ));
            }
            continue;
        };
        let amount = if let Some(a) = m.amount_col {
            match parse_amount(get(a), &m.decimal, digits) {
                Some(v) => v,
                None => {
                    out.rejected
                        .push((line, format!("couldn't read the amount “{}”", get(a))));
                    continue;
                }
            }
        } else {
            let d = m
                .debit_col
                .map(|c| parse_amount(get(c), &m.decimal, digits))
                .unwrap_or(Some(0));
            let c = m
                .credit_col
                .map(|c| parse_amount(get(c), &m.decimal, digits))
                .unwrap_or(Some(0));
            match (d, c) {
                (Some(d), Some(c)) => c.abs() - d.abs(),
                _ => {
                    out.rejected
                        .push((line, "couldn't read the debit or credit amount".into()));
                    continue;
                }
            }
        };
        let amount = match (
            m.indicator_col,
            m.amount_col.and_then(|a| amount_marker(get(a))),
        ) {
            (Some(ic), _) if marker(get(ic)) == Some(true) => amount.abs(),
            (Some(_), _) => -amount.abs(),
            // A marker beside the number is the bank's own word, so nothing flips it.
            (None, Some(true)) => amount.abs(),
            (None, Some(false)) => -amount.abs(),
            (None, None) if only_credits_marked => -amount.abs(),
            (None, None) if m.invert => -amount,
            (None, None) => amount,
        };
        if amount == 0 {
            continue;
        }
        let description = get(m.description_col).to_string();
        if description.is_empty() {
            out.rejected.push((line, "no description".into()));
            continue;
        }
        let reference = m
            .reference_col
            .map(get)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let balance = balance_col.and_then(|c| match get(c) {
            "" => None,
            v => parse_amount(v, &m.decimal, digits),
        });
        out.rows.push(Parsed {
            balance,
            date,
            amount,
            description,
            reference,
        });
    }
    Ok(out)
}

/// What the account held before the first row and after the last: from the running balance beside the rows when it is
/// complete, otherwise from the statement's summary.
fn statement_balances(rows: &[Parsed], ends: &Ends, digits: u32) -> (Option<i64>, Option<i64>) {
    let running: Option<Vec<(i64, i64)>> =
        rows.iter().map(|r| Some((r.amount, r.balance?))).collect();
    if let Some((o, c)) = running.and_then(|r| balances::from_running(&r)) {
        return (Some(o), Some(c));
    }
    let minor = |v: &Option<String>| parse_amount(v.as_deref()?, ".", digits);
    (minor(&ends.opening), minor(&ends.closing))
}

// ---------- Request plumbing ----------

#[derive(Deserialize)]
struct FileBody {
    content_b64: String,
    filename: Option<String>,
    account_id: Option<Uuid>,
    mapping: Option<Mapping>,
    /// Save this mapping for the account (default true).
    remember: Option<bool>,
    /// Only for password-protected PDF statements; used once in memory, never stored.
    password: Option<String>,
}

fn read_file(b64: &str) -> AppResult<(Vec<u8>, String)> {
    let bytes = STANDARD
        .decode(b64.trim())
        .map_err(|_| AppError::BadRequest("the file could not be read".into()))?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(AppError::BadRequest(
            "That file is over 20 MB. Download a shorter date range and try again.".into(),
        ));
    }
    sniff(&bytes)?;
    if decode(&bytes).contains('\0') {
        return Err(AppError::BadRequest("That file contains NUL characters, so it isn't plain CSV text. Re-export it from your bank.".into()));
    }
    let hash = format!("{:x}", Sha256::digest(&bytes));
    Ok((bytes, hash))
}

/// Some card issuers export rows joined with the three characters `~|~` (and pad every line with commas, which
/// also appear inside amounts like 1,23,456.00). Turns such a file into tab-separated text, or None if it isn't one.
fn normalize_tilde(text: &str) -> Option<String> {
    if text.matches("~|~").count() < 6 {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let l = line.replace("~|~", "\t");
        out.push_str(l.trim_end_matches([',', ' ', '\t']));
        out.push('\n');
    }
    Some(out)
}

/// Waits (briefly) for one of the few concurrent PDF/Excel parsing slots.
async fn parse_slot() -> AppResult<tokio::sync::SemaphorePermit<'static>> {
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::guard::parse_permits().acquire(),
    )
    .await
    .map_err(|_| {
        AppError::BadRequest(
            "Several statements are being read right now. Please try again in a minute.".into(),
        )
    })?
    .map_err(|e| AppError::Internal(e.to_string()))
}

/// A statement read into rows.
struct Loaded {
    rows: Vec<Vec<String>>,
    hash: String,
    is_pdf: bool,
    /// The balances it prints about itself, outside its table.
    ends: Ends,
    /// Its text, line by line, for what a card bill says about itself.
    lines: Vec<String>,
}

fn row_lines(rows: &[Vec<String>]) -> Vec<String> {
    rows.iter()
        .map(|r| r.join(" ").replace(['\n', '\r'], " "))
        .collect()
}

fn ends_in(lines: &[String]) -> Ends {
    balances::find(lines.iter().map(String::as_str))
}

/// Reads an uploaded statement (CSV, Excel, text or PDF).
async fn load_rows(b: &FileBody) -> AppResult<Loaded> {
    let raw = STANDARD
        .decode(b.content_b64.trim())
        .map_err(|_| AppError::BadRequest("the file could not be read".into()))?;
    // Excel workbooks (.xls is an OLE file, .xlsx a zip) become rows directly.
    if raw.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) || raw.starts_with(b"PK\x03\x04") {
        if raw.len() > MAX_FILE_BYTES {
            return Err(AppError::BadRequest(
                "That file is over 20 MB. Download a shorter date range and try again.".into(),
            ));
        }
        let hash = format!("{:x}", Sha256::digest(&raw));
        crate::sheets::check_xlsx_size(&raw).map_err(|m| AppError::BadRequest(m.into()))?;
        let unreadable = || {
            AppError::BadRequest(
                "That Excel file couldn't be opened, or it has no rows. If it's password-protected, save an unprotected copy, or download the statement as CSV.".into(),
            )
        };
        let permit = parse_slot().await?;
        let task = tokio::task::spawn_blocking(move || {
            let r = crate::sheets::excel_rows(&raw, MAX_ROWS + 1000);
            drop(permit);
            r
        });
        let rows = tokio::time::timeout(std::time::Duration::from_secs(40), task)
            .await
            .map_err(|_| {
                AppError::BadRequest(
                    "That Excel file took too long to read. Try a shorter date range, or a CSV download."
                        .into(),
                )
            })?
            .map_err(|_| unreadable())?
            .ok_or_else(unreadable)?;
        let lines = row_lines(&rows);
        return Ok(Loaded {
            ends: ends_in(&lines),
            lines,
            rows,
            hash,
            is_pdf: false,
        });
    }
    if !raw.starts_with(b"%PDF") {
        let (bytes, hash) = read_file(&b.content_b64)?;
        let text = decode(&bytes);
        let is_pdf = false;
        if let Some(rows) = crate::sheets::fixed_width_rows(&text) {
            let lines: Vec<String> = text.lines().map(String::from).collect();
            return Ok(Loaded {
                ends: ends_in(&lines),
                lines,
                rows,
                hash,
                is_pdf,
            });
        }
        let rows = match normalize_tilde(&text) {
            Some(t) => parse_csv(&t, '\t'),
            None => parse_csv(&text, detect_delimiter(&text)),
        };
        let lines = row_lines(&rows);
        return Ok(Loaded {
            ends: ends_in(&lines),
            lines,
            rows,
            hash,
            is_pdf,
        });
    }
    if raw.len() > MAX_FILE_BYTES {
        return Err(AppError::BadRequest(
            "That file is over 20 MB. Download a shorter date range and try again.".into(),
        ));
    }
    let hash = format!("{:x}", Sha256::digest(&raw));
    let password = b.password.clone().filter(|p| !p.is_empty());
    let permit = parse_slot().await?;
    let task = tokio::task::spawn_blocking(move || {
        let r = crate::pdfstmt::extract_rows(&raw, password.as_deref());
        drop(permit);
        r
    });
    let res = tokio::time::timeout(std::time::Duration::from_secs(40), task)
        .await
        .map_err(|_| {
            AppError::BadRequest(
                "That PDF took too long to read. Try a shorter date range, or a CSV download."
                    .into(),
            )
        })?
        .map_err(|_| {
            AppError::BadRequest(
                "That PDF couldn't be read. Try downloading it again, or use the CSV option."
                    .into(),
            )
        })?;
    match res {
        Ok((rows, text)) if rows.len() > 1 => Ok(Loaded {
            rows,
            hash,
            is_pdf: true,
            ends: balances::find(text.lines()),
            lines: text.lines().map(String::from).collect(),
        }),
        Ok(_) => Err(AppError::BadRequest(
            "No transactions were found in that PDF. It may be a scan (an image of a page), which can't be read yet, or its layout may be unusual. Try the bank's CSV download.".into(),
        )),
        Err(crate::pdfstmt::PdfError::NeedPassword) => Err(AppError::BadRequest(
            "This PDF is password-protected. Enter its password to continue; it's used once and never stored.".into(),
        )),
        Err(crate::pdfstmt::PdfError::WrongPassword) => Err(AppError::BadRequest(
            "That password isn't right for this PDF. Banks often use a mix of your name and birth date, so check the email that came with the statement.".into(),
        )),
        Err(crate::pdfstmt::PdfError::Unreadable) => Err(AppError::BadRequest(
            "That PDF couldn't be read. Try downloading it again, or use the CSV option.".into(),
        )),
    }
}

#[derive(Serialize)]
struct Preview {
    source_kind: &'static str,
    delimiter: String,
    rows: Vec<Vec<String>>,
    total_rows: usize,
    mapping: Option<Mapping>,
    mapping_source: &'static str,
    date_ambiguous: bool,
    already_imported: Option<ImportedBefore>,
    /// It reads like a credit card bill, which does not belong in a bank account.
    card_bill: bool,
}

#[derive(Serialize, FromRow)]
struct ImportedBefore {
    filename: String,
    account_id: Uuid,
    account_name: String,
    committed_at: Option<chrono::DateTime<chrono::Utc>>,
}

async fn account_digits(state: &AppState, uid: Uuid, account_id: Uuid) -> AppResult<(String, u32)> {
    let row: Option<(String, i16)> = sqlx::query_as(
        "SELECT a.currency, c.minor_digits FROM accounts a JOIN currencies c ON c.code = a.currency
         WHERE a.id = $1 AND a.user_id = $2 AND NOT a.archived",
    )
    .bind(account_id)
    .bind(uid)
    .fetch_optional(&state.db)
    .await?;
    let (c, d) = row
        .ok_or_else(|| AppError::BadRequest("choose one of your accounts to import into".into()))?;
    Ok((c, d as u32))
}

async fn preview(
    State(state): State<AppState>,
    user: AuthUser,
    Json(b): Json<FileBody>,
) -> AppResult<Json<Preview>> {
    let Loaded {
        rows,
        hash,
        is_pdf,
        lines,
        ..
    } = load_rows(&b).await?;
    let card_bill = balances::bill(lines.iter().map(String::as_str), 2).is_bill;
    let delim = ',';
    if rows.len() < 2 {
        return Err(AppError::BadRequest(
            "That file has no rows to import. Check that it's the statement, not a summary.".into(),
        ));
    }
    let mut mapping = None;
    let mut source = "none";
    if let Some(aid) = b.account_id {
        let saved: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT mapping FROM import_mappings WHERE user_id = $1 AND account_id = $2",
        )
        .bind(user.id)
        .bind(aid)
        .fetch_optional(&state.db)
        .await?;
        if let Some(m) = saved.and_then(|v| serde_json::from_value::<Mapping>(v).ok()) {
            // A saved mapping only applies if the file still has those columns.
            if rows
                .get(m.header_row)
                .is_some_and(|h| m.signature.as_deref() == Some(header_signature(h).as_str()))
            {
                mapping = Some(m);
                source = "saved";
            }
        }
    }
    let guessed = guess_mapping(&rows);
    if mapping.is_none() {
        if guessed.is_some() {
            source = "guessed";
        }
        mapping = guessed.clone();
        if let (Some(m), Some(aid)) = (mapping.as_mut(), b.account_id) {
            let digits: Option<i16> = sqlx::query_scalar(
                "SELECT c.minor_digits FROM accounts a JOIN currencies c ON c.code = a.currency
                 WHERE a.id = $1 AND a.user_id = $2 AND a.type = 'credit_card'",
            )
            .bind(aid)
            .bind(user.id)
            .fetch_optional(&state.db)
            .await?;
            m.invert = digits.is_some_and(|d| lists_spending_as_positive(&rows, m, d as u32));
        }
    }
    let ambiguous = mapping.as_ref().is_some_and(|m| {
        let s: Vec<&str> = rows
            .iter()
            .skip(m.header_row + 1)
            .take(50)
            .filter_map(|r| r.get(m.date_col).map(|x| x.as_str()))
            .collect();
        date_ambiguous(&s)
    });
    let already = sqlx::query_as::<_, ImportedBefore>(
        "SELECT b.filename, b.account_id, a.name AS account_name, b.committed_at FROM import_batches b JOIN accounts a ON a.id = b.account_id
         WHERE b.user_id = $1 AND b.file_hash = $2 AND b.status = 'committed' ORDER BY b.committed_at DESC LIMIT 1",
    )
    .bind(user.id)
    .bind(&hash)
    .fetch_optional(&state.db)
    .await?;
    Ok(Json(Preview {
        source_kind: if is_pdf { "pdf" } else { "csv" },
        delimiter: delim.to_string(),
        total_rows: rows.len(),
        rows: rows.into_iter().take(25).collect(),
        mapping,
        mapping_source: source,
        date_ambiguous: ambiguous,
        already_imported: already,
        card_bill,
    }))
}

// ---------- Staging ----------

#[derive(Serialize, FromRow)]
struct Batch {
    id: Uuid,
    account_id: Uuid,
    account_name: String,
    currency: String,
    filename: String,
    status: String,
    row_count: i32,
    added_count: i32,
    created_at: chrono::DateTime<chrono::Utc>,
    committed_at: Option<chrono::DateTime<chrono::Utc>>,
}

const BATCH_SELECT: &str = "SELECT b.id, b.account_id, a.name AS account_name, a.currency, b.filename, b.status, b.row_count, b.added_count, b.created_at, b.committed_at
     FROM import_batches b JOIN accounts a ON a.id = b.account_id WHERE b.user_id = $1";

#[derive(Serialize, FromRow)]
struct RowOut {
    id: Uuid,
    idx: i32,
    occurred_on: NaiveDate,
    amount_minor: i64,
    description: String,
    payee: String,
    reference: Option<String>,
    category_id: Option<Uuid>,
    category_source: Option<String>,
    flag: String,
    skip: bool,
    /// Another of the user's accounts this row moves money to or from, instead of being income or spending.
    transfer_account_id: Option<Uuid>,
    /// The row reads like a card payment, so the screen offers to mark it as a transfer.
    looks_like_transfer: bool,
    /// Where the user's last transfer with this payee went, in the same direction. Not for fixed deposits: each is its own.
    usual_transfer_account_id: Option<Uuid>,
}

#[derive(Serialize)]
struct Summary {
    total: usize,
    to_import: usize,
    skipped: usize,
    duplicates: usize,
    possible_duplicates: usize,
    uncategorized: usize,
    money_in_minor: i64,
    money_out_minor: i64,
}

#[derive(Serialize)]
struct BatchDetail {
    batch: Batch,
    rows: Vec<RowOut>,
    summary: Summary,
    /// Rows the file contained that could not be read, with the reason.
    rejected: Vec<String>,
    /// What this statement means for the account's opening balance, if anything. Only before it is committed.
    balance: Option<balances::Check>,
    /// For a card bill: what it says is due, and what that changes.
    bill: Option<balances::BillCheck>,
    /// The same for the accounts on the other side of its transfers.
    other_balances: Vec<balances::Other>,
}

fn summarize(rows: &[RowOut]) -> Summary {
    let keep: Vec<&RowOut> = rows.iter().filter(|r| !r.skip).collect();
    Summary {
        total: rows.len(),
        to_import: keep.len(),
        skipped: rows.len() - keep.len(),
        duplicates: rows.iter().filter(|r| r.flag == "duplicate").count(),
        possible_duplicates: rows
            .iter()
            .filter(|r| r.flag == "possible_duplicate")
            .count(),
        uncategorized: keep
            .iter()
            .filter(|r| r.category_id.is_none() && r.transfer_account_id.is_none())
            .count(),
        money_in_minor: keep
            .iter()
            .filter(|r| r.amount_minor > 0)
            .map(|r| r.amount_minor)
            .sum(),
        money_out_minor: keep
            .iter()
            .filter(|r| r.amount_minor < 0)
            .map(|r| -r.amount_minor)
            .sum(),
    }
}

/// SQL test for a credit card row (alias `r`) that reads like a bill payment. A refund or reversal is money back on a
/// purchase, not a payment, whatever else its text says.
const CARD_PAYMENT: &str = "is_card_payment_text(r.description)";

/// Bank text for a credit card bill being paid. A purchase with a debit card or by UPI is not one.
const CARD_BILL: &str = "(credit ?card|\\mcc\\M) ?(bill|dues|pay|auto ?pay)";

/// Bank text for cash taken from a machine or at the counter. The money is still the user's, now as cash.
const CASH_TAKEN: &str = "\\m(atm|nwd|eaw|awb)\\M|cash w(d|ith)";

/// The kind of category an import row (alias `r`) takes: money credited to a card is a refund, filed under spending.
const ROW_CATEGORY_KIND: &str = "CASE WHEN r.amount_minor > 0 AND NOT EXISTS (SELECT 1 FROM import_batches rb JOIN accounts ra ON ra.id = rb.account_id \
     WHERE rb.id = r.batch_id AND ra.type = 'credit_card') THEN 'income' ELSE 'expense' END";

async fn load_detail(
    state: &AppState,
    uid: Uuid,
    id: Uuid,
    rejected: Vec<String>,
) -> AppResult<BatchDetail> {
    let batch = sqlx::query_as::<_, Batch>(&format!("{BATCH_SELECT} AND b.id = $2"))
        .bind(uid)
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    let rows = sqlx::query_as::<_, RowOut>(&format!(
        "SELECT r.id, r.idx, r.occurred_on, r.amount_minor, r.description, r.payee, r.reference, r.category_id, r.category_source, r.flag, r.skip,
                r.transfer_account_id,
                (r.transfer_account_id IS NULL AND (
                    (r.amount_minor > 0 AND a.type = 'credit_card'
                     AND {CARD_PAYMENT})
                 OR (r.amount_minor < 0 AND a.type <> 'credit_card'
                     AND r.description ~* '(\\msip\\M|mutual fund|\\mrd\\M|recurring deposit|\\mnach\\M|\\mfd\\M|fixed deposit)')
                 OR (r.amount_minor < 0 AND a.type NOT IN ('credit_card', 'cash') AND r.description ~* '{CARD_BILL}')
                 OR (r.amount_minor < 0 AND a.type NOT IN ('credit_card', 'cash') AND r.description ~* '{CASH_TAKEN}' AND r.description !~* '\\m(fee|charge|chg|gst)'))) AS looks_like_transfer,
                (SELECT o.account_id FROM transactions t JOIN transactions o ON o.transfer_pair_id = t.transfer_pair_id AND o.id <> t.id
                 WHERE t.user_id = b.user_id AND t.account_id = b.account_id AND t.deleted_at IS NULL AND o.deleted_at IS NULL
                   AND r.payee <> '' AND lower(t.payee) = lower(r.payee) AND t.transfer_dir = CASE WHEN r.amount_minor > 0 THEN 'in' ELSE 'out' END
                   AND r.description !~* '(\\mfd\\M|fixed deposit)'
                 ORDER BY t.occurred_on DESC, t.created_at DESC LIMIT 1) AS usual_transfer_account_id
         FROM import_rows r
         JOIN import_batches b ON b.id = r.batch_id
         JOIN accounts a ON a.id = b.account_id
         WHERE r.batch_id = $1 ORDER BY r.idx",
    ))
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let summary = summarize(&rows);
    let mut conn = state.db.acquire().await?;
    Ok(BatchDetail {
        balance: balances::check(&mut conn, id).await?,
        bill: balances::bill_check(&mut conn, id).await?,
        other_balances: balances::others(&mut conn, id).await?,
        batch,
        rows,
        summary,
        rejected,
    })
}

/// Built-in keyword dictionary. The right-hand side is a category *name*; it is only used if the user has it.
const KEYWORDS: &[(&str, &str)] = &[
    ("instamart", "Groceries"),
    ("blinkit", "Groceries"),
    ("zepto", "Groceries"),
    ("swiggy", "Food delivery"),
    ("swiggy", "Dining out"),
    ("zomato", "Food delivery"),
    ("zomato", "Dining out"),
    ("restaurant", "Dining out"),
    ("mcdonald", "Dining out"),
    ("kfc", "Dining out"),
    ("pizza", "Dining out"),
    ("starbucks", "Coffee"),
    ("cafe", "Coffee"),
    ("coffee", "Coffee"),
    ("bigbasket", "Groceries"),
    ("grocery", "Groceries"),
    ("supermarket", "Groceries"),
    ("dmart", "Groceries"),
    ("walmart", "Groceries"),
    ("tesco", "Groceries"),
    ("aldi", "Groceries"),
    ("uber", "Taxi"),
    ("ola ", "Taxi"),
    ("lyft", "Taxi"),
    ("petrol", "Fuel"),
    ("shell", "Fuel"),
    ("fuel", "Fuel"),
    ("bp ", "Fuel"),
    ("metro", "Public transit"),
    ("railway", "Public transit"),
    ("irctc", "Trains & buses"),
    ("irctc", "Travel"),
    ("redbus", "Trains & buses"),
    ("indigo", "Flights"),
    ("air india", "Flights"),
    ("airlines", "Flights"),
    ("makemytrip", "Travel"),
    ("hotel", "Hotels"),
    ("airbnb", "Hotels"),
    ("fastag", "Tolls"),
    ("toll", "Tolls"),
    ("parking", "Parking"),
    ("apollo hospital", "Hospital"),
    ("hospital", "Hospital"),
    ("diagnostics", "Lab tests"),
    ("dental", "Dentist"),
    ("gym", "Fitness"),
    ("cult fit", "Fitness"),
    ("pharmacy", "Pharmacy"),
    ("apollo", "Pharmacy"),
    ("chemist", "Pharmacy"),
    ("netflix", "Streaming"),
    ("spotify", "Streaming"),
    ("hotstar", "Streaming"),
    ("prime video", "Streaming"),
    ("youtube", "Streaming"),
    // The exact one first, then the general one for people who don't have it.
    ("electricity", "Electricity"),
    ("electricity", "Utilities"),
    ("water bill", "Water"),
    ("water bill", "Utilities"),
    ("gas cylinder", "Cooking gas"),
    ("indane", "Cooking gas"),
    ("broadband", "Internet"),
    ("broadband", "Utilities"),
    ("airtel", "Mobile"),
    ("airtel", "Utilities"),
    ("jio", "Mobile"),
    ("jio", "Utilities"),
    ("bookmyshow", "Movies"),
    ("pvr", "Movies"),
    ("myntra", "Clothing"),
    ("ajio", "Clothing"),
    ("croma", "Electronics"),
    ("salon", "Salon"),
    ("school fee", "School fees"),
    ("school fees", "School fees"),
    ("udemy", "Courses"),
    ("coursera", "Courses"),
    ("google one", "Cloud storage"),
    ("icloud", "Cloud storage"),
    ("life insurance", "Life insurance"),
    ("health insurance", "Health insurance"),
    ("motor insurance", "Vehicle insurance"),
    ("home loan", "Home loan"),
    ("car loan", "Car loan"),
    ("personal loan", "Personal loan"),
    ("emi", "EMI"),
    ("income tax refund", "Tax refund"),
    ("income tax", "Income tax"),
    ("late fee", "Late fees"),
    ("annual fee", "Card fees"),
    ("bank charges", "Bank charges"),
    ("donation", "Donations"),
    ("challan", "Traffic fines"),
    ("ev charging", "EV charging"),
    ("hostel", "Hostel fees"),
    ("courier", "Courier & postage"),
    ("speed post", "Courier & postage"),
    ("gst", "GST"),
    ("igst", "GST"),
    ("scholarship", "Scholarship"),
    ("dividend", "Dividends"),
    ("cashback", "Cashback & rewards"),
    ("refund", "Refunds"),
    ("reimbursement", "Reimbursements"),
    ("pension", "Pension"),
    ("rent", "Rent"),
    ("amazon", "Shopping"),
    ("flipkart", "Shopping"),
    ("maid", "Maid"),
    ("nanny", "Nanny"),
    ("babysitter", "Nanny"),
    ("driver", "Driver"),
    ("gardener", "Gardener"),
    // Not "cook" alone: it is a surname and part of company names.
    ("cook salary", "Cook"),
    // Money in is "Salary", money out is "Salaries": only the one of the right kind is used.
    ("bonus", "Bonus"),
    ("salary", "Salary"),
    ("salary", "Salaries"),
    ("interest", "Interest"),
    ("interest", "Interest paid"),
];

#[derive(FromRow, Clone)]
struct Cat {
    id: Uuid,
    name: String,
    kind: String,
}

async fn stage(
    State(state): State<AppState>,
    user: AuthUser,
    Json(b): Json<FileBody>,
) -> AppResult<(StatusCode, Json<BatchDetail>)> {
    let account_id = b
        .account_id
        .ok_or_else(|| AppError::BadRequest("choose an account to import into".into()))?;
    let mut mapping = b
        .mapping
        .clone()
        .ok_or_else(|| AppError::BadRequest("a column mapping is required".into()))?;
    let (_, digits) = account_digits(&state, user.id, account_id).await?;
    let Loaded {
        rows,
        hash,
        ends,
        lines,
        ..
    } = load_rows(&b).await?;
    let outcome = apply_mapping(&rows, &mapping, digits)?;
    mapping.signature = rows.get(mapping.header_row).map(|h| header_signature(h));
    if outcome.rows.is_empty() {
        let why = outcome
            .rejected
            .first()
            .map(|(l, r)| format!(" Line {l}: {r}."))
            .unwrap_or_default();
        return Err(AppError::BadRequest(format!("No transactions could be read with this mapping.{why} Check the date format and amount columns.")));
    }
    let (mut st_open, mut st_close) = statement_balances(&outcome.rows, &ends, digits);
    let mut st_on: Option<NaiveDate> = None;
    if outcome.rows.len() > MAX_ROWS {
        return Err(AppError::BadRequest(format!(
            "That file has over {MAX_ROWS} rows. Import it in smaller date ranges."
        )));
    }

    let cats = sqlx::query_as::<_, Cat>("SELECT id, name, kind FROM categories WHERE user_id = $1")
        .bind(user.id)
        .fetch_all(&state.db)
        .await?;
    let on_card: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE id = $1 AND user_id = $2 AND type = 'credit_card')",
    )
    .bind(account_id)
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    let rules: Vec<(String, Uuid)> = sqlx::query_as("SELECT pattern, category_id FROM category_rules WHERE user_id = $1 ORDER BY length(pattern) DESC")
        .bind(user.id)
        .fetch_all(&state.db)
        .await?;
    let history: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT ON (lower(payee)) lower(payee), category_id FROM transactions
         WHERE user_id = $1 AND deleted_at IS NULL AND payee IS NOT NULL AND category_id IS NOT NULL ORDER BY lower(payee), occurred_on DESC",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let kind_of = |id: Uuid| cats.iter().find(|c| c.id == id).map(|c| c.kind.as_str());

    // Existing transactions on this account in the window the file covers, for duplicate detection.
    let (min_d, max_d) = (
        outcome.rows.iter().map(|r| r.date).min().unwrap(),
        outcome.rows.iter().map(|r| r.date).max().unwrap(),
    );
    #[derive(FromRow)]
    struct Existing {
        id: Uuid,
        occurred_on: NaiveDate,
        signed: i64,
        import_ref: Option<String>,
        /// The app wrote this entry on the bank's behalf (the other half of a transfer, or a recurring charge), so this
        /// statement's row for the same money can carry a slightly different date.
        expected: bool,
    }
    let existing = sqlx::query_as::<_, Existing>(
        "SELECT id, occurred_on, CASE kind WHEN 'income' THEN amount_minor WHEN 'expense' THEN -amount_minor
                WHEN 'transfer' THEN CASE transfer_dir WHEN 'in' THEN amount_minor ELSE -amount_minor END END AS signed, import_ref,
                (transfer_pair_id IS NOT NULL OR recurring_rule_id IS NOT NULL)
                  AND NOT EXISTS (SELECT 1 FROM import_batches ib WHERE ib.id = transactions.import_batch_id AND ib.account_id = transactions.account_id) AS expected
         FROM transactions WHERE user_id = $1 AND account_id = $2 AND deleted_at IS NULL AND occurred_on BETWEEN $3 AND $4",
    )
    .bind(user.id)
    .bind(account_id)
    .bind(min_d - Duration::days(3))
    .bind(max_d + Duration::days(3))
    .fetch_all(&state.db)
    .await?;
    let mut claimed = vec![false; existing.len()];
    if on_card {
        // A card holds the opposite of what its bill says is due.
        let total = outcome.rows.iter().map(|r| r.amount).sum();
        let owed = balances::bill(lines.iter().map(String::as_str), digits).owed(total, max_d);
        st_close = owed.map(|o| -o.0);
        st_open = owed.and_then(|o| o.1).map(|before| -before);
        st_on = owed.map(|o| o.2);
    }

    // Pass 1: exact matches (reference, or same date and amount). Pass 2: near matches (±3 days).
    let mut flags: Vec<&'static str> = vec!["new"; outcome.rows.len()];
    let mut matched: Vec<Option<Uuid>> = vec![None; outcome.rows.len()];
    for (i, r) in outcome.rows.iter().enumerate() {
        let hit = existing.iter().enumerate().find(|(k, e)| {
            !claimed[*k]
                && ((r.reference.is_some() && e.import_ref == r.reference && e.signed == r.amount)
                    || (e.occurred_on == r.date && e.signed == r.amount))
        });
        if let Some((k, e)) = hit {
            claimed[k] = true;
            matched[i] = Some(e.id);
            flags[i] = "duplicate";
        }
    }
    for (i, r) in outcome.rows.iter().enumerate() {
        if flags[i] != "new" {
            continue;
        }
        let hit = existing.iter().enumerate().find(|(k, e)| {
            !claimed[*k] && e.signed == r.amount && (e.occurred_on - r.date).num_days().abs() <= 3
        });
        if let Some((k, e)) = hit {
            claimed[k] = true;
            flags[i] = if e.expected {
                matched[i] = Some(e.id);
                "duplicate"
            } else {
                "possible_duplicate"
            };
        }
    }

    let mut tx = state.db.begin().await?;
    let batch_id: Uuid = sqlx::query_scalar(
        "INSERT INTO import_batches (user_id, account_id, filename, file_hash, row_count, statement_opening_minor, statement_closing_minor, statement_on) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
    )
    .bind(user.id)
    .bind(account_id)
    .bind(b.filename.as_deref().unwrap_or("statement.csv").chars().take(200).collect::<String>())
    .bind(&hash)
    .bind(outcome.rows.len() as i32)
    .bind(st_open)
    .bind(st_close)
    .bind(st_on)
    .fetch_one(&mut *tx)
    .await?;
    let mut payees = Vec::with_capacity(outcome.rows.len());
    let mut cat_ids: Vec<Option<Uuid>> = Vec::with_capacity(outcome.rows.len());
    let mut cat_sources: Vec<Option<&str>> = Vec::with_capacity(outcome.rows.len());
    for r in &outcome.rows {
        let payee = normalize_payee(&r.description);
        let low_desc = r.description.to_lowercase();
        let low_payee = payee.to_lowercase();
        let want = if r.amount > 0 && !on_card {
            "income"
        } else {
            "expense"
        };
        let mut cat: Option<(Uuid, &str)> = None;
        if let Some((_, c)) = rules
            .iter()
            .find(|(p, _)| low_desc.contains(p) || low_payee.contains(p))
        {
            cat = Some((*c, "rule"));
        }
        if cat.is_none() {
            if let Some((_, c)) = history.iter().find(|(p, _)| *p == low_payee) {
                cat = Some((*c, "history"));
            }
        }
        if cat.is_none() {
            for (kw, name) in KEYWORDS {
                if contains_word(&low_desc, kw.trim()) {
                    if let Some(c) = cats
                        .iter()
                        .find(|c| c.name.eq_ignore_ascii_case(name) && c.kind == want)
                    {
                        cat = Some((c.id, "keyword"));
                        break;
                    }
                }
            }
        }
        // A category of the wrong kind (an expense category on a deposit) is never applied.
        let cat = cat.filter(|(id, _)| kind_of(*id) == Some(want));
        payees.push(payee);
        cat_ids.push(cat.map(|c| c.0));
        cat_sources.push(cat.map(|c| c.1));
    }
    // Every row in one statement: a year of transactions would otherwise be a thousand round trips.
    sqlx::query(
        "INSERT INTO import_rows (batch_id, idx, occurred_on, amount_minor, description, payee, reference, category_id, category_source, flag, matched_txn_id, skip)
         SELECT $1, (x.n - 1)::int, x.occurred_on, x.amount_minor, x.description, x.payee, x.reference, x.category_id, x.category_source, x.flag, x.matched, x.flag = 'duplicate'
         FROM unnest($2::date[], $3::bigint[], $4::text[], $5::text[], $6::text[], $7::uuid[], $8::text[], $9::text[], $10::uuid[]) WITH ORDINALITY
              AS x(occurred_on, amount_minor, description, payee, reference, category_id, category_source, flag, matched, n)",
    )
    .bind(batch_id)
    .bind(outcome.rows.iter().map(|r| r.date).collect::<Vec<_>>())
    .bind(outcome.rows.iter().map(|r| r.amount).collect::<Vec<_>>())
    .bind(outcome.rows.iter().map(|r| r.description.chars().take(500).collect::<String>()).collect::<Vec<_>>())
    .bind(&payees)
    .bind(outcome.rows.iter().map(|r| r.reference.as_deref().map(|s| s.chars().take(100).collect::<String>())).collect::<Vec<_>>())
    .bind(&cat_ids)
    .bind(&cat_sources)
    .bind(&flags)
    .bind(&matched)
    .execute(&mut *tx)
    .await?;
    // Money arriving on a credit card is never income: it is a bill payment from another account. When the payer is
    // unambiguous (one other bank or cash account in the same currency), mark those rows as transfers up front.
    sqlx::query(&format!(
        "UPDATE import_rows r SET transfer_account_id = p.id, category_id = NULL, category_source = NULL
         FROM import_batches ib
         JOIN accounts card ON card.id = ib.account_id AND card.type = 'credit_card'
         CROSS JOIN LATERAL (
            SELECT (array_agg(a.id))[1] AS id, count(*) AS n FROM accounts a
            WHERE a.user_id = card.user_id AND NOT a.archived AND a.id <> card.id
              AND a.currency = card.currency AND a.type NOT IN ('credit_card', 'investment', 'loan')
         ) p
         WHERE ib.id = $1 AND r.batch_id = ib.id AND p.n = 1 AND r.amount_minor > 0 AND NOT r.skip
           AND {CARD_PAYMENT}
           -- When the payer's own statement for that day is already here, the payment has to be on it. If it isn't, it
           -- came from somewhere else, and adding it there would take money from an account that never paid.
           AND (EXISTS (SELECT 1 FROM transactions t WHERE t.account_id = p.id AND t.deleted_at IS NULL AND t.kind = 'expense'
                    AND t.amount_minor = r.amount_minor AND t.occurred_on BETWEEN r.occurred_on - 3 AND r.occurred_on + 3)
                OR NOT EXISTS (SELECT 1 FROM import_batches o CROSS JOIN LATERAL (
                        SELECT min(x.occurred_on) AS a, max(x.occurred_on) AS z FROM import_rows x WHERE x.batch_id = o.id) d
                    WHERE o.account_id = p.id AND o.status = 'committed' AND r.occurred_on BETWEEN d.a AND d.z - 3))",
    ))
    .bind(batch_id)
    .execute(&mut *tx)
    .await?;
    if b.remember.unwrap_or(true) {
        sqlx::query("INSERT INTO import_mappings (user_id, account_id, mapping) VALUES ($1,$2,$3) ON CONFLICT (user_id, account_id) DO UPDATE SET mapping = EXCLUDED.mapping")
            .bind(user.id)
            .bind(account_id)
            .bind(serde_json::to_value(&mapping).map_err(|e| AppError::Internal(e.to_string()))?)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let rejected = outcome
        .rejected
        .iter()
        .take(20)
        .map(|(l, r)| format!("Line {l}: {r}"))
        .collect();
    Ok((
        StatusCode::CREATED,
        Json(load_detail(&state, user.id, batch_id, rejected).await?),
    ))
}

#[derive(Deserialize)]
struct PageQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_batches(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<PageQuery>,
) -> AppResult<Json<Vec<Batch>>> {
    Ok(Json(
        sqlx::query_as::<_, Batch>(&format!(
            "{BATCH_SELECT} ORDER BY b.created_at DESC, b.id LIMIT $2 OFFSET $3"
        ))
        .bind(user.id)
        .bind(q.limit.unwrap_or(100).clamp(1, 200))
        .bind(q.offset.unwrap_or(0).max(0))
        .fetch_all(&state.db)
        .await?,
    ))
}

async fn get_batch(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<BatchDetail>> {
    Ok(Json(load_detail(&state, user.id, id, vec![]).await?))
}

async fn owned_status(state: &AppState, uid: Uuid, id: Uuid) -> AppResult<String> {
    sqlx::query_scalar("SELECT status FROM import_batches WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(uid)
        .fetch_optional(&state.db)
        .await?
        .ok_or(AppError::NotFound)
}

#[derive(Deserialize)]
struct RowPatch {
    /// Rows to change. Omit to apply to every row still staged.
    ids: Option<Vec<Uuid>>,
    category_id: Option<Uuid>,
    clear_category: Option<bool>,
    skip: Option<bool>,
    payee: Option<String>,
    /// Remember "payee contains X means this category" for future imports.
    save_rule: Option<bool>,
    /// Record the rows as transfers with this account (clears their category).
    transfer_account_id: Option<Uuid>,
    /// Turn transfer rows back into ordinary income or spending.
    clear_transfer: Option<bool>,
}

async fn patch_rows(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(p): Json<RowPatch>,
) -> AppResult<Json<BatchDetail>> {
    if owned_status(&state, user.id, id).await? != "staged" {
        return Err(AppError::BadRequest(
            "this import has already been committed".into(),
        ));
    }
    let ids = p.ids.clone().unwrap_or_default();
    if p.ids.is_some() && ids.is_empty() {
        return Err(AppError::BadRequest("select at least one row".into()));
    }
    if let Some(c) = p.category_id {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM categories WHERE id = $1 AND user_id = $2)",
        )
        .bind(c)
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
        if !ok {
            return Err(AppError::BadRequest("that category doesn't exist".into()));
        }
    }
    if let Some(to) = p.transfer_account_id {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM accounts a JOIN import_batches b ON b.id = $3
                WHERE a.id = $1 AND a.user_id = $2 AND NOT a.archived AND a.id <> b.account_id
                  AND a.currency = (SELECT currency FROM accounts WHERE id = b.account_id))",
        )
        .bind(to)
        .bind(user.id)
        .bind(id)
        .fetch_one(&state.db)
        .await?;
        if !ok {
            return Err(AppError::BadRequest(
                "Pick a different account in the same currency. Transfers between currencies aren't supported yet".into(),
            ));
        }
    }
    let payee = p
        .payee
        .as_deref()
        .map(|s| s.trim().chars().take(120).collect::<String>());
    if payee.as_deref() == Some("") {
        return Err(AppError::BadRequest("a payee can't be blank".into()));
    }
    let mut tx = state.db.begin().await?;
    // Category must match the direction of each row (expense categories only on money out). Money back can go under the
    // spending it undoes, but only when that one row was chosen: among many rows it is more likely a mistake.
    sqlx::query(&format!(
        "UPDATE import_rows r SET
            category_id = CASE WHEN $4 OR $7::uuid IS NOT NULL THEN NULL WHEN $3::uuid IS NOT NULL THEN
                 COALESCE((SELECT c.id FROM categories c WHERE c.id = $3 AND (c.kind = {ROW_CATEGORY_KIND} OR ($9 AND c.kind = 'expense'))), r.category_id)
                 ELSE r.category_id END,
            category_source = CASE WHEN $4 OR $7::uuid IS NOT NULL THEN NULL WHEN $3::uuid IS NOT NULL THEN
                 CASE WHEN EXISTS (SELECT 1 FROM categories c WHERE c.id = $3 AND (c.kind = {ROW_CATEGORY_KIND} OR ($9 AND c.kind = 'expense')))
                      THEN 'manual' ELSE r.category_source END
                 ELSE r.category_source END,
            skip = COALESCE($5, r.skip), payee = COALESCE($6, r.payee),
            transfer_account_id = CASE WHEN $8 THEN NULL WHEN $7::uuid IS NOT NULL THEN $7 WHEN $3::uuid IS NOT NULL THEN NULL ELSE r.transfer_account_id END
         WHERE r.batch_id = $1 AND ($2::uuid[] IS NULL OR r.id = ANY($2))"
    ))
    .bind(id)
    .bind(p.ids.as_ref())
    .bind(p.category_id)
    .bind(p.clear_category.unwrap_or(false))
    .bind(p.skip)
    .bind(&payee)
    .bind(p.transfer_account_id)
    .bind(p.clear_transfer.unwrap_or(false))
    .bind(ids.len() == 1 && !p.save_rule.unwrap_or(false))
    .execute(&mut *tx)
    .await?;
    if let (Some(cat), true, Some(rows)) =
        (p.category_id, p.save_rule.unwrap_or(false), p.ids.as_ref())
    {
        // Learn from the first selected row's payee; then apply to look-alike rows nobody has touched manually.
        let pattern: Option<String> = sqlx::query_scalar(
            "SELECT lower(payee) FROM import_rows WHERE batch_id = $1 AND id = ANY($2) LIMIT 1",
        )
        .bind(id)
        .bind(rows)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(pat) = pattern.filter(|p| p.len() >= 3) {
            sqlx::query("INSERT INTO category_rules (user_id, pattern, category_id) VALUES ($1,$2,$3) ON CONFLICT (user_id, pattern) DO UPDATE SET category_id = EXCLUDED.category_id")
                .bind(user.id)
                .bind(&pat)
                .bind(cat)
                .execute(&mut *tx)
                .await?;
            sqlx::query(&format!(
                "UPDATE import_rows r SET category_id = $3, category_source = 'rule'
                 WHERE r.batch_id = $1 AND lower(r.payee) LIKE '%' || $2 || '%' ESCAPE '\\' AND COALESCE(r.category_source,'') <> 'manual'
                   AND EXISTS (SELECT 1 FROM categories c WHERE c.id = $3 AND c.kind = {ROW_CATEGORY_KIND})"
            ))
            .bind(id)
            .bind(pat.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
            .bind(cat)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(Json(load_detail(&state, user.id, id, vec![]).await?))
}

#[derive(Serialize)]
struct CommitResult {
    added: i64,
    skipped: i64,
    uncategorized: i64,
}

/// Rows marked as transfers become a pair of linked entries (this account and the other one). When the other account
/// already holds the matching entry (say the bank statement was imported first), that entry becomes the second half
/// rather than a duplicate being added; undo turns it back.
async fn commit_transfers(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    uid: Uuid,
    batch: Uuid,
    account_id: Uuid,
    currency: &str,
) -> AppResult<(i64, Vec<(Uuid, NaiveDate, i64)>)> {
    #[derive(FromRow)]
    struct T {
        id: Uuid,
        amount_minor: i64,
        occurred_on: NaiveDate,
        payee: String,
        description: String,
        reference: Option<String>,
        transfer_account_id: Uuid,
    }
    let rows = sqlx::query_as::<_, T>(
        "SELECT id, amount_minor, occurred_on, payee, description, reference, transfer_account_id
         FROM import_rows WHERE batch_id = $1 AND NOT skip AND transfer_account_id IS NOT NULL ORDER BY idx",
    )
    .bind(batch)
    .fetch_all(&mut **tx)
    .await?;
    let mut n = 0;
    let mut new = vec![];
    for r in rows {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE id = $1 AND user_id = $2 AND NOT archived AND currency = $3 AND id <> $4)",
        )
        .bind(r.transfer_account_id)
        .bind(uid)
        .bind(currency)
        .bind(account_id)
        .fetch_one(&mut **tx)
        .await?;
        if !ok {
            return Err(AppError::BadRequest(
                "A transfer row points at an account that is archived or in another currency. Pick the account again.".into(),
            ));
        }
        let pair = Uuid::new_v4();
        let money_in = r.amount_minor > 0;
        let (here, there, was) = if money_in {
            ("in", "out", "expense")
        } else {
            ("out", "in", "income")
        };
        let note = (r.description != r.payee).then(|| r.description.clone());
        let amount = r.amount_minor.abs();
        sqlx::query(
            "INSERT INTO transactions (user_id, account_id, kind, amount_minor, currency, occurred_on, payee, note,
                transfer_pair_id, transfer_dir, import_batch_id, import_ref)
             VALUES ($1,$2,'transfer',$3,$4,$5,$6,$7,$8,$9,$10,$11)",
        )
        .bind(uid)
        .bind(account_id)
        .bind(amount)
        .bind(currency)
        .bind(r.occurred_on)
        .bind(&r.payee)
        .bind(&note)
        .bind(pair)
        .bind(here)
        .bind(batch)
        .bind(&r.reference)
        .execute(&mut **tx)
        .await?;
        // The matching entry on the other account, if it is already there and not part of a transfer.
        let existing: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, category_id FROM transactions
             WHERE user_id = $1 AND account_id = $2 AND deleted_at IS NULL AND kind = $3 AND amount_minor = $4
               AND occurred_on BETWEEN $5::date - 3 AND $5::date + 3 AND transfer_pair_id IS NULL
             ORDER BY abs(occurred_on - $5::date), created_at LIMIT 1 FOR UPDATE",
        )
        .bind(uid)
        .bind(r.transfer_account_id)
        .bind(was)
        .bind(amount)
        .bind(r.occurred_on)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((tid, prev_cat)) = existing {
            crate::txns::keep_before(tx, tid).await?;
            sqlx::query(
                "UPDATE transactions SET kind = 'transfer', category_id = NULL, transfer_pair_id = $2, transfer_dir = $3, updated_at = now() WHERE id = $1",
            )
            .bind(tid)
            .bind(pair)
            .bind(there)
            .execute(&mut **tx)
            .await?;
            sqlx::query("UPDATE import_rows SET linked_txn_id = $2, linked_prev_category_id = $3 WHERE id = $1")
                .bind(r.id)
                .bind(tid)
                .bind(prev_cat)
                .execute(&mut **tx)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO transactions (user_id, account_id, kind, amount_minor, currency, occurred_on, payee, note,
                    transfer_pair_id, transfer_dir, import_batch_id)
                 VALUES ($1,$2,'transfer',$3,$4,$5,$6,$7,$8,$9,$10)",
            )
            .bind(uid)
            .bind(r.transfer_account_id)
            .bind(amount)
            .bind(currency)
            .bind(r.occurred_on)
            .bind(&r.payee)
            .bind(&note)
            .bind(pair)
            .bind(there)
            .bind(batch)
            .execute(&mut **tx)
            .await?;
            new.push((r.transfer_account_id, r.occurred_on, -r.amount_minor));
        }
        n += 1;
    }
    Ok((n, new))
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Opening {
    /// Use the opening balance the statement gives.
    Statement,
    /// Leave what the account holds as it is, moving its opening balance back past the older rows.
    Keep,
}

#[derive(Deserialize)]
struct CommitBody {
    /// The answer when the batch's `balance.kind` is "ask". Without one the opening balance stays as it is.
    opening: Option<Opening>,
    /// For the accounts in `other_balances` without entries: does the balance they were given already include these
    /// transfers? Without an answer they are added to it.
    #[serde(default)]
    included: HashMap<Uuid, bool>,
}

async fn commit(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    answer: Option<Json<CommitBody>>,
) -> AppResult<Json<CommitResult>> {
    let (answer, included) =
        answer.map_or((None, HashMap::new()), |Json(b)| (b.opening, b.included));
    let mut tx = state.db.begin().await?;
    // Lock the batch so two commits of the same batch can't both run.
    let row: Option<(String, Uuid)> = sqlx::query_as(
        "SELECT status, account_id FROM import_batches WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?;
    let (status, account_id) = row.ok_or(AppError::NotFound)?;
    if status != "staged" {
        return Err(AppError::Conflict(
            "this import has already been committed".into(),
        ));
    }
    // Every account whose opening balance may move, locked in one order so that two imports can't block each other.
    sqlx::query(
        "SELECT 1 FROM accounts WHERE id = $2 OR id IN (SELECT transfer_account_id FROM import_rows WHERE batch_id = $1 AND NOT skip)
         ORDER BY id FOR UPDATE",
    )
    .bind(id)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    let (currency, archived): (String, bool) =
        sqlx::query_as("SELECT currency, archived FROM accounts WHERE id = $1")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
    if archived {
        return Err(AppError::BadRequest(
            "that account is archived; restore it to import into it".into(),
        ));
    }
    // Another batch for this account may have been committed since this one was staged. Rows it already
    // brought in are not added a second time.
    sqlx::query(
        "UPDATE import_rows r SET skip = TRUE, flag = 'duplicate'
         WHERE r.batch_id = $1 AND NOT r.skip AND EXISTS (
            SELECT 1 FROM transactions t JOIN import_batches b0 ON b0.id = $1
            WHERE t.account_id = $2 AND t.deleted_at IS NULL AND t.import_batch_id IS NOT NULL AND t.import_batch_id <> $1
              AND t.created_at > b0.created_at AND t.occurred_on = r.occurred_on
              AND (CASE t.kind WHEN 'income' THEN t.amount_minor WHEN 'expense' THEN -t.amount_minor
                       ELSE CASE t.transfer_dir WHEN 'in' THEN t.amount_minor ELSE -t.amount_minor END END) = r.amount_minor)",
    )
    .bind(id)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    // Worked out again here: the rows, or the account, may have changed since the question was shown.
    if let Some(c) = balances::check(&mut tx, id).await? {
        let choice = match (c.kind, answer) {
            ("set", _) if c.first_entry_on.is_none() => Some(Opening::Statement),
            ("set", _) => Some(Opening::Keep),
            ("ask", a) => a,
            _ => None,
        };
        let to = match choice {
            Some(Opening::Statement) => c.statement_opening_minor.map(|o| ("statement", o)),
            Some(Opening::Keep) => Some(("keep", c.keep_opening_minor)),
            None => None,
        };
        if let Some((choice, opening)) = to {
            crate::accounts::check_opening(Some(opening))?;
            sqlx::query("UPDATE accounts SET opening_balance_minor = $2 WHERE id = $1")
                .bind(account_id)
                .bind(opening)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE import_batches SET opening_choice = $2, opening_before_minor = $3, opening_after_minor = $4 WHERE id = $1")
                .bind(id)
                .bind(choice)
                .bind(c.opening_now_minor)
                .bind(opening)
                .execute(&mut *tx)
                .await?;
        }
    }
    // A card bill settles what is owed on its day, unless the user says not to use it.
    if balances::bill_check(&mut tx, id).await?.is_some() {
        let choice = if matches!(answer, Some(Opening::Keep)) {
            "keep"
        } else {
            "statement"
        };
        sqlx::query(
            "UPDATE import_batches b SET opening_choice = $2, opening_before_minor = a.opening_balance_minor
             FROM accounts a WHERE b.id = $1 AND a.id = b.account_id",
        )
        .bind(id)
        .bind(choice)
        .execute(&mut *tx)
        .await?;
    }
    let others = balances::others(&mut tx, id).await?;
    crate::unconfirmed::confirm(&mut tx, id).await?;
    let mut added: i64 = sqlx::query_scalar(
        "WITH ins AS (
            INSERT INTO transactions (user_id, account_id, category_id, kind, amount_minor, currency, occurred_on, payee, note, import_batch_id, import_ref)
            SELECT $1, $2, r.category_id, CASE WHEN r.amount_minor > 0 THEN 'income' ELSE 'expense' END, abs(r.amount_minor), $4, r.occurred_on, r.payee,
                   CASE WHEN r.description <> r.payee THEN r.description END, $3, r.reference
            FROM import_rows r WHERE r.batch_id = $3 AND NOT r.skip AND r.transfer_account_id IS NULL ORDER BY r.idx
            RETURNING 1)
         SELECT COUNT(*) FROM ins",
    )
    .bind(user.id)
    .bind(account_id)
    .bind(id)
    .bind(&currency)
    .fetch_one(&mut *tx)
    .await?;
    let (transfers, new) = commit_transfers(&mut tx, user.id, id, account_id, &currency).await?;
    added += transfers;
    for o in others {
        if o.first_entry_on.is_none() && included.get(&o.account_id) != Some(&true) {
            continue;
        }
        let older: i64 = new
            .iter()
            .filter(|(a, on, _)| *a == o.account_id && o.first_entry_on.is_none_or(|d| *on < d))
            .map(|(_, _, amount)| amount)
            .sum();
        let opening: i64 = sqlx::query_scalar(
            "UPDATE accounts SET opening_balance_minor = opening_balance_minor - $2 WHERE id = $1 RETURNING opening_balance_minor",
        )
        .bind(o.account_id)
        .bind(older)
        .fetch_one(&mut *tx)
        .await?;
        crate::accounts::check_opening(Some(opening))?;
        sqlx::query("INSERT INTO import_opening_shifts (batch_id, account_id, shift_minor) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(o.account_id)
            .bind(-older)
            .execute(&mut *tx)
            .await?;
    }
    let (skipped, uncat): (i64, i64) = sqlx::query_as("SELECT COUNT(*) FILTER (WHERE skip), COUNT(*) FILTER (WHERE NOT skip AND category_id IS NULL AND transfer_account_id IS NULL) FROM import_rows WHERE batch_id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE import_batches SET status = 'committed', added_count = $2, committed_at = now() WHERE id = $1")
        .bind(id)
        .bind(added as i32)
        .execute(&mut *tx)
        .await?;
    balances::settle(&mut tx, account_id).await?;
    let mut touched: Vec<Uuid> = new.iter().map(|n| n.0).collect();
    touched.sort();
    touched.dedup();
    for a in touched {
        balances::settle(&mut tx, a).await?;
    }
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(CommitResult {
        added,
        skipped,
        uncategorized: uncat,
    }))
}

async fn undo(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let found: Option<(String, Uuid)> = sqlx::query_as(
        "SELECT status, account_id FROM import_batches WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?;
    let (status, account_id) = found.ok_or(AppError::NotFound)?;
    match status.as_str() {
        "committed" => {}
        _ => {
            return Err(AppError::Conflict(
                "only a committed import can be undone".into(),
            ))
        }
    }
    // First, so that nothing this import showed about other entries counts any more.
    sqlx::query("UPDATE import_batches SET status = 'undone', undone_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let card_bill: bool = sqlx::query_scalar(
        "SELECT statement_on IS NOT NULL AND opening_choice IS NOT DISTINCT FROM 'statement' FROM import_batches WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let removed = sqlx::query("UPDATE transactions SET deleted_at = now() WHERE import_batch_id = $1 AND user_id = $2 AND deleted_at IS NULL")
        .bind(id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    // Entries that were turned into the other half of a transfer go back to being income or spending.
    sqlx::query(
        "UPDATE transactions t SET kind = CASE t.transfer_dir WHEN 'in' THEN 'income' ELSE 'expense' END,
                category_id = r.linked_prev_category_id, transfer_pair_id = NULL, transfer_dir = NULL, updated_at = now()
         FROM import_rows r
         WHERE r.batch_id = $1 AND r.linked_txn_id = t.id AND t.kind = 'transfer' AND t.deleted_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    // A transfer can also be linked after the import (by editing). Removing one half must not leave the other as a transfer
    // to nowhere: an entry with a life of its own goes back to income or spending, one that only mirrored the removed
    // half goes with it.
    let orphans: Vec<(Uuid, bool)> = sqlx::query_as(&format!(
        "SELECT t.id, {} FROM transactions t WHERE t.transfer_pair_id IS NOT NULL AND t.deleted_at IS NULL AND t.user_id = $2
         AND EXISTS (SELECT 1 FROM transactions g WHERE g.transfer_pair_id = t.transfer_pair_id AND g.import_batch_id = $1)
         AND NOT EXISTS (SELECT 1 FROM transactions l WHERE l.transfer_pair_id = t.transfer_pair_id AND l.id <> t.id AND l.deleted_at IS NULL)",
        crate::txns::own_life("t")
    ))
    .bind(id)
    .bind(user.id)
    .fetch_all(&mut *tx)
    .await?;
    for (t, own) in orphans {
        if own {
            crate::txns::restore_half(&mut tx, t).await?;
        } else {
            sqlx::query(
                "UPDATE transactions SET deleted_at = now(), updated_at = now() WHERE id = $1",
            )
            .bind(t)
            .execute(&mut *tx)
            .await?;
        }
    }
    crate::unconfirmed::unconfirm(&mut tx, id).await?;
    // Put the opening balance back. A shift past older rows is taken off again whatever happened since; one read from
    // this statement only if it is still in place, because a later change was made knowing better.
    sqlx::query(
        "UPDATE accounts a SET opening_balance_minor = a.opening_balance_minor - (b.opening_after_minor - b.opening_before_minor)
         FROM import_batches b
         WHERE b.id = $1 AND a.id = b.account_id AND b.opening_after_minor IS NOT NULL
           AND (b.opening_choice = 'keep' OR a.opening_balance_minor = b.opening_after_minor)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE accounts a SET opening_balance_minor = a.opening_balance_minor - s.shift_minor
         FROM import_opening_shifts s WHERE s.batch_id = $1 AND a.id = s.account_id",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let touched: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT account_id FROM transactions WHERE import_batch_id = $1 AND account_id <> $2",
    )
    .bind(id)
    .bind(account_id)
    .fetch_all(&mut *tx)
    .await?;
    if card_bill {
        balances::unsettle(&mut tx, account_id).await?;
    } else {
        balances::settle(&mut tx, account_id).await?;
    }
    for a in touched {
        balances::settle(&mut tx, a).await?;
    }
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "removed": removed })))
}

async fn discard(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query(
        "DELETE FROM import_batches WHERE id = $1 AND user_id = $2 AND status <> 'committed'",
    )
    .bind(id)
    .bind(user.id)
    .execute(&state.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/imports/preview", post(preview))
        .route("/imports", post(stage).get(list_batches))
        .layer(DefaultBodyLimit::max(MAX_FILE_BYTES * 4 / 3 + 4096))
        .route(
            "/imports/{id}",
            get(get_batch).patch(patch_rows).delete(discard),
        )
        .route("/imports/{id}/commit", post(commit))
        .route("/imports/{id}/undo", post(undo))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        assert_eq!(parse_amount("1,234.56", ".", 2), Some(123_456));
        assert_eq!(parse_amount("(1,234.50)", ".", 2), Some(-123_450));
        assert_eq!(parse_amount("1.234,56", ",", 2), Some(123_456));
        assert_eq!(parse_amount("₹ 500 Dr", ".", 2), Some(-50_000));
        assert_eq!(parse_amount("12.50-", ".", 2), Some(-1_250));
        assert_eq!(parse_amount("-7", ".", 2), Some(-700));
        assert_eq!(parse_amount("500", ".", 0), Some(500));
        assert_eq!(parse_amount("", ".", 2), Some(0));
        assert_eq!(parse_amount("$-45.10", ".", 2), Some(-4_510));
        assert_eq!(parse_amount("$(45.10)", ".", 2), Some(-4_510));
        assert_eq!(parse_amount("USD \u{2212}45.10", ".", 2), Some(-4_510));
        assert_eq!(parse_amount("-4,50 \u{20ac}", ",", 2), Some(-450));
        assert_eq!(parse_amount("99999999999999999", ".", 2), None);
        assert_eq!(
            guess_decimal(
                &[vec!["h".into()], vec!["4,50 \u{20ac}".into()]],
                0,
                Some(0)
            ),
            ","
        );
        assert!(
            contains_word("shell 1234", "shell")
                && !contains_word("current account", "rent")
                && !contains_word("aldine hotel", "aldi")
        );
        assert_eq!(parse_amount("abc", ".", 2), None);
        assert_eq!(parse_amount("1.2.3", ".", 2), None);
        assert_eq!(parse_amount("10.555", ".", 2), None);
        assert_eq!(parse_amount("10.500", ".", 2), Some(1_050));
    }

    #[test]
    fn dates() {
        let d = |y, m, dd| NaiveDate::from_ymd_opt(y, m, dd);
        assert_eq!(parse_date("05/12/2026", "dmy"), d(2026, 12, 5));
        assert_eq!(parse_date("05/12/2026", "mdy"), d(2026, 5, 12));
        assert_eq!(parse_date("2026-12-05", "ymd"), d(2026, 12, 5));
        assert_eq!(parse_date("5-Dec-26", "dmy"), d(2026, 12, 5));
        assert_eq!(parse_date("Dec 5, 2026", "mdy"), d(2026, 12, 5));
        assert_eq!(parse_date("2026-12-05T10:30:00", "ymd"), d(2026, 12, 5));
        assert_eq!(parse_date("05 Dec 2026 10:30", "dmy"), d(2026, 12, 5));
        assert_eq!(parse_date("Dec 5, 2026 3:04 PM", "mdy"), d(2026, 12, 5));
        assert_eq!(parse_date("05/12/2026 14:22:01", "dmy"), d(2026, 12, 5));
        assert_eq!(parse_date("2026-12-05 10:30:00", "ymd"), d(2026, 12, 5));
        assert_eq!(parse_date("2026-12-05T10:30:00Z", "ymd"), d(2026, 12, 5));
        assert_eq!(parse_date("31/02/2026", "dmy"), None);
        assert_eq!(parse_date("hello", "dmy"), None);
    }

    #[test]
    fn csv_quotes_and_preamble() {
        let t = "Statement for A\n\nDate,Narration,Debit,Credit\n01/12/2026,\"Coffee, large\",4.50,\n02/12/2026,Salary,,1000.00\n";
        let rows = parse_csv(t, detect_delimiter(t));
        assert_eq!(rows[2][1], "Coffee, large");
        let m = guess_mapping(&rows).unwrap();
        assert_eq!(m.header_row, 1);
        assert_eq!(m.debit_col, Some(2));
        let out = apply_mapping(&rows, &m, 2).unwrap();
        assert_eq!(out.rows.len(), 2);
        assert_eq!(out.rows[0].amount, -450);
        assert_eq!(out.rows[1].amount, 100_000);
    }

    fn read_amounts(t: &str, card: bool) -> Vec<i64> {
        let rows = parse_csv(t, ',');
        let mut m = guess_mapping(&rows).unwrap();
        m.invert = card && lists_spending_as_positive(&rows, &m, 2);
        let out = apply_mapping(&rows, &m, 2).unwrap();
        out.rows.iter().map(|r| r.amount).collect()
    }

    #[test]
    fn which_way_the_money_went() {
        for heading in ["Type", "Dr/Cr", "Txn Kind", "Debit/Credit"] {
            let t = format!("Date,Description,Amount,{heading}\n02/12/2026,Books,100.00,Dr\n03/12/2026,Payment,50.00,Cr\n");
            assert_eq!(read_amounts(&t, true), [-10_000, 5_000], "{heading}");
            assert_eq!(read_amounts(&t, false), [-10_000, 5_000], "{heading}");
        }
        // Only money in is marked, in its own column or after the number.
        let own =
            "Date,Description,Amount,Type\n02/12/2026,Books,100.00,\n03/12/2026,Payment,50.00,CR\n";
        assert_eq!(read_amounts(own, true), [-10_000, 5_000]);
        let beside =
            "Date,Description,Amount\n02/12/2026,Books,100.00\n03/12/2026,Payment,50.00 Cr\n";
        assert_eq!(read_amounts(beside, true), [-10_000, 5_000]);
        // A column that says something else is left alone.
        let kind = "Date,Description,Amount,Type\n02/12/2026,Books,-100.00,Purchase\n03/12/2026,Payment,50.00,Payment\n";
        assert_eq!(read_amounts(kind, true), [-10_000, 5_000]);
    }

    #[test]
    fn plain_card_amounts_are_purchases() {
        let plain = "Date,Description,Amount\n02/12/2026,Books,100.00\n03/12/2026,Tea,20.00\n04/12/2026,Payment,-50.00\n";
        assert_eq!(read_amounts(plain, true), [-10_000, -2_000, 5_000]);
        assert_eq!(read_amounts(plain, false), [10_000, 2_000, -5_000]);
        let signed = "Date,Description,Amount\n02/12/2026,Books,-100.00\n03/12/2026,Tea,-20.00\n04/12/2026,Payment,50.00\n";
        assert_eq!(read_amounts(signed, true), [-10_000, -2_000, 5_000]);
    }

    #[test]
    fn semicolon_and_decimal_comma() {
        let t = "Datum;Beschreibung;Betrag\n05.12.2026;Rewe;-12,40\n06.12.2026;Gehalt;2.500,00\n";
        assert_eq!(detect_delimiter(t), ';');
        let rows = parse_csv(t, ';');
        let m = guess_mapping(&rows);
        assert!(
            m.is_none(),
            "German headers aren't auto-guessed; the user maps them"
        );
    }

    #[test]
    fn decoding() {
        assert_eq!(decode(b"\xEF\xBB\xBFabc"), "abc");
        assert_eq!(decode(&[0xFF, 0xFE, b'h', 0, b'i', 0]), "hi");
        assert_eq!(decode(&[b'c', b'a', b'f', 0xE9]), "café");
        assert_eq!(decode(&[0x80]), "€");
    }

    #[test]
    fn sniffing() {
        assert!(sniff(b"%PDF-1.7").is_err());
        assert!(sniff(b"PK\x03\x04..").is_err());
        assert!(sniff(b"").is_err());
        assert!(sniff(b"a,b\n1,2").is_ok());
    }

    #[test]
    fn payees() {
        assert_eq!(
            normalize_payee("UPI/1234567890/AMAZON PAY/ref"),
            "Amazon Pay"
        );
        assert_eq!(
            normalize_payee("POS 4111 STARBUCKS COFFEE"),
            "Starbucks Coffee"
        );
        assert_eq!(normalize_payee("Salary"), "Salary");
        assert_eq!(
            normalize_payee("UPI-ZOMATO LTD-ZOMATO@HDFCBANK-412345678901-PAYMENT FROM PHONE"),
            "Zomato Ltd"
        );
        assert_eq!(normalize_payee("PAYMENT FROM PHONE"), "From Phone");
    }
}
