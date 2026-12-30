//! The opening and closing balance a statement prints about itself, in a summary at its start or end, and what they
//! mean for the account's own opening balance when the statement is imported.

use std::collections::HashSet;

use chrono::NaiveDate;
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{accounts::SIGNED_AMOUNT, error::AppResult, unconfirmed::ROW_ADDS};

/// Balances as plain decimals ("231552.78", "-40.00").
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Ends {
    pub opening: Option<String>,
    pub closing: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Label {
    Opening,
    Closing,
    /// Another figure of the summary (a count or a total), which takes up a place in a row of values.
    Other,
}

/// Longest first, so "opening balance" is not read as "opening bal" and a leftover.
const LABELS: &[(&[&str], Label)] = &[
    (&["balance", "brought", "forward"], Label::Opening),
    (&["balance", "carried", "forward"], Label::Closing),
    (&["opening", "balance"], Label::Opening),
    (&["opening", "bal"], Label::Opening),
    (&["brought", "forward"], Label::Opening),
    (&["b/f"], Label::Opening),
    (&["closing", "balance"], Label::Closing),
    (&["closing", "bal"], Label::Closing),
    (&["carried", "forward"], Label::Closing),
    (&["c/f"], Label::Closing),
    (&["dr", "count"], Label::Other),
    (&["cr", "count"], Label::Other),
    (&["debit", "count"], Label::Other),
    (&["credit", "count"], Label::Other),
    (&["total", "debits"], Label::Other),
    (&["total", "credits"], Label::Other),
    (&["total", "debit"], Label::Other),
    (&["total", "credit"], Label::Other),
    (&["total", "withdrawals"], Label::Other),
    (&["total", "deposits"], Label::Other),
    (&["debits"], Label::Other),
    (&["credits"], Label::Other),
    (&["withdrawals"], Label::Other),
    (&["deposits"], Label::Other),
];

/// A number as printed, whatever its separators, as a plain decimal and whether it had its two decimals.
fn number(raw: &str) -> Option<(String, bool)> {
    let low = raw.to_lowercase();
    let mut t = low.trim_matches([':', '|', ';']);
    let mut neg = false;
    for (suffix, minus) in [("dr", true), ("cr", false)] {
        if let Some(r) = t.strip_suffix(suffix) {
            t = r;
            neg = minus;
        }
    }
    for p in ["₹", "$", "£", "€", "rs.", "rs", "inr"] {
        t = t.strip_prefix(p).unwrap_or(t);
    }
    if let Some(r) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        t = r;
        neg = true;
    }
    if let Some(r) = t.strip_prefix('-').or_else(|| t.strip_suffix('-')) {
        t = r;
        neg = true;
    }
    if !t.starts_with(|c: char| c.is_ascii_digit())
        || !t
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
    {
        return None;
    }
    let mark = t.rfind(['.', ',']).filter(|i| t.len() - i == 3);
    let (whole, cents) = mark.map_or((t, ""), |i| (&t[..i], &t[i + 1..]));
    let whole: String = whole.chars().filter(char::is_ascii_digit).collect();
    let sign = if neg { "-" } else { "" };
    Some(if cents.is_empty() {
        (format!("{sign}{whole}"), false)
    } else {
        (format!("{sign}{whole}.{cents}"), true)
    })
}

fn is_filler(t: &str) -> bool {
    matches!(
        t.trim_matches([':', '|', '-', '.', '=']),
        "" | "₹" | "rs" | "inr" | "$" | "£" | "€"
    )
}

