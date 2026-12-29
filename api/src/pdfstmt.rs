//! PDF statement reading: pull the text out of a bank or card statement, find the transaction lines
//! (date, description, amount) and hand them to the CSV pipeline as rows of `Date, Description, Amount`
//! (money out is negative), so mapping, review, duplicate checks and undo all work unchanged.
//! The file is parsed in memory only. A password, if needed, is used once and never stored or logged.

use chrono::{Datelike, NaiveDate};
use pdf_extract::{Document, PlainTextOutput};
use std::collections::HashMap;

pub enum PdfError {
    NeedPassword,
    WrongPassword,
    Unreadable,
}

/// Blocking: call from `spawn_blocking`. Returns the rows and the statement's text.
pub fn extract_rows(
    bytes: &[u8],
    password: Option<&str>,
) -> Result<(Vec<Vec<String>>, String), PdfError> {
    let probe = Document::load_mem(bytes).map_err(|_| PdfError::Unreadable)?;
    let doc = if probe.is_encrypted() {
        // Many statements are "encrypted" with an empty user password; try that first. Decrypting while loading
        // (rather than afterwards) also covers files that keep their pages inside compressed object streams.
        match Document::load_mem_with_options(
            bytes,
            pdf_extract::LoadOptions::with_password(password.unwrap_or("")),
        ) {
            Ok(d) => d,
            Err(_) => {
                return Err(if password.is_some() {
                    PdfError::WrongPassword
                } else {
                    PdfError::NeedPassword
                })
            }
        }
    } else {
        probe
    };
    let mut text = String::new();
    {
        let mut out = PlainTextOutput::new(&mut text);
        pdf_extract::output_doc(&doc, &mut out).map_err(|_| PdfError::Unreadable)?;
    }
    Ok((parse_text(&text), text))
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn is_month(t: &str) -> bool {
    let t = t.trim_end_matches([',', '.']).to_lowercase();
    // ASCII letters only, so slicing three bytes is always on a character boundary.
    t.len() >= 3 && t.chars().all(|c| c.is_ascii_alphabetic()) && MONTHS.contains(&&t[..3])
}

fn numeric_date(t: &str) -> bool {
    let parts: Vec<&str> = t.split(['/', '-', '.']).collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 4 && p.chars().all(|c| c.is_ascii_digit()))
        && parts.iter().any(|p| p.len() >= 2)
        && (parts[0].len() == 4 || parts[2].len() >= 2)
}

fn digits(s: &str, min: usize, max: usize) -> bool {
    let s = s.trim_end_matches(',');
    (min..=max).contains(&s.len()) && s.chars().all(|c| c.is_ascii_digit())
}

/// How many leading tokens form a date ("12/01/2026" is 1, "12 Jan 2026" is 3), or 0.
fn date_len(tokens: &[&str]) -> usize {
    let t0 = tokens.first().copied().unwrap_or("");
    if numeric_date(t0) {
        return 1;
    }
    // 12 Jan 2026, but not "12 Jan 14 Jan", which is two dates without a year.
    if tokens.len() >= 3
        && digits(t0, 1, 2)
        && is_month(tokens[1])
        && digits(tokens[2], 2, 4)
        && !(tokens[2].len() == 2 && tokens.get(3).is_some_and(|t| is_month(t)))
    {
        return 3;
    }
    // 12-Jan-26 / 12/Jan/2026
    let p: Vec<&str> = t0.split(['-', '/', '.']).collect();
    if p.len() == 3 && digits(p[0], 1, 2) && is_month(p[1]) && digits(p[2], 2, 4) {
        return 1;
    }
    // Jan 12, 2026
    if tokens.len() >= 3 && is_month(t0) && digits(tokens[1], 1, 2) && digits(tokens[2], 4, 4) {
        return 3;
    }
    0
}

/// "12JAN2026" / "12JAN" -> ("12", "JAN", "2026" or "").
fn glued_date(t: &str) -> Option<(&str, &str, &str)> {
    if !t.is_ascii() {
        return None;
    }
    let m = t.find(|c: char| c.is_ascii_alphabetic())?;
    let len = t[m..].bytes().take_while(u8::is_ascii_alphabetic).count();
    let (d, mon, y) = (&t[..m], &t[m..m + len], &t[m + len..]);
    (digits(d, 1, 2)
        && is_month(mon)
        && (y.is_empty() || y.len() == 2 || y.len() == 4)
        && y.bytes().all(|c| c.is_ascii_digit()))
    .then_some((d, mon, y))
}

