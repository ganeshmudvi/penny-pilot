//! PDF statement reading: pull the text out of a bank or card statement, find the transaction lines
//! (date, description, amount) and hand them to the CSV pipeline as rows of `Date, Description, Amount`
//! (money out is negative), so mapping, review, duplicate checks and undo all work unchanged.
//! The file is parsed in memory only. A password, if needed, is used once and never stored or logged.

use pdf_extract::{Document, PlainTextOutput};

pub enum PdfError {
    NeedPassword,
    WrongPassword,
    Unreadable,
}

/// Blocking: call from `spawn_blocking`.
pub fn extract_rows(bytes: &[u8], password: Option<&str>) -> Result<Vec<Vec<String>>, PdfError> {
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
    Ok(parse_text(&text))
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

/// How many leading tokens form a date ("12/01/2026" is 1, "12 Jan 2026" is 3), or 0.
fn date_len(tokens: &[&str]) -> usize {
    let t0 = tokens.first().copied().unwrap_or("");
    if numeric_date(t0) {
        return 1;
    }
    let digits = |s: &str, min: usize, max: usize| {
        let s = s.trim_end_matches(',');
        (min..=max).contains(&s.len()) && s.chars().all(|c| c.is_ascii_digit())
    };
    // 12 Jan 2026 / 12-Jan-26
    if tokens.len() >= 3 && digits(t0, 1, 2) && is_month(tokens[1]) && digits(tokens[2], 2, 4) {
        return 3;
    }
    if t0.contains('-') {
        let p: Vec<&str> = t0.split('-').collect();
        if p.len() == 3 && digits(p[0], 1, 2) && is_month(p[1]) && digits(p[2], 2, 4) {
            return 1;
        }
    }
    // Jan 12, 2026
    if tokens.len() >= 3 && is_month(t0) && digits(tokens[1], 1, 2) && digits(tokens[2], 4, 4) {
        return 3;
    }
    0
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

/// Reads the extracted text of a statement into `Date, Description, Amount` rows (header first).
pub fn parse_text(text: &str) -> Vec<Vec<String>> {
    let lower = text.to_lowercase();
    let card = [
        "credit card",
        "total amount due",
        "minimum amount due",
        "minimum payment",
        "payment due date",
    ]
    .iter()
    .any(|k| lower.contains(k));

    struct Row {
        date: String,
        desc: String,
        amount: f64,
        text: String,
    }
    let mut rows: Vec<Row> = vec![];
    let mut prev_balance: Option<f64> = None;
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
        let dl = if after_dt && pending.is_some() {
            0
        } else {
            date_len(&tokens)
        };
        let (date, prefix, mut rest): (String, String, &[&str]) = if dl == 0 {
            let l = line.to_lowercase();
            // An opening-balance line seeds the running balance used to tell debits from credits.
            if l.contains("opening balance") || l.contains("balance brought forward") {
                if let Some(a) = tokens.iter().rev().find_map(|t| parse_amount_token(t)) {
                    prev_balance = Some(a.value);
                }
                continue;
            }
            let has_amount = tokens.iter().any(|t| parse_amount_token(t).is_some());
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
            (tokens[..dl].join(" "), String::new(), &tokens[dl..])
        };
        // A second leading date is the value date; ignore it.
        let d2 = date_len(rest);
        if d2 > 0 {
            rest = &rest[d2..];
        }
        // Amounts sit at the end: the transaction amount, then often a running balance.
        let mut amounts: Vec<Amount> = vec![];
        let mut end = rest.len();
        while end > 0 && amounts.len() < 3 {
            let tok = rest[end - 1];
            // "Cr" / "Dr" can be a separate token right after the number.
            if matches!(tok.to_lowercase().as_str(), "cr" | "dr" | "c" | "d") && end >= 2 {
                if let Some(mut a) = parse_amount_token(rest[end - 2]) {
                    a.side = Some(
                        if tok.eq_ignore_ascii_case("cr") || tok.eq_ignore_ascii_case("c") {
                            Side::Credit
                        } else {
                            Side::Debit
                        },
                    );
                    amounts.push(a);
                    end -= 2;
                    continue;
                }
            }
            match parse_amount_token(tok) {
                Some(a) => {
                    amounts.push(a);
                    end -= 1;
                }
                None => break,
            }
        }
        amounts.reverse();
        let desc = format!("{prefix} {}", rest[..end].join(" "))
            .trim()
            .to_string();
        if amounts.is_empty() {
            if !desc.is_empty() {
                pending = Some((date, desc, 1));
            }
            continue;
        }
        if desc.is_empty() {
            continue;
        }
        let dlow = desc.to_lowercase();
        // Withdrawal, deposit and closing balance columns: both money columns are printed, one of them 0.00.
        let split_cols = amounts.len() >= 3;
        let (amt, balance) = match amounts.len() {
            1 => (&amounts[0], None),
            2 => (&amounts[0], Some(&amounts[1])),
            n => {
                let (w, d) = (&amounts[n - 3], &amounts[n - 2]);
                (if w.value == 0.0 { d } else { w }, Some(&amounts[n - 1]))
            }
        };
        let magnitude = amt.value.abs();
        // Money out is negative.
        let out = if split_cols {
            let n = amounts.len();
            amounts[n - 3].value != 0.0 || amounts[n - 2].value == 0.0
        } else if card {
            // Card statements list purchases as plain amounts and payments or refunds as Cr or negative.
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
        prev_was_row = true;
        last_date = date.clone();
        rows.push(Row {
            date,
            desc: desc.trim().to_string(),
            amount: if out { -magnitude } else { magnitude },
            text: amt.text.clone(),
        });
    }

    let mut out = vec![vec![
        "Date".to_string(),
        "Description".into(),
        "Amount".into(),
    ]];
    for r in rows {
        let _ = r.amount;
        let signed = if r.amount < 0.0 {
            format!("-{}", r.text)
        } else {
            r.text
        };
        out.push(vec![r.date, r.desc, signed]);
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
}