/// The numbers of a line that holds nothing else, joining a separate "Dr" to the number before it.
fn only_numbers(line: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for t in line.split_whitespace() {
        let low = t.to_lowercase();
        match low.as_str() {
            "dr" => {
                let last = out.last_mut()?;
                if !last.starts_with('-') {
                    last.insert(0, '-');
                }
            }
            "cr" => {}
            _ if is_filler(&low) => {}
            _ => out.push(number(&low)?.0),
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Looks for the balances in a statement's text. Labels can have their value beside them or underneath, alone or in a
/// row of several. The first opening and the last closing balance count, since some banks repeat both on every page.
pub fn find<'a>(lines: impl Iterator<Item = &'a str>) -> Ends {
    let lines: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
    let mut ends = Ends::default();
    for (n, line) in lines.iter().enumerate() {
        let low = line.to_lowercase();
        if !["opening", "closing", "forward", "b/f", "c/f"]
            .iter()
            .any(|w| low.contains(w))
        {
            continue;
        }
        let words: Vec<&str> = low.split_whitespace().collect();
        let bare = |w: &str| {
            w.trim_matches([':', '|', ',', '-', '(', ')', '.'])
                .to_string()
        };
        // (label, the value beside it)
        let mut seen: Vec<(Label, Option<String>)> = vec![];
        let mut other_words = false;
        let mut i = 0;
        while i < words.len() {
            let label = LABELS.iter().find(|(l, _)| {
                l.len() <= words.len() - i && l.iter().zip(&words[i..]).all(|(a, b)| *a == bare(b))
            });
            if let Some((l, kind)) = label {
                seen.push((*kind, None));
                i += l.len();
                continue;
            }
            let w = words[i];
            i += 1;
            if is_filler(w) {
                continue;
            }
            // Beside the label: with its decimals, or a whole number that directly follows it and ends the line.
            let after_label = i >= 2 && !seen.is_empty();
            let value = number(w).filter(|(_, cents)| *cents || (after_label && i == words.len()));
            match (value, seen.last_mut()) {
                (Some((v, _)), Some((_, slot @ None))) => {
                    let dr = words.get(i).is_some_and(|w| *w == "dr") && !v.starts_with('-');
                    *slot = Some(if dr { format!("-{v}") } else { v });
                }
                _ => other_words = true,
            }
        }
        if seen.iter().all(|(_, v)| v.is_none()) {
            // Nothing beside them: a heading, with the values in the lines below in the same order.
            let below = lines.get(n + 1).and_then(|l| only_numbers(l));
            let Some(values) = below else { continue };
            let ends_in = |k: usize| seen.get(k).map(|s| s.0);
            if values.len() == seen.len() {
                for (s, v) in seen.iter_mut().zip(values) {
                    s.1 = Some(v);
                }
            } else if other_words
                && values.len() >= 2
                && ends_in(0) == Some(Label::Opening)
                && ends_in(seen.len() - 1) == Some(Label::Closing)
            {
                // Headings we don't know in between: the outer two are still the first and last value.
                let k = seen.len() - 1;
                seen[0].1 = values.first().cloned();
                seen[k].1 = values.last().cloned();
            }
        }
        for (kind, value) in seen {
            match (kind, value) {
                (Label::Opening, Some(v)) if ends.opening.is_none() => ends.opening = Some(v),
                (Label::Closing, Some(v)) => ends.closing = Some(v),
                _ => {}
            }
        }
    }
    ends
}

/// What a credit card bill says about itself. Amounts are in minor units, positive when money is owed.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Bill {
    /// It reads like a card bill at all.
    pub is_bill: bool,
    pub due: Option<i64>,
    /// The day it was made.
    pub on: Option<NaiveDate>,
    /// Every amount printed in it, to check the due with.
    printed: HashSet<i64>,
    /// One whole rupee, dollar or yen in minor units.
    unit: i64,
}

/// An amount printed with its decimals. Rupee signs often come out of a PDF as a stray letter or mark in front.
fn printed(raw: &str, digits: u32) -> Option<i64> {
    let t = raw.trim_matches(['|', ':', '*']);
    let low = t.to_lowercase();
    let credit = low.ends_with("cr") || t.starts_with('-') || t.ends_with('-');
    let t = low.trim_end_matches(['c', 'r', 'd', '-', '.']);
    let from = t.find(|c: char| c.is_ascii_digit())?;
    if t[..from].chars().filter(|c| *c != '.').count() > 3 {
        return None;
    }
    let (v, cents) = number(&t[from..])?;
    if !cents {
        return None;
    }
    let v = crate::imports::parse_amount(&v, ".", digits)?;
    Some(if credit { -v } else { v })
}

/// Amounts printed without a space between them ("1,000.00250.50"), one by one.
fn unglued(word: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut rest = word;
    while let Some(i) = rest.find('.') {
        let b = rest.as_bytes();
        let more = b.len() > i + 3 && b[i + 1..i + 4].iter().all(u8::is_ascii_digit);
        if !more {
            break;
        }
        out.push(&rest[..i + 3]);
        rest = &rest[i + 3..];
    }
    out.push(rest);
    out
}

/// A date such as "13 Dec, 2026" or "13/12/2026" at the start of some words, and how many of them it takes.
fn written_date(words: &[&str]) -> Option<(NaiveDate, usize)> {
    for n in [1, 3] {
        let Some(part) = words.get(..n) else { continue };
        let t = part.join(" ").replace([',', '|'], "");
        for f in [
            "%d/%m/%Y", "%d-%m-%Y", "%d.%m.%Y", "%d-%b-%Y", "%d %b %Y", "%d %B %Y", "%b %d %Y",
            "%B %d %Y",
        ] {
            // A year of two digits would be read as the year 26.
            let long = t.rsplit(['/', '-', '.', ' ']).next().unwrap_or("").len() == 4;
            let (t, f) = if long {
                (t.clone(), f.to_string())
            } else {
                (t.clone(), f.replace("%Y", "%y"))
            };
            if let Ok(d) = NaiveDate::parse_from_str(&t, &f) {
                return Some((d, n));
            }
        }
    }
    None
}

/// Reads the summary of a credit card bill, wherever its text has it.
pub fn bill<'a>(lines: impl Iterator<Item = &'a str>, digits: u32) -> Bill {
    let lines: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
    let mut b = Bill {
        unit: 10i64.pow(digits),
        ..Bill::default()
    };
    let (mut minimum, mut limit) = (false, false);
    let mut period: Option<NaiveDate> = None;
    for (n, line) in lines.iter().enumerate() {
        let low = line.to_lowercase();
        minimum |= ["minimum amount due", "minimum due", "minimum payment due"]
            .iter()
            .any(|w| low.contains(w));
        limit |= low.contains("credit limit");
        let words: Vec<&str> = line.split_whitespace().filter(|w| *w != "|").collect();
        b.printed.extend(
            words
                .iter()
                .flat_map(|w| unglued(w))
                .filter_map(|w| printed(w, digits)),
        );
        let next: Vec<&str> = lines
            .get(n + 1)
            .map(|l| l.split_whitespace().filter(|w| *w != "|").collect())
            .unwrap_or_default();
        let plain: Vec<String> = words
            .iter()
            .map(|w| {
                w.to_lowercase()
                    .trim_matches(|c: char| !c.is_alphanumeric())
                    .to_string()
            })
            .collect();
        let after = |label: &[&str]| {
            plain
                .windows(label.len())
                .position(|w| w.iter().zip(label).all(|(a, b)| a == b))
                .map(|i| (i, i + label.len()))
        };
        if b.due.is_none() {
            let label = [
                &["total", "amount", "due"][..],
                &["total", "payment", "due"],
                &["total", "amount", "payable"],
                &["total", "dues"],
                &["total", "due"],
            ]
            .iter()
            .find_map(|l| after(l));
            if let Some((start, end)) = label {
                let mut rest = words[end..]
                    .iter()
                    .filter(|w| !is_filler(&w.to_lowercase()));
                b.due = match rest.next() {
                    Some(w) => printed(w, digits).map(|v| {
                        let credit = rest.next().is_some_and(|w| w.eq_ignore_ascii_case("cr"));
                        if credit {
                            -v.abs()
                        } else {
                            v
                        }
                    }),
                    // Under the label: alone, or the last of a row of figures that ends with it.
                    None => {
                        let values: Option<Vec<i64>> = next
                            .iter()
                            .filter(|w| !is_filler(&w.to_lowercase()))
                            .map(|w| printed(w, digits))
                            .collect();
                        values.and_then(|v| {
                            if start == 0 {
                                v.first().copied()
                            } else {
                                v.last().copied()
                            }
                        })
                    }
                };
            }
        }
        if b.on.is_none() {
            if let Some((_, end)) =
                after(&["statement", "date"]).or_else(|| after(&["bill", "date"]))
            {
                let rest: Vec<&str> = words[end..]
                    .iter()
                    .copied()
                    .filter(|w| *w != ":" && *w != "-")
                    .collect();
                b.on = if rest.is_empty() {
                    written_date(&next)
                } else {
                    written_date(&rest)
                }
                .map(|d| d.0);
            }
        }
        // "14 Nov, 2026 - 13 Dec, 2026": a month or so, which ends on the day of the bill.
        if period.is_none() {
            for i in 0..words.len() {
                let Some((from, n)) = written_date(&words[i..]) else {
                    continue;
                };
                let rest = &words[i + n..];
                let skip = usize::from(
                    rest.first()
                        .is_some_and(|w| matches!(*w, "-" | "–" | "to" | "To")),
                );
                if let Some((to, _)) = written_date(&rest[skip.min(rest.len())..]) {
                    if (25..=35).contains(&(to - from).num_days()) {
                        period = Some(to);
                    }
                }
                break;
            }
        }
    }
    b.on = b.on.or(period);
    b.is_bill = minimum && limit;
    b
}