/// A date printed without its year, as day and month, and how many tokens it takes. `month_first` settles "04/05".
fn day_month(tokens: &[&str], month_first: bool) -> Option<(u32, u32, usize)> {
    let month = |t: &str| {
        let t = t.to_lowercase();
        MONTHS
            .iter()
            .position(|m| t.starts_with(m))
            .map(|i| i as u32 + 1)
    };
    let t0 = tokens.first()?.trim_end_matches(['|', ',', ';']);
    let num = |t: &str| t.trim_end_matches(',').parse::<u32>().ok();
    let (d, m, n) = if let Some((d, mon, "")) = glued_date(t0) {
        (num(d)?, month(mon)?, 1)
    } else if let Some((a, b)) = t0.split_once(['-', '/']) {
        if digits(a, 1, 2) && is_month(b) {
            (num(a)?, month(b)?, 1)
        } else if digits(a, 1, 2) && digits(b, 2, 2) {
            let (a, b) = (num(a)?, num(b)?);
            if month_first {
                (b, a, 1)
            } else {
                (a, b, 1)
            }
        } else {
            return None;
        }
    } else {
        let t1 = tokens.get(1)?.trim_end_matches(['|', ',', ';']);
        if digits(t0, 1, 2) && is_month(t1) {
            (num(t0)?, month(t1)?, 2)
        } else if is_month(t0) && digits(t1, 1, 2) {
            (num(t1)?, month(t0)?, 2)
        } else {
            return None;
        }
    };
    ((1..=31).contains(&d) && (1..=12).contains(&m)).then_some((d, m, n))
}

/// Gives year-less dates their year: the latest one that isn't after the dates printed at the top of the statement.
struct YearGuess {
    latest: NaiveDate,
    month_first: bool,
}

impl YearGuess {
    fn new(text: &str) -> Option<Self> {
        let mut seen: Vec<NaiveDate> = vec![];
        let mut month_first = false;
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            // "04/25" can't be a day and a month, so this statement writes the month first.
            month_first |= day_month(&t, false).is_none() && day_month(&t, true).is_some();
            for i in 0..t.len() {
                let n = date_len(&t[i..]);
                if n > 0 && seen.len() < 3 {
                    let raw = t[i..i + n].join(" ");
                    let ymd = raw.len() > 4 && raw.as_bytes()[..4].iter().all(u8::is_ascii_digit);
                    let first = if ymd { "ymd" } else { "dmy" };
                    seen.extend(
                        crate::imports::parse_date(&raw, first)
                            .or_else(|| crate::imports::parse_date(&raw, "mdy")),
                    );
                }
            }
        }
        Some(Self {
            latest: seen.into_iter().max()?,
            month_first,
        })
    }

    fn date(&self, tokens: &[&str]) -> Option<(String, usize)> {
        let (d, m, n) = day_month(tokens, self.month_first)?;
        // 29 February only exists in some years, so look back a few.
        let date = (0..5)
            .filter_map(|back| NaiveDate::from_ymd_opt(self.latest.year() - back, m, d))
            .find(|x| *x <= self.latest)?;
        Some((date.format("%d %b %Y").to_string(), n))
    }
}

/// The date a line starts with and how many tokens it takes, allowing for what statements print around it: a serial
/// number or table bar before it, a bar or comma after it.
fn leading_date(tokens: &[&str], years: Option<&YearGuess>) -> Option<(String, usize)> {
    let at = |skip: usize| {
        let t: Vec<&str> = tokens[skip..]
            .iter()
            .take(4)
            .map(|t| t.trim_end_matches(['|', ';']))
            .collect();
        let n = date_len(&t);
        if n > 0 {
            return Some((t[..n].join(" "), skip + n));
        }
        if let Some((d, m, y)) = t.first().and_then(|t| glued_date(t)) {
            if !y.is_empty() {
                return Some((format!("{d} {m} {y}"), skip + 1));
            }
        }
        let (d, n) = years?.date(&tokens[skip..])?;
        Some((d, skip + n))
    };
    let t0 = tokens.first()?;
    at(0).or_else(|| (*t0 == "|" || digits(t0, 1, 4)).then(|| at(1)).flatten())
}

/// "14:32", "14:32:05", and the AM/PM that may follow: how many tokens to skip.
fn time_len(tokens: &[&str]) -> usize {
    let Some(t) = tokens.first() else { return 0 };
    let t = t.trim_end_matches(['|', ',']).to_lowercase();
    let core = t.trim_end_matches("am").trim_end_matches("pm");
    let ok = (4..=8).contains(&core.len())
        && core.split(':').count() >= 2
        && core.split(':').all(|p| digits(p, 1, 2) && !p.contains(','));
    if !ok {
        return 0;
    }
    let half = tokens
        .get(1)
        .map(|t| t.trim_end_matches('|').to_lowercase());
    1 + usize::from(matches!(half.as_deref(), Some("am" | "pm")))
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Credit,
    Debit,
}