impl Bill {
    /// What was owed when the bill was made, what was owed before it if the bill's own figures bear that out, and the
    /// day. `total` is the sum of its rows (payments positive), `last` the date of the last one.
    pub fn owed(&self, total: i64, last: NaiveDate) -> Option<(i64, Option<i64>, NaiveDate)> {
        let due = self.due.or_else(|| {
            // The label and its figure got apart. The due is the amount that, with the rows, leads back to another
            // printed amount: what was due before. Only if just one does.
            if !self.is_bill || total == 0 {
                return None;
            }
            let mut fits = self
                .printed
                .iter()
                .filter(|d| **d > 0 && self.printed.contains(&(**d + total)));
            fits.next().copied().filter(|_| fits.next().is_none())
        })?;
        // Some banks round the due to a whole rupee, so the figure before it can be off by less than one.
        let rows = due + total;
        let before = if rows == 0 {
            Some(0)
        } else {
            let near = self
                .printed
                .iter()
                .filter(|p| (*p - rows).abs() < self.unit);
            near.min_by_key(|p| (*p - rows).abs()).copied()
        };
        let on = self
            .on
            .filter(|d| *d >= last && (*d - last).num_days() <= 45)
            .unwrap_or(last);
        Some((due, before, on))
    }
}

/// What importing a card bill means for what the card owes.
#[derive(Serialize, Debug, PartialEq)]
pub struct BillCheck {
    pub due_minor: i64,
    pub on: NaiveDate,
    /// The rows read lead from the bill's previous due to this one.
    pub checked: bool,
    /// No later bill is known, so this one settles what is owed.
    pub latest: bool,
    /// What the card would owe that day otherwise: without using this bill, or, when a later one settles it, as things
    /// stand after the import.
    pub owed_otherwise_minor: i64,
}

/// The last day on which it is known what an account held, and how much: from its bills, or typed in by hand.
async fn known(conn: &mut PgConnection, account: Uuid) -> AppResult<Option<(NaiveDate, i64)>> {
    Ok(sqlx::query_as(
        "SELECT day, held FROM (
            SELECT statement_on AS day, statement_closing_minor AS held, 0 AS by_hand, committed_at AS at FROM import_batches
            WHERE account_id = $1 AND status = 'committed' AND opening_choice = 'statement'
              AND statement_on IS NOT NULL AND statement_closing_minor IS NOT NULL
            UNION ALL
            SELECT matched_on, matched_minor, 1, NULL FROM accounts WHERE id = $1 AND matched_on IS NOT NULL) k
         ORDER BY day DESC, by_hand DESC, at DESC LIMIT 1",
    )
    .bind(account)
    .fetch_optional(conn)
    .await?)
}

/// The sum of an account's entries up to and including a day.
async fn sum_to(conn: &mut PgConnection, account: Uuid, day: NaiveDate) -> AppResult<i64> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT COALESCE(sum({SIGNED_AMOUNT}), 0)::bigint FROM transactions t
         WHERE t.account_id = $1 AND t.deleted_at IS NULL AND t.occurred_on <= $2"
    ))
    .bind(account)
    .bind(day)
    .fetch_one(conn)
    .await?)
}

/// For a staged card bill whose due could be read.
pub async fn bill_check(conn: &mut PgConnection, batch: Uuid) -> AppResult<Option<BillCheck>> {
    let row: Option<(Uuid, i64, i64, Option<i64>, NaiveDate)> = sqlx::query_as(
        "SELECT a.id, a.opening_balance_minor, b.statement_closing_minor, b.statement_opening_minor, b.statement_on
         FROM import_batches b JOIN accounts a ON a.id = b.account_id
         WHERE b.id = $1 AND b.status = 'staged' AND a.type = 'credit_card'
           AND b.statement_closing_minor IS NOT NULL AND b.statement_on IS NOT NULL",
    )
    .bind(batch)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((account, opening, closing, before, on)) = row else {
        return Ok(None);
    };
    let adding_sql: &str = &format!("SELECT COALESCE(sum(r.amount_minor), 0)::bigint FROM import_rows r WHERE r.batch_id = $1 AND {ROW_ADDS} AND r.occurred_on <= $2");
    let adding = |day: NaiveDate| {
        sqlx::query_scalar::<_, i64>(adding_sql)
            .bind(batch)
            .bind(day)
    };
    let later = known(conn, account).await?.filter(|(day, _)| *day > on);
    let opening = match later {
        None => opening,
        Some((day, held)) => {
            held - sum_to(conn, account, day).await? - adding(day).fetch_one(&mut *conn).await?
        }
    };
    let holds =
        opening + sum_to(conn, account, on).await? + adding(on).fetch_one(&mut *conn).await?;
    Ok(Some(BillCheck {
        due_minor: -closing,
        on,
        checked: before.is_some(),
        latest: later.is_none(),
        owed_otherwise_minor: -holds,
    }))
}