struct Amount {
    value: f64,
    text: String,
    side: Option<Side>,
}

/// "1,23,456.78", "1.234,56", "-45.00", "₹ 450.00", "450.00Cr" -> normalised "1234.56".
fn parse_amount_token(raw: &str) -> Option<Amount> {
    let mut t = raw.trim().to_string();
    let mut side = None;
    let lower = t.to_lowercase();
    for (suf, s) in [("cr", Side::Credit), ("dr", Side::Debit)] {
        if lower.ends_with(suf) && t.len() > 2 && t.is_char_boundary(t.len() - 2) {
            side = Some(s);
            t.truncate(t.len() - 2);
            break;
        }
    }
    let mut neg = false;
    let mut s: String = t
        .chars()
        .filter(|c| !matches!(c, '₹' | '$' | '£' | '€' | ' '))
        .collect();
    if s.starts_with('(') && s.ends_with(')') {
        neg = true;
        s = s[1..s.len() - 1].to_string();
    }
    if let Some(r) = s.strip_prefix('-') {
        neg = true;
        s = r.to_string();
    } else if let Some(r) = s.strip_prefix('+') {
        s = r.to_string();
    }
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == ',')
    {
        return None;
    }
    // The decimal mark is the last separator when exactly two digits follow it; a statement amount always has them.
    let idx = s.rfind(['.', ','])?;
    let (int, frac) = (&s[..idx], &s[idx + 1..]);
    if frac.len() != 2 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let int: String = int.chars().filter(|c| c.is_ascii_digit()).collect();
    if int.is_empty() && frac.is_empty() {
        return None;
    }
    let text = format!("{}.{frac}", if int.is_empty() { "0" } else { &int });
    let value: f64 = text.parse().ok()?;
    Some(Amount {
        value: if neg { -value } else { value },
        text,
        side,
    })
}

fn is_currency(t: &str) -> bool {
    matches!(
        t.to_lowercase().trim_end_matches('.'),
        "₹" | "$" | "£" | "€" | "`" | "rs" | "inr" | "usd" | "eur" | "gbp" | "aed" | "sgd"
    )
}

/// A card statement's amount, which may have the currency glued to it ("Rs.450.00", "INR450.00", or `glyph`, the
/// stray letter this file's font gives for its currency sign), or its sign or marker after it ("450.00-", "450.00(Cr)").
fn card_amount(raw: &str, glyph: Option<&str>) -> Option<Amount> {
    let low = raw.to_lowercase();
    let mut t = raw;
    for (suf, side) in [
        ("(cr)", Side::Credit),
        ("(dr)", Side::Debit),
        ("cr.", Side::Credit),
    ] {
        if low.ends_with(suf) && raw.is_char_boundary(raw.len() - suf.len()) {
            let mut a = card_amount(&raw[..raw.len() - suf.len()], glyph)?;
            a.side = Some(side);
            return Some(a);
        }
    }
    if let Some(r) = t.strip_suffix('-') {
        let mut a = card_amount(r, glyph)?;
        a.value = -a.value.abs();
        return Some(a);
    }
    let sign = if t.starts_with(['+', '-']) {
        &t[..1]
    } else {
        ""
    };
    t = &t[sign.len()..];
    if let Some(i) = t.find(|c: char| c.is_ascii_digit()) {
        if i > 0 && (is_currency(&t[..i]) || glyph == Some(&t[..i])) {
            t = &t[i..];
        }
    }
    let mut a = parse_amount_token(&format!("{sign}{t}"))?;
    if sign == "+" {
        a.side = Some(Side::Credit);
    }
    Some(a)
}

/// Fonts without a proper character table turn a currency sign or an icon into some letter. It gives itself away by
/// standing next to the amount on most lines: returns the one before the amount and the one after it.
fn stray_letters(text: &str, years: Option<&YearGuess>) -> (Option<String>, Option<String>) {
    let (mut before, mut after) = (HashMap::new(), HashMap::new());
    let mut lines = 0;
    let single = |t: &str| t.chars().count() == 1 && t.chars().all(char::is_alphabetic);
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if leading_date(&t, years).is_none() {
            continue;
        }
        let Some(i) = (t.len().saturating_sub(2)..t.len())
            .rev()
            .find(|i| parse_amount_token(t[*i].trim_start_matches(char::is_alphabetic)).is_some())
        else {
            continue;
        };
        lines += 1;
        let glued = t[i].trim_end_matches(|c: char| !c.is_alphabetic());
        if single(glued) {
            *before.entry(glued.to_string()).or_insert(0) += 1;
        } else if i > 0 && single(t[i - 1]) {
            *before.entry(t[i - 1].to_string()).or_insert(0) += 1;
        }
        if let Some(n) = t.get(i + 1).filter(|n| single(n)) {
            // C, D and M mean credit, debit and an instalment plan.
            if !matches!(n.to_lowercase().as_str(), "c" | "d" | "m") {
                *after.entry(n.to_string()).or_insert(0) += 1;
            }
        }
    }
    let most = |m: HashMap<String, i32>| {
        m.into_iter()
            .max_by_key(|(_, n)| *n)
            .filter(|(_, n)| n * 2 > lines)
            .map(|(k, _)| k)
    };
    (most(before), most(after))
}