/// Works a card's opening balance out again from its last bill, so that what it owes follows from the bill and not from
/// the order in which things were imported, undone or imported again.
pub async fn settle(conn: &mut PgConnection, account: Uuid) -> AppResult<()> {
    let card: Option<String> =
        sqlx::query_scalar("SELECT type FROM accounts WHERE id = $1 FOR UPDATE")
            .bind(account)
            .fetch_optional(&mut *conn)
            .await?;
    if card.as_deref() != Some("credit_card") {
        return Ok(());
    }
    let Some((day, held)) = known(conn, account).await? else {
        return Ok(());
    };
    let opening = held - sum_to(conn, account, day).await?;
    crate::accounts::check_opening(Some(opening))?;
    sqlx::query("UPDATE accounts SET opening_balance_minor = $2 WHERE id = $1")
        .bind(account)
        .bind(opening)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// After a bill is undone: the last one left settles what is owed, or the opening balance from before the first bill
/// comes back.
pub async fn unsettle(conn: &mut PgConnection, account: Uuid) -> AppResult<()> {
    if known(conn, account).await?.is_some() {
        return settle(conn, account).await;
    }
    sqlx::query(
        "UPDATE accounts a SET opening_balance_minor = b.opening_before_minor
         FROM (SELECT opening_before_minor FROM import_batches
               WHERE account_id = $1 AND statement_on IS NOT NULL AND opening_choice = 'statement' AND opening_before_minor IS NOT NULL
               ORDER BY committed_at LIMIT 1) b
         WHERE a.id = $1",
    )
    .bind(account)
    .execute(conn)
    .await?;
    Ok(())
}

/// From a running balance: (amount, balance after it) for each row, oldest or newest first. None unless every row
/// follows from the one before.
pub fn from_running(rows: &[(i64, i64)]) -> Option<(i64, i64)> {
    let (first, last) = (rows.first()?, rows.last()?);
    if rows.windows(2).all(|w| w[0].1 + w[1].0 == w[1].1) {
        return Some((first.1 - first.0, last.1));
    }
    rows.windows(2)
        .all(|w| w[1].1 + w[0].0 == w[0].1)
        .then_some((last.1 - last.0, first.1))
}

/// What importing a statement means for the account's opening balance.
#[derive(Serialize, Debug, PartialEq)]
pub struct Check {
    /// set: the opening balance follows without a question | ask: two answers are possible |
    /// differs: nothing to change, but the account and the statement disagree at its end |
    /// unclear: the rows read don't add up to the statement's own balances
    pub kind: &'static str,
    /// The first and last dates of the statement.
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// The account's first entry before this import, if it has any.
    pub first_entry_on: Option<NaiveDate>,
    pub opening_now_minor: i64,
    pub statement_opening_minor: Option<i64>,
    pub statement_closing_minor: Option<i64>,
    /// The opening balance that leaves what the account holds today as it is.
    pub keep_opening_minor: i64,
    /// What the account holds after the import with each answer.
    pub balance_with_statement_minor: Option<i64>,
    pub balance_with_keep_minor: i64,
    /// For `differs`: what the account would hold at the end of the statement.
    pub balance_at_end_minor: i64,
    /// How far the account is from the statement's closing balance at its end with each answer. None when they agree
    /// or the closing balance is not known.
    pub off_with_statement_minor: Option<i64>,
    pub off_with_keep_minor: Option<i64>,
    /// False when the rows read don't lead from the statement's opening to its closing balance.
    pub adds_up: bool,
    /// The opening balance was checked against the rows and the closing balance.
    pub checked: bool,
    /// Days between the statement's end and the first entry may be missing.
    pub gap: bool,
}

/// An opening balance is what the account held before its first entry, so a statement only bears on it when it starts
/// no later than that. Works for a batch that is not committed yet; rows marked as skipped are left out.
pub async fn check(conn: &mut PgConnection, batch: Uuid) -> AppResult<Option<Check>> {
    type Row = (
        i64,
        Option<i64>,
        Option<i64>,
        Option<NaiveDate>,
        Option<NaiveDate>,
        i64,
        i64,
    );
    let row: Option<(Uuid, Row)> = sqlx::query_as::<_, (Uuid, i64, Option<i64>, Option<i64>, Option<NaiveDate>, Option<NaiveDate>, i64, i64)>(&format!(
        "SELECT a.id, a.opening_balance_minor, b.statement_opening_minor, b.statement_closing_minor,
                min(r.occurred_on), max(r.occurred_on), COALESCE(sum(r.amount_minor), 0)::bigint,
                COALESCE(sum(r.amount_minor) FILTER (WHERE {ROW_ADDS}), 0)::bigint
         FROM import_batches b JOIN accounts a ON a.id = b.account_id JOIN import_rows r ON r.batch_id = b.id
         WHERE b.id = $1 AND b.status = 'staged' AND a.type NOT IN ('credit_card', 'investment', 'loan')
         GROUP BY a.id, b.id",
    ))
    .bind(batch)
    .fetch_optional(&mut *conn)
    .await?
    .map(|(id, a, b, c, d, e, f, g)| (id, (a, b, c, d, e, f, g)));
    let Some((account, (opening, st_open, st_close, Some(from), Some(to), total, kept))) = row
    else {
        return Ok(None);
    };
    let (first, sum_all, sum_to_end): (Option<NaiveDate>, i64, i64) = sqlx::query_as(&format!(
        "SELECT min(t.occurred_on) FILTER (WHERE t.uncounted IS NOT TRUE), COALESCE(sum({SIGNED_AMOUNT}), 0)::bigint,
                COALESCE(sum({SIGNED_AMOUNT}) FILTER (WHERE t.occurred_on <= $2), 0)::bigint
         FROM transactions t WHERE t.account_id = $1 AND t.deleted_at IS NULL",
    ))
    .bind(account)
    .bind(to)
    .fetch_one(&mut *conn)
    .await?;
    let kept_before: i64 = sqlx::query_scalar(&format!(
        "SELECT COALESCE(sum(r.amount_minor), 0)::bigint FROM import_rows r WHERE r.batch_id = $1 AND {ROW_ADDS} AND r.occurred_on < $2",
    ))
    .bind(batch)
    .bind(first)
    .fetch_one(&mut *conn)
    .await?;
    // The same question about the same statement was answered with "keep", and nothing has changed since.
    let answered: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM import_batches p
            WHERE p.account_id = $1 AND p.id <> $2 AND p.status = 'committed' AND p.opening_choice = 'keep'
              AND p.statement_opening_minor = $3 AND p.opening_after_minor = $4
              AND (SELECT min(r.occurred_on) FROM import_rows r WHERE r.batch_id = p.id) = $5)",
    )
    .bind(account)
    .bind(batch)
    .bind(st_open)
    .bind(opening)
    .bind(from)
    .fetch_one(&mut *conn)
    .await?;
    Ok(decide(&Facts {
        answered,
        opening,
        st_open,
        st_close,
        from,
        to,
        total,
        kept,
        kept_before,
        first,
        sum_all,
        sum_to_end,
    }))
}

/// Another account whose opening balance is touched by transfers in a statement.
#[derive(Serialize, sqlx::FromRow, Debug)]
pub struct Other {
    pub account_id: Uuid,
    pub name: String,
    /// Its first entry before this import. With one, its opening balance moves back past the older transfers and what
    /// it holds stays as it is. Without one, only the user knows whether the balance given includes them.
    pub first_entry_on: Option<NaiveDate>,
    /// How many transfers this is about, and what the account holds without and with them.
    pub transfers: i64,
    pub balance_now_minor: i64,
    pub balance_with_minor: i64,
}

/// The accounts on the other side of a batch's transfers that were given an opening balance, and would get entries
/// from before their first one. Transfers whose other half is already recorded add nothing there.
pub async fn others(conn: &mut PgConnection, batch: Uuid) -> AppResult<Vec<Other>> {
    Ok(sqlx::query_as(&format!(
        "WITH moved AS (
            SELECT r.transfer_account_id AS account_id, r.occurred_on, -r.amount_minor AS delta
            FROM import_rows r JOIN import_batches b ON b.id = r.batch_id
            WHERE b.id = $1 AND b.status = 'staged' AND NOT r.skip AND r.transfer_account_id IS NOT NULL
              AND NOT EXISTS (SELECT 1 FROM transactions t
                WHERE t.account_id = r.transfer_account_id AND t.deleted_at IS NULL AND t.transfer_pair_id IS NULL
                  AND t.kind = CASE WHEN r.amount_minor > 0 THEN 'expense' ELSE 'income' END
                  AND t.amount_minor = abs(r.amount_minor)
                  AND t.occurred_on BETWEEN r.occurred_on - 3 AND r.occurred_on + 3))
         SELECT a.id AS account_id, a.name, h.first_on AS first_entry_on, count(*) AS transfers,
                a.opening_balance_minor + h.total AS balance_now_minor,
                (a.opening_balance_minor + h.total + sum(m.delta))::bigint AS balance_with_minor
         FROM moved m JOIN accounts a ON a.id = m.account_id
         CROSS JOIN LATERAL (
            SELECT min(t.occurred_on) FILTER (WHERE t.uncounted IS NOT TRUE) AS first_on, COALESCE(sum({SIGNED_AMOUNT}), 0)::bigint AS total
            FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL) h
         WHERE a.opening_balance_minor <> 0 AND (h.first_on IS NULL OR m.occurred_on < h.first_on)
         GROUP BY a.id, h.first_on, h.total HAVING sum(m.delta) <> 0
         ORDER BY a.name, a.id"
    ))
    .bind(batch)
    .fetch_all(conn)
    .await?)
}

struct Facts {
    /// The user has already kept their own balance over this statement's.
    answered: bool,
    opening: i64,
    st_open: Option<i64>,
    st_close: Option<i64>,
    from: NaiveDate,
    to: NaiveDate,
    /// Every row of the statement, those being added, and those being added from before the first entry.
    total: i64,
    kept: i64,
    kept_before: i64,
    /// The account's entries: the first date, their sum, and their sum up to the statement's end.
    first: Option<NaiveDate>,
    sum_all: i64,
    sum_to_end: i64,
}