const SKIP_WORDS: [&str; 12] = [
    "page",
    "statement",
    "total",
    "opening",
    "closing",
    "balance",
    "continued",
    "brought forward",
    "carried forward",
    "summary",
    "customer",
    "account no",
];

const CREDIT_WORDS: [&str; 9] = [
    "salary",
    "deposit",
    "refund",
    "interest",
    "reversal",
    "cashback",
    "credited",
    "received",
    "payment received",
];

/// Money coming in on a card, for statements that don't mark it with Cr, a sign or a column.
const CARD_CREDIT_WORDS: [&str; 6] = [
    "payment received",
    "thank you",
    "refund",
    "reversal",
    "cashback",
    "card payment",
];

/// One transaction line: its amounts in printed order, and the description when only the last number is the amount.
struct Line {
    date: String,
    desc: String,
    long_desc: String,
    amounts: Vec<Amount>,
}

/// Reads the extracted text of a statement into `Date, Description, Amount` rows (header first).
pub fn parse_text(text: &str) -> Vec<Vec<String>> {
    let rows = read_rows(text, None);
    if rows.len() > 1 {
        return rows;
    }
    // Nothing with a full date. Some cards print only the day and month, so try again with the statement's year.
    // One match could be any sentence that starts with a date, so ask for two.
    match YearGuess::new(text) {
        Some(years) => {
            let again = read_rows(text, Some(&years));
            if again.len() > 2 {
                again
            } else {
                rows
            }
        }
        None => rows,
    }
}