fn decide(f: &Facts) -> Option<Check> {
    // The statement vouches for itself: what it opened with and its rows have to give what it closed with.
    let unclear = matches!((f.st_open, f.st_close), (Some(o), Some(c)) if o + f.total != c);
    let stated = f.st_open.filter(|_| !unclear);
    let keep = f.opening - f.kept_before;
    let after = f.sum_all + f.kept;
    let at_end = f.sum_to_end + f.kept;
    let off = |opening: i64| {
        let close = f.st_close.filter(|_| !unclear)?;
        Some(opening + at_end - close).filter(|d| *d != 0)
    };
    let mut c = Check {
        kind: "set",
        from: f.from,
        to: f.to,
        first_entry_on: f.first,
        opening_now_minor: f.opening,
        statement_opening_minor: stated,
        statement_closing_minor: f.st_close,
        keep_opening_minor: keep,
        balance_with_statement_minor: stated.map(|o| o + after),
        balance_with_keep_minor: keep + after,
        balance_at_end_minor: f.opening + at_end,
        off_with_statement_minor: stated.and_then(off),
        off_with_keep_minor: off(keep),
        adds_up: !unclear,
        checked: stated.is_some() && f.st_close.is_some(),
        gap: f.first.is_some_and(|d| f.to < d),
    };
    let starts_first = f.first.is_none_or(|d| f.from <= d);
    c.kind = match stated {
        _ if unclear && (!starts_first || f.opening == 0 || f.kept_before == 0) => "unclear",
        // The opening balance is from before this statement. Changing it now would unsettle everything in between.
        _ if !starts_first => "differs",
        Some(o) if o == keep => {
            if o == f.opening {
                "differs"
            } else {
                "set"
            }
        }
        // Nothing recorded and no balance given yet: the statement's is simply the answer, if it proves itself.
        Some(_) if f.first.is_none() && f.opening == 0 && c.checked => "set",
        Some(_) if f.answered && keep == f.opening => "differs",
        Some(_) => "ask",
        // No usable figure. A balance the user gave was for the first entry, so it moves back past the older rows.
        None if f.opening != 0 && f.kept_before != 0 => "set",
        None => "differs",
    };
    // The opening balance stays: worth a word only if the account and the statement disagree at its end.
    (c.kind != "differs" || off(f.opening).is_some()).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends(text: &str) -> (Option<String>, Option<String>) {
        let e = find(text.lines());
        (e.opening, e.closing)
    }

    #[test]
    fn summaries_in_the_shapes_banks_print_them() {
        let want = (Some("231552.78".into()), Some("248841.64".into()));
        for t in [
            "STATEMENT SUMMARY :-\nOpening Balance Dr Count Cr Count Debits Credits Closing Bal\n231,552.78 155 26 1,579,523.79 1,596,812.65 248,841.64",
            "Opening Balance   Money Out   Money In   Closing Balance\n\n2,31,552.78  15,79,523.79  15,96,812.65  2,48,841.64",
            "Opening Balance : ₹ 2,31,552.78\nsome text\nClosing Balance : ₹ 2,48,841.64",
            "Opening Balance as on 01 Apr 2026 INR 231,552.78 Cr\nClosing Balance as on 31/03/2027 248,841.64 Cr",
            "Opening Balance\n231,552.78\nTotal Debits\n1.00\nClosing Balance\n248,841.64",
            "Opening Balance: 231.552,78 Closing Balance: 248.841,64",
            "B/F 231,552.78\nPage 1 C/F 9.00\nB/F 9.00\nC/F 248,841.64",
            "Balance Brought Forward 231552.78\nBalance Carried Forward 248841.64",
        ] {
            assert_eq!(ends(t), want, "{t}");
        }
        assert_eq!(ends("Opening Balance 40.00 Dr").0.unwrap(), "-40.00");
        assert_eq!(ends("Opening Balance 40.00Dr").0.unwrap(), "-40.00");
        assert_eq!(ends("Opening Balance 500").0.unwrap(), "500");
    }

    #[test]
    fn table_headings_and_ordinary_text_are_not_balances() {
        for t in [
            "Date Narration Withdrawal Deposit Closing Balance\n01/04/2026 SHOP 500.00 0.00 231,052.78",
            "Date Narration Closing Balance\nPage 2 of 9",
            "The closing balance is subject to clearing of cheques within 3 days",
            "Opening Balance as on 01/04/2026",
        ] {
            assert_eq!(ends(t), (None, None), "{t}");
        }
    }

    #[test]
    fn running_balances_in_either_order() {
        let up = [(-100, 900), (50, 950), (-950, 0)];
        assert_eq!(from_running(&up), Some((1000, 0)));
        let down: Vec<_> = up.iter().rev().copied().collect();
        assert_eq!(from_running(&down), Some((1000, 0)));
        assert_eq!(from_running(&[(-100, 900), (50, 999)]), None);
        assert_eq!(from_running(&[]), None);
    }

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    /// A year's statement: opened with 5,000, +3,000 before June and +1,000 after, closed with 9,000.
    fn year() -> Facts {
        Facts {
            answered: false,
            opening: 0,
            st_open: Some(5_000),
            st_close: Some(9_000),
            from: day("2026-01-01"),
            to: day("2026-12-31"),
            total: 4_000,
            kept: 4_000,
            kept_before: 0,
            first: None,
            sum_all: 0,
            sum_to_end: 0,
        }
    }

    /// The same, into an account that already has June onwards.
    fn since_june(opening: i64) -> Facts {
        Facts {
            opening,
            kept: 3_000,
            kept_before: 3_000,
            first: Some(day("2026-06-01")),
            sum_all: 1_000,
            sum_to_end: 1_000,
            ..year()
        }
    }

    #[test]
    fn a_new_account_takes_the_statements_opening_balance() {
        let c = decide(&year()).unwrap();
        assert_eq!(
            (c.kind, c.balance_with_statement_minor),
            ("set", Some(9_000))
        );
        // Already the same: nothing to say. Something else typed in by hand: ask.
        let same = Facts {
            opening: 5_000,
            ..year()
        };
        assert_eq!(decide(&same), None);
        let typed = Facts {
            opening: 700,
            ..year()
        };
        assert_eq!(decide(&typed).unwrap().kind, "ask");
    }

    #[test]
    fn earlier_rows_ask_only_when_the_two_answers_differ() {
        // 10,000 on 1 June, but the statement makes it 8,000.
        let c = decide(&since_june(10_000)).unwrap();
        assert_eq!((c.kind, c.gap), ("ask", false));
        assert_eq!(c.balance_with_statement_minor, Some(9_000));
        assert_eq!(
            (c.keep_opening_minor, c.balance_with_keep_minor),
            (7_000, 11_000)
        );
        // It really was 8,000: the opening balance moves back and today's stays, so there is nothing to ask.
        let c = decide(&since_june(8_000)).unwrap();
        assert_eq!(
            (c.kind, c.keep_opening_minor, c.balance_with_keep_minor),
            ("set", 5_000, 9_000)
        );
        // Without a figure in the statement, what the user gave still belongs to 1 June.
        let none = Facts {
            st_open: None,
            st_close: None,
            ..since_june(8_000)
        };
        assert_eq!(decide(&none).unwrap().kind, "set");
        let nothing = Facts { opening: 0, ..none };
        assert_eq!(decide(&nothing), None);
    }

    #[test]
    fn a_later_statement_never_asks() {
        let later = |opening| Facts {
            opening,
            first: Some(day("2025-06-01")),
            sum_all: 1_000,
            sum_to_end: 1_000,
            ..year()
        };
        assert_eq!(decide(&later(4_000)), None);
        let c = decide(&later(4_500)).unwrap();
        assert_eq!((c.kind, c.balance_at_end_minor), ("differs", 9_500));
    }

    #[test]
    fn figures_that_dont_add_up_are_not_used() {
        let bad = Facts {
            st_close: Some(9_001),
            ..year()
        };
        let c = decide(&bad).unwrap();
        assert_eq!((c.kind, c.statement_opening_minor), ("unclear", None));
        // The user's own balance still moves back past the older rows, and the warning stays.
        let own = Facts {
            st_close: Some(9_001),
            ..since_june(8_000)
        };
        let c = decide(&own).unwrap();
        assert_eq!((c.kind, c.adds_up), ("set", false));
    }

    #[test]
    fn a_gap_before_the_first_entry_is_pointed_out() {
        let gap = Facts {
            to: day("2026-03-31"),
            st_close: Some(8_000),
            total: 3_000,
            ..since_june(10_000)
        };
        let c = decide(&gap).unwrap();
        assert_eq!((c.kind, c.gap), ("ask", true));
    }

    #[test]
    fn entries_that_disagree_with_the_statement_are_pointed_out() {
        // 200 more was spent since June than the statement knows of: neither answer hides it.
        let extra = |opening| Facts {
            sum_all: 800,
            sum_to_end: 800,
            ..since_june(opening)
        };
        let c = decide(&extra(10_000)).unwrap();
        assert_eq!(
            (c.kind, c.off_with_statement_minor, c.off_with_keep_minor),
            ("ask", Some(-200), Some(1_800))
        );
        let c = decide(&extra(8_000)).unwrap();
        assert_eq!((c.kind, c.off_with_keep_minor), ("set", Some(-200)));
        // Also when the opening balance itself is already right.
        let same = Facts {
            opening: 5_000,
            kept: 0,
            kept_before: 0,
            first: Some(day("2026-01-01")),
            sum_all: 3_800,
            sum_to_end: 3_800,
            ..year()
        };
        let c = decide(&same).unwrap();
        assert_eq!((c.kind, c.balance_at_end_minor), ("differs", 8_800));
        // Entries after the statement's end are none of its business.
        let after = Facts {
            sum_all: 1_300,
            ..since_june(10_000)
        };
        assert_eq!(decide(&after).unwrap().off_with_statement_minor, None);
    }

    #[test]
    fn an_opening_balance_nothing_vouches_for_is_confirmed_first() {
        let alone = Facts {
            st_close: None,
            ..year()
        };
        let c = decide(&alone).unwrap();
        assert_eq!((c.kind, c.checked), ("ask", false));
    }

    #[test]
    fn an_answer_is_remembered_until_the_balance_changes() {
        let again = |answered, kept_before| Facts {
            answered,
            opening: 7_000,
            kept: kept_before,
            kept_before,
            first: Some(day("2026-01-01")),
            sum_all: 4_000,
            sum_to_end: 4_000,
            ..year()
        };
        // Still said that the two disagree, but no longer asked.
        assert_eq!(decide(&again(true, 0)).unwrap().kind, "differs");
        assert_eq!(decide(&again(false, 0)).unwrap().kind, "ask");
    }

    #[test]
    fn card_bills_say_what_is_due_and_when() {
        let rest = "Minimum Amount Due 100.00\nCredit Limit 50,000";
        // (text, sum of its rows): owed 1,000.00 before, paid it, spent 250.50.
        let total = 100_000 - 25_050;
        for t in [
            "Statement Date |  | 13 Dec, 2026 | \nTotal Amount Due |  | 250.50 |  | Past Dues (If any)\nOpening Bal | - | Payment / Credit | + | Purchases / Debits | = | Total Dues\n1,000.00 | | 1,000.00 | | 250.50 | | 250.50",
            "TOTAL AMOUNT DUE\nC250.50\nPREVIOUS STATEMENT DUES PAYMENTS\nC1,000.00 C1,000.00\nStatement Date\n13 Dec, 2026",
            "Total Dues: Rs. 250.50 Prev 1,000.00\nBill Date: 13/12/2026",
            "Previous Due - Payments + Purchases = Total Amount Due\n1,000.00 1,000.00 250.50 250.50\n14 Nov 2026 - 13 Dec 2026",
            // The figures ended up away from their labels.
            "*Total Amount Due\nPrevious Balance\nfor Statement Period: 14 Nov 26 to 13 Dec 26\n77.00 1,000.00250.50",
        ] {
            let b = bill(format!("{t}\n{rest}").lines(), 2);
            assert!(b.is_bill);
            assert_eq!(
                b.owed(total, day("2026-12-10")),
                Some((25_050, Some(100_000), day("2026-12-13"))),
                "{t}"
            );
        }
        // Rounded to a whole rupee.
        let b = bill("Total Amount Due 251.00\nPrevious 1,000.00".lines(), 2);
        let at = day("2026-12-10");
        assert_eq!(b.owed(total, at), Some((25_100, Some(100_000), at)));
        // Overpaid, and rows that don't lead to the due.
        let b = bill("Total Amount Due 40.00 Cr".lines(), 2);
        assert_eq!(
            b.owed(5, day("2026-12-10")),
            Some((-4_000, None, day("2026-12-10")))
        );
        let words = "The Total Amount Due on the statement dated 2 May is Rs 9,999.00";
        assert_eq!(bill(words.lines(), 2).due, None);
        assert!(!bill("Opening Balance 5.00\nClosing Balance 9.00".lines(), 2).is_bill);
    }
}