fn read_rows(text: &str, years: Option<&YearGuess>) -> Vec<Vec<String>> {
    let lower = text.to_lowercase();
    let due = [
        "total amount due",
        "minimum amount due",
        "minimum payment",
        "payment due date",
    ]
    .iter()
    .any(|k| lower.contains(k));
    let card = due || lower.contains("credit card");
    let (glyph, icon) = if card {
        stray_letters(text, years)
    } else {
        (None, None)
    };
    let glyph = glyph.as_deref();
    let is_amount = |t: &str| {
        if card {
            card_amount(t, glyph)
        } else {
            parse_amount_token(t)
        }
    };

    let mut found: Vec<Line> = vec![];
    let mut opening: Option<f64> = None;
    let mut last_line_ends_dt = false;
    // The previous line was a finished transaction; a following dateless line ending in a D/C marker shares its date.
    let mut prev_was_row = false;
    let mut last_date = String::new();
    // A dated line whose amount wraps onto the next line waits here: (date, description so far, lines joined).
    let mut pending: Option<(String, String, usize)> = None;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        // "Value Dt" wrapping so the date lands at the start of the next line is not a new transaction.
        let follows_row = std::mem::take(&mut prev_was_row);
        let after_dt = last_line_ends_dt;
        last_line_ends_dt = tokens
            .last()
            .is_some_and(|t| t.eq_ignore_ascii_case("dt") || t.eq_ignore_ascii_case("date"));
        let start = if after_dt && pending.is_some() {
            None
        } else {
            leading_date(&tokens, years)
        };
        let (date, prefix, mut rest): (String, String, &[&str]) = if start.is_none() {
            let l = line.to_lowercase();
            // An opening-balance line seeds the running balance used to tell debits from credits.
            if l.contains("opening balance") || l.contains("balance brought forward") {
                if let Some(a) = tokens.iter().rev().find_map(|t| parse_amount_token(t)) {
                    if found.is_empty() {
                        opening = Some(a.value);
                    }
                }
                continue;
            }
            let has_amount = tokens.iter().any(|t| is_amount(t).is_some());
            if SKIP_WORDS.iter().any(|w| l.contains(w)) {
                pending = None;
                continue;
            }
            let marker = tokens
                .last()
                .is_some_and(|t| matches!(t.to_lowercase().as_str(), "cr" | "dr" | "c" | "d"));
            if pending.is_none() && follows_row && has_amount && marker && !last_date.is_empty() {
                // e.g. "IGST DB @ 18.00% 262.74 D" printed under the interest line it belongs to.
                (last_date.clone(), String::new(), &tokens[..])
            } else if let Some((d, desc, n)) = pending.take() {
                if has_amount {
                    (d, desc, &tokens[..])
                } else {
                    if n < 8 && line.len() < 90 {
                        pending = Some((d, format!("{desc} {line}"), n + 1));
                    }
                    continue;
                }
            } else {
                continue;
            }
        } else {
            pending = None;
            let (date, n) = start.unwrap_or_default();
            (date, String::new(), &tokens[n..])
        };
        let trim_start = |r: &mut &[&str]| {
            while r.first().is_some_and(|t| *t == "|") {
                *r = &r[1..];
            }
            if card {
                *r = &r[time_len(r)..];
            }
        };
        trim_start(&mut rest);
        // A second leading date is the value date; ignore it.
        let d2 = date_len(rest);
        if d2 > 0 {
            rest = &rest[d2..];
        } else if let Some((_, n)) = years.and_then(|y| y.date(rest)) {
            rest = &rest[n..];
        }
        trim_start(&mut rest);
        // "FP EMI 05/06 1,000.00 M": an instalment of a purchase that is already on the card, so not new spending.
        // The statement's own totals leave these out too.
        if let (true, [.., amount, "M"]) = (card, rest) {
            if is_amount(amount).is_some() {
                prev_was_row = true;
                last_date = date;
                continue;
            }
        }
        // Amounts sit at the end: the transaction amount, then often a running balance.
        let mut amounts: Vec<Amount> = vec![];
        let mut end = rest.len();
        // Where the description stops if only the last number is the amount.
        let mut last_start = end;
        // Icons, table bars and empty-column dashes after the amount.
        while card
            && end > 1
            && (icon.as_deref() == Some(rest[end - 1])
                || (rest[end - 1].chars().count() == 1
                    && !rest[end - 1].chars().all(char::is_alphanumeric)))
        {
            end -= 1;
        }
        while end > 0 && amounts.len() < 3 {
            let tok = rest[end - 1];
            // "Cr" / "Dr" can be a separate token right after the number.
            let marker = tok.to_lowercase();
            let marker = marker.trim_matches(['(', ')', '.']);
            let mut side = None;
            if matches!(marker, "cr" | "dr" | "c" | "d")
                && end >= 2
                && is_amount(rest[end - 2]).is_some()
            {
                side = Some(if marker.starts_with('c') {
                    Side::Credit
                } else {
                    Side::Debit
                });
                end -= 1;
            }
            let Some(mut a) = is_amount(rest[end - 1]) else {
                break;
            };
            a.side = side.or(a.side);
            end -= 1;
            if card {
                // The currency and the sign can stand apart from the number, in either order.
                while end > 0 {
                    match rest[end - 1] {
                        "+" => a.side = Some(Side::Credit),
                        "-" => a.value = -a.value.abs(),
                        t if is_currency(t) || glyph == Some(t) => {}
                        _ => break,
                    }
                    end -= 1;
                }
                // "+ 12" before the amount is reward points earned.
                if end >= 2 && rest[end - 2] == "+" && digits(rest[end - 1], 1, 6) {
                    end -= 2;
                }
            }
            if amounts.is_empty() {
                last_start = end;
            }
            amounts.push(a);
        }
        amounts.reverse();
        let words = |to: usize| {
            format!("{prefix} {}", rest[..to].join(" "))
                .trim()
                .trim_end_matches(" |")
                .to_string()
        };
        let desc = words(end);
        if amounts.is_empty() {
            if !desc.is_empty() {
                pending = Some((date, desc, 1));
            }
            continue;
        }
        if desc.is_empty() {
            continue;
        }
        prev_was_row = true;
        last_date = date.clone();
        found.push(Line {
            date,
            desc,
            long_desc: words(last_start),
            amounts,
        });
    }

    // Is the last number on each line really a running balance? It is when it follows from the line before.
    let (mut pairs, mut follows) = (0, 0);
    let mut prev = opening;
    for l in &found {
        let n = l.amounts.len();
        let bal = (n >= 2).then(|| l.amounts[n - 1].value);
        if let (Some(p), Some(b)) = (prev, bal) {
            pairs += 1;
            let moved = |a: &Amount| ((p - b).abs() - a.value.abs()).abs() < 0.006;
            follows += i32::from(l.amounts[..n - 1].iter().any(moved));
        }
        prev = bal;
    }
    let running = follows > 0 && follows * 2 >= pairs;
    // A bank account that merely paid a credit card bill is not a card statement.
    let card = card && (due || !running);
    let has_columns = text.lines().any(|l| {
        let l = l.to_lowercase();
        l.contains("debit") && l.contains("credit") && !l.contains("credit card")
    });
    let marks_credits = found.iter().any(|l| {
        l.amounts
            .iter()
            .any(|a| a.side == Some(Side::Credit) || a.value < 0.0)
            || (has_columns && l.amounts.len() > 1)
    });

    let mut rows: Vec<(String, String, bool, String)> = vec![];
    let mut prev_balance = opening;
    for l in found {
        let amounts = &l.amounts;
        let n = amounts.len();
        if card && !running {
            // Purchases are plain amounts; payments and refunds are marked Cr, signed, or in their own column.
            // Earlier numbers on the line (a foreign amount, a rate) belong to the description.
            let last = &amounts[n - 1];
            let (amt, desc, credit) = if n >= 2 && last.value == 0.0 {
                (&amounts[n - 2], l.desc, false)
            } else if n >= 2 && has_columns && amounts[n - 2].value == 0.0 {
                (last, l.desc, true)
            } else {
                (last, l.long_desc, false)
            };
            let low = desc.to_lowercase();
            let credit = credit
                || amt.side == Some(Side::Credit)
                || amt.value < 0.0
                || (!marks_credits && CARD_CREDIT_WORDS.iter().any(|w| low.contains(w)));
            rows.push((l.date, desc, !credit, amt.text.clone()));
            continue;
        }
        let dlow = l.desc.to_lowercase();
        // Withdrawal, deposit and closing balance columns: both money columns are printed, one of them 0.00.
        let split_cols = n >= 3;
        let (amt, balance) = match n {
            1 => (&amounts[0], None),
            2 => (&amounts[0], Some(&amounts[1])),
            _ => {
                let (w, d) = (&amounts[n - 3], &amounts[n - 2]);
                (if w.value == 0.0 { d } else { w }, Some(&amounts[n - 1]))
            }
        };
        let magnitude = amt.value.abs();
        // Money out is negative.
        let out = if split_cols {
            amounts[n - 3].value != 0.0 || amounts[n - 2].value == 0.0
        } else if card {
            !(amt.side == Some(Side::Credit) || amt.value < 0.0)
        } else if let (Some(prev), Some(bal)) = (prev_balance, balance) {
            if (prev - magnitude - bal.value).abs() < 0.006 {
                true
            } else if (prev + magnitude - bal.value).abs() < 0.006 {
                false
            } else {
                amt.side != Some(Side::Credit) && !CREDIT_WORDS.iter().any(|w| dlow.contains(w))
            }
        } else {
            match amt.side {
                Some(Side::Credit) => false,
                Some(Side::Debit) => true,
                None => amt.value < 0.0 || !CREDIT_WORDS.iter().any(|w| dlow.contains(w)),
            }
        };
        if let Some(b) = balance {
            prev_balance = Some(b.value);
        }
        rows.push((l.date, l.desc, out, amt.text.clone()));
    }

    let mut out = vec![vec![
        "Date".to_string(),
        "Description".into(),
        "Amount".into(),
    ]];
    for (date, desc, spent, amount) in rows {
        let zero = amount.bytes().all(|c| matches!(c, b'0' | b'.'));
        let signed = if spent && !zero {
            format!("-{amount}")
        } else {
            amount
        };
        out.push(vec![date, desc, signed]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_in_indian_and_european_styles() {
        assert_eq!(parse_amount_token("1,23,456.78").unwrap().text, "123456.78");
        assert_eq!(parse_amount_token("1.234,56").unwrap().text, "1234.56");
        assert_eq!(parse_amount_token("₹450.00").unwrap().text, "450.00");
        assert!(parse_amount_token("450").is_none());
        assert!(parse_amount_token("REF12345").is_none());
        assert!(parse_amount_token("450.00Cr").unwrap().side == Some(Side::Credit));
    }

    #[test]
    fn bank_statement_uses_running_balance_for_direction() {
        let t = "Opening Balance 1,000.00\n01/12/2026 Coffee Shop 4.50 995.50\n02/12/2026 Salary Acme 2,000.00 2,995.50\n03/12/2026 Rent 500.00 2,495.50\n";
        let r = parse_text(t);
        assert_eq!(r[1], vec!["01/12/2026", "Coffee Shop", "-4.50"]);
        assert_eq!(r[2][2], "2000.00");
        assert_eq!(r[3][2], "-500.00");
    }

    #[test]
    fn card_statement_treats_plain_amounts_as_spending() {
        let t = "Credit Card Statement\nTotal Amount Due 120.00\n05 Dec 2026 AMAZON PAY 99.00\n06 Dec 2026 PAYMENT RECEIVED 500.00 Cr\n";
        let r = parse_text(t);
        assert_eq!(r[1], vec!["05 Dec 2026", "AMAZON PAY", "-99.00"]);
        assert_eq!(r[2][2], "500.00");
    }

    #[test]
    fn wrapped_descriptions_join_and_footers_do_not() {
        let t = "01/12/2026 UPI/12345/Grocer\nTransfer ref 99 -250.00\nPage 1 of 2\n";
        let r = parse_text(t);
        assert_eq!(r.len(), 2);
        assert!(r[1][1].starts_with("UPI/12345/Grocer"));
    }

    #[test]
    fn three_column_layout_with_wrapped_narration_and_value_dates() {
        let t = "Txn Date Narration Withdrawals Deposits Closing Balance\n\
01/11/2026 IB BILLPAY\nDR-SOMETHING Value Dt\n01/11/2026 Ref 1793514229796377\n 4,65,774.00 0.00 57,600.64\n\n\
01/11/2026 IB FD INT PAID-503\nValue Dt 01/11/2026 0.00 4,258.00 61,858.64\n\n\
Page 2 of 11\nCustomer ID\nAccount Number\n\
06/11/2026 UPI-SHOP-1\n-2\n-3\n-4\n-5 Value Dt 06/11/2026\n 500.00 0.00 61,358.64\n";
        let r = parse_text(t);
        assert_eq!(r.len(), 4);
        assert_eq!(r[1][2], "-465774.00");
        assert_eq!(r[2][2], "4258.00");
        assert_eq!(r[3][2], "-500.00");
        assert!(r[3][1].starts_with("UPI-SHOP-1"));
    }

    #[test]
    fn short_year_dates_and_single_letter_markers_with_dateless_followers() {
        let t = "Credit Card Statement\n15 Oct 26 UPI-SHOP 10.00 C\n15 Nov 26 PAYMENT RECEIVED 1,26,592.63 C\n15 Nov 26 FP EMI 05/06 21,816.09 M\n15 Nov 26 INTEREST ON EMI 285.81 D\nIGST DB @ 18.00% 262.74 D\n";
        let r = parse_text(t);
        assert_eq!(r.len(), 5);
        assert_eq!(r[1], vec!["15 Oct 26", "UPI-SHOP", "10.00"]);
        assert_eq!(r[2][2], "126592.63");
        assert_eq!(r[3][2], "-285.81");
        assert_eq!(r[4], vec!["15 Nov 26", "IGST DB @ 18.00%", "-262.74"]);
    }

    /// Reads an invented card statement and returns "date|description|amount" per row.
    fn card(lines: &str) -> Vec<String> {
        let t = format!("Example Bank Credit Card\nStatement Date 15/04/2026\nTotal Amount Due\n{lines}\nPage 1 of 2\n");
        parse_text(&t)[1..].iter().map(|r| r.join("|")).collect()
    }

    #[test]
    fn card_dates_with_bars_times_and_serial_numbers() {
        let want = ["05/04/2026|CORNER SHOP|-1250.00", "06/04/2026|BOOKS|99.00"];
        for t in [
            "05/04/2026| 14:32 CORNER SHOP 1,250.00\n06/04/2026| 09:05 BOOKS 99.00 Cr",
            "05/04/2026 | 14:32:10 | CORNER SHOP | 1,250.00 |\n06/04/2026 | 09:05:00 | BOOKS | 99.00 Cr |",
            "| 05/04/2026 | CORNER SHOP | 1,250.00 |\n| 06/04/2026 | BOOKS | -99.00 |",
            "1 05/04/2026 02:32 PM CORNER SHOP 1,250.00\n2 06/04/2026 9:05am BOOKS 99.00 CR",
            "05/04/2026 06/04/2026 CORNER SHOP 1,250.00\n06/04/2026 07/04/2026 BOOKS 99.00CR",
        ] {
            assert_eq!(card(t), want, "{t}");
        }
    }

    #[test]
    fn card_amounts_with_currencies_signs_and_markers() {
        for (paid, back) in [
            ("₹1,250.00", "₹99.00 Cr"),
            ("₹ 1,250.00", "+ ₹ 99.00"),
            ("Rs.1,250.00", "Rs. 99.00 (Cr)"),
            ("INR 1,250.00", "- INR 99.00"),
            ("1,250.00 Dr", "99.00-"),
            ("1,250.00", "(99.00)"),
            ("+ 12 C 1,250.00 l", "+ C 99.00 l"),
            ("+ 12 ` 1,250.00 >", "+ ` 99.00 >"),
            ("C1,250.00", "+C99.00"),
        ] {
            let t = format!("05/04/2026 CORNER SHOP {paid}\n06/04/2026 BOOKS {back}\n");
            assert_eq!(
                card(&t),
                ["05/04/2026|CORNER SHOP|-1250.00", "06/04/2026|BOOKS|99.00"],
                "{t}"
            );
        }
    }

    #[test]
    fn a_single_letter_that_is_part_of_the_name_stays() {
        assert_eq!(
            card("05/04/2026 VITAMIN C 40.00\n06/04/2026 BOOKS 99.00\n07/04/2026 PLAN B 10.00"),
            [
                "05/04/2026|VITAMIN C|-40.00",
                "06/04/2026|BOOKS|-99.00",
                "07/04/2026|PLAN B|-10.00"
            ]
        );
    }

    #[test]
    fn card_foreign_amounts_are_not_mistaken_for_the_charge() {
        assert_eq!(
            card("05/04/2026 WEB HOST USD 12.50 1,050.00\n06/04/2026 HOTEL EUR 80.00 7,900.00"),
            [
                "05/04/2026|WEB HOST USD 12.50|-1050.00",
                "06/04/2026|HOTEL EUR 80.00|-7900.00"
            ]
        );
    }

    #[test]
    fn card_debit_and_credit_columns() {
        assert_eq!(
            card("Date Details Debit Credit\n05/04/2026 CORNER SHOP 1,250.00 0.00\n06/04/2026 NEFT 0.00 500.00\n07/04/2026 REFUND POLICY BOOKS 99.00 0.00"),
            [
                "05/04/2026|CORNER SHOP|-1250.00",
                "06/04/2026|NEFT|500.00",
                "07/04/2026|REFUND POLICY BOOKS|-99.00"
            ]
        );
    }

    #[test]
    fn card_payments_without_any_mark_are_known_by_their_words() {
        assert_eq!(
            card("05/04/2026 CORNER SHOP 1,250.00\n06/04/2026 PAYMENT RECEIVED THANK YOU 500.00"),
            [
                "05/04/2026|CORNER SHOP|-1250.00",
                "06/04/2026|PAYMENT RECEIVED THANK YOU|500.00"
            ]
        );
    }

    #[test]
    fn card_dates_without_a_year_or_run_together() {
        for (a, b) in [
            ("28 DEC", "05 APR"),
            ("Dec 28", "Apr 05"),
            ("28-Dec", "05-Apr"),
            ("28DEC", "05APR"),
            ("28/12", "05/04"),
            ("12/28", "04/05"),
        ] {
            let t = format!("{a} CORNER SHOP 1,250.00\n{b} {b} BOOKS 99.00 CR");
            assert_eq!(
                card(&t),
                [
                    "28 Dec 2025|CORNER SHOP|-1250.00",
                    "05 Apr 2026|BOOKS|99.00"
                ],
                "{t}"
            );
        }
        assert_eq!(card("05APR2026 SHOP 10.00"), ["05 APR 2026|SHOP|-10.00"]);
        assert_eq!(card("05/Apr/2026 SHOP 10.00"), ["05/Apr/2026|SHOP|-10.00"]);
        // One sentence starting with a day and month is not a statement full of transactions.
        assert!(card("20 May is the last day to pay 500.00").is_empty());
    }

    #[test]
    fn card_instalment_lines_are_left_out_and_never_join_the_next_line() {
        assert_eq!(
            card("15 Nov 26 FP EMI 05/06(EXCL TAX 26.00) 2,000.00 M\nIGST DB @ 18.00% 26.00 D\n16 Nov 26 FP EMI 01/03 500.00 M\nLate fee notice 750.00\n17 Nov 26 BOOKS 99.00 D"),
            ["15 Nov 26|IGST DB @ 18.00%|-26.00", "17 Nov 26|BOOKS|-99.00"]
        );
    }

    #[test]
    fn card_rows_that_wrap_before_the_amount() {
        assert_eq!(
            card("05/04/2026| 23:59 TAX-RATE 18.0 -27 (Ref#\n\n00012345)  C 45.50 l\n06/04/2026| 10:00 BOOKS + 1  C 99.00 l"),
            [
                "05/04/2026|TAX-RATE 18.0 -27 (Ref# 00012345)|-45.50",
                "06/04/2026|BOOKS|-99.00"
            ]
        );
    }

    #[test]
    fn a_bank_account_that_paid_a_card_bill_is_still_a_bank_account() {
        let t = "Opening Balance 1,000.00\n01/12/2026 CREDIT CARD PAYMENT 400.00 600.00\n02/12/2026 NEFT ACME 2,000.00 2,600.00\n";
        let r = parse_text(t);
        assert_eq!((r[1][2].as_str(), r[2][2].as_str()), ("-400.00", "2000.00"));
    }
}
