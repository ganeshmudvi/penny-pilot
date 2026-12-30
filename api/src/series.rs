//! Payments that belong together: the same amount on the same account, on a steady rhythm. This finds them, shows what
//! they could be (a subscription, a bill, an investment), and makes them the history of the item created from them.
//!
//! An item made this way starts from what really happened. Nothing is invented for a month nobody paid.

use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Json, Router,
};
use chrono::{Datelike, Duration, Months, NaiveDate};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    recurring::{next_date, Rule, RULE_SELECT},
    AppState,
};

/// "Everything", when the user asks for a full search.
const ALL_DAYS: i32 = 36_600;

#[derive(Serialize)]
pub(crate) struct Suggestion {
    key: String,
    /// The latest of its payments, which stands for all of them when it is added.
    transaction_id: Uuid,
    kind: String,
    payee: String,
    frequency: String,
    interval_n: i32,
    amount_minor: i64,
    currency: String,
    account_id: Uuid,
    account_name: String,
    category_id: Option<Uuid>,
    category_name: Option<String>,
    occurrences: usize,
    /// The day of each payment, oldest first.
    dates: Vec<NaiveDate>,
    first_on: NaiveDate,
    last_on: NaiveDate,
    next_on: NaiveDate,
    /// A charge was due and never came, so this one may have ended. `next_on` is then only a possible restart date.
    pub(crate) lapsed: bool,
    /// sip | rd, when the bank's text says so. It only picks the first choice on the form; the user decides.
    investment: Option<&'static str>,
    /// It is to a service people only pay for by subscription, or the user filed it as one.
    service: bool,
    /// The user ignored it before. Only listed when asked for.
    dismissed: bool,
    yearly_cost_minor: i64,
}

impl Suggestion {
    pub(crate) fn payee(&self) -> &str {
        &self.payee
    }

    pub(crate) fn is_income(&self) -> bool {
        self.kind == "income"
    }

    pub(crate) fn occurrences(&self) -> usize {
        self.occurrences
    }

    /// How often it is paid, in words.
    pub(crate) fn how_often(&self) -> String {
        let unit = match self.frequency.as_str() {
            "daily" => "day",
            "weekly" => "week",
            "monthly" => "month",
            _ => "year",
        };
        match self.interval_n {
            1 => format!("every {unit}"),
            n => format!("every {n} {unit}s"),
        }
    }
}

/// How far back repeating payments are looked for.
pub(crate) const LOOK_BACK_DAYS: i32 = 420;

/// How many days late a charge can be before it counts as missed: weekends, holidays and slow card postings.
const LATE_DAYS: i64 = 7;

/// (frequency, interval, typical days) for a median gap in days, if it looks like a billing rhythm.
fn rhythm(median_days: i64) -> Option<(&'static str, i32, i64)> {
    match median_days {
        6..=8 => Some(("weekly", 1, 7)),
        13..=15 => Some(("weekly", 2, 14)),
        27..=34 => Some(("monthly", 1, 30)),
        85..=95 => Some(("monthly", 3, 91)),
        355..=375 => Some(("yearly", 1, 365)),
        _ => None,
    }
}

fn median(v: &mut [i64]) -> i64 {
    v.sort_unstable();
    v[v.len() / 2]
}

#[derive(FromRow, Clone)]
struct Hist {
    id: Uuid,
    kind: String,
    payee: String,
    occurred_on: NaiveDate,
    amount_minor: i64,
    currency: String,
    account_id: Uuid,
    account_name: String,
    category_id: Option<Uuid>,
    category_name: Option<String>,
}

/// Words that appear in many bank descriptions and say nothing about who was paid.
const NOISE: &[&str] = &[
    "upi", "neft", "imps", "rtgs", "pos", "ach", "ecs", "nach", "debit", "credit", "payment",
    "bbps", "txn", "transfer", "via", "for", "the", "ref", "card", "online", "bank", "pvt", "ltd",
    "limited", "india",
];

/// A payee reduced to its first meaningful word, so "UPI-NETFLIX-402938@okaxis" and "NETFLIX.COM 77123" group together.
fn payee_key(p: &str) -> String {
    let lower = p.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| w.chars().count() >= 3 && !NOISE.contains(w))
        .take(1)
        .collect();
    if words.is_empty() {
        lower.trim().to_string()
    } else {
        words.join(" ")
    }
}

/// What the bank's text says about an investment. "RD" alone isn't enough: it is also how "Road" is shortened.
fn investment_hint(payee: &str) -> Option<&'static str> {
    let low = payee.to_lowercase();
    let has = |w: &str| low.split(|c: char| !c.is_alphabetic()).any(|x| x == w);
    if low.contains("recurring deposit")
        || (has("rd")
            && ["installment", "instalment", "inst", "deposit"]
                .iter()
                .any(|w| has(w)))
    {
        Some("rd")
    } else if has("sip") || low.contains("mutual fund") {
        Some("sip")
    } else {
        None
    }
}

fn title_case(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Judges whether charges of one amount on one account look like a subscription: at least two charges, a monthly,
/// quarterly or yearly gap between them, and the same day of the month each time. Only amount and date count;
/// payee text is never used, because banks write it differently every time.
fn judge(g: &[Hist], key: String, label: String, today: NaiveDate) -> Option<Suggestion> {
    // One charge per day is enough to judge a rhythm.
    let mut days: Vec<NaiveDate> = g.iter().map(|h| h.occurred_on).collect();
    days.sort_unstable();
    days.dedup();
    if days.len() < 2 {
        return None;
    }
    let gaps: Vec<i64> = days.windows(2).map(|w| (w[1] - w[0]).num_days()).collect();
    let mid = median(&mut gaps.clone());
    let (freq, interval, typical) = rhythm(mid)?;
    // Two payments three months apart are too often a coincidence.
    if interval == 3 && days.len() < 3 && !g.iter().any(is_service) {
        return None;
    }
    // Weekly and fortnightly repeats of one amount are habits (a daily coffee, a weekly shop), not subscriptions.
    if freq == "weekly" {
        return None;
    }
    let tol = (typical as f64 * 0.15).ceil() as i64;
    let steady = gaps
        .iter()
        .filter(|x| (**x - mid).abs() <= tol.max(3))
        .count();
    if steady * 4 < gaps.len() * 3 {
        return None;
    }
    // The same date each time. Month ends wrap (the 30th, then the 1st).
    let ds: Vec<i64> = days.iter().map(|d| d.day() as i64).collect();
    let (lo, hi) = (ds.iter().min()?, ds.iter().max()?);
    if hi - lo > 3 && !(*lo <= 3 && *hi >= 28) {
        return None;
    }
    Some(describe(g, key, label, today, freq, interval))
}

/// What the form needs to know about payments that belong together, from the oldest to the latest.
fn describe(
    g: &[Hist],
    key: String,
    label: String,
    today: NaiveDate,
    freq: &str,
    interval: i32,
) -> Suggestion {
    let mut days: Vec<NaiveDate> = g.iter().map(|h| h.occurred_on).collect();
    days.sort_unstable();
    days.dedup();
    let typical = match freq {
        "daily" => 1,
        "weekly" => 7,
        "monthly" => 30,
        _ => 365,
    } as f64
        * interval as f64;
    let last = g.iter().max_by_key(|h| h.occurred_on).unwrap_or(&g[0]);
    let anchor = last.occurred_on.day();
    let mut next_on = next_date(freq, interval, anchor, false, last.occurred_on);
    let lapsed = (today - next_on).num_days() > LATE_DAYS;
    // The next date still to come.
    let mut guard = 0;
    while next_on <= today && guard < 500 {
        next_on = next_date(freq, interval, anchor, false, next_on);
        guard += 1;
    }
    Suggestion {
        key,
        transaction_id: last.id,
        kind: last.kind.clone(),
        payee: label,
        frequency: freq.to_string(),
        interval_n: interval,
        amount_minor: last.amount_minor,
        currency: last.currency.clone(),
        account_id: last.account_id,
        account_name: last.account_name.clone(),
        category_id: last.category_id,
        category_name: last.category_name.clone(),
        occurrences: days.len(),
        first_on: days[0],
        dates: days,
        last_on: last.occurred_on,
        next_on,
        lapsed,
        investment: g.iter().find_map(|h| investment_hint(&h.payee)),
        service: g.iter().any(is_service),
        dismissed: false,
        yearly_cost_minor: (last.amount_minor as f64 * (365.0 / typical)).round() as i64,
    }
}

/// Charges still running come first, the costliest at the top; then the ones that may have ended, latest first.
fn in_order(all: &mut [Suggestion]) {
    use std::cmp::Reverse;
    all.sort_by_key(|s| {
        let ended = s.lapsed.then_some(Reverse(s.last_on));
        (s.lapsed, ended, Reverse(s.yearly_cost_minor))
    });
}

#[derive(Deserialize)]
struct SuggestQuery {
    /// Look at everything again, including what was ignored before.
    #[serde(default)]
    all: bool,
}

async fn list_suggestions(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<SuggestQuery>,
) -> AppResult<Json<Vec<Suggestion>>> {
    Ok(Json(suggestions(&state, user.id, q.all).await?))
}

pub(crate) async fn suggestions(
    state: &AppState,
    user_id: Uuid,
    all: bool,
) -> AppResult<Vec<Suggestion>> {
    let rows: Vec<Hist> = sqlx::query_as(&format!(
        "{UNUSED} AND NOT a.archived AND (t.kind = 'expense' OR (a.type <> 'credit_card' AND COALESCE(c.kind, 'income') = 'income'))
           AND t.occurred_on >= CURRENT_DATE - $2::int
         ORDER BY t.occurred_on, t.created_at"
    ))
    .bind(user_id)
    .bind(if all { ALL_DAYS } else { LOOK_BACK_DAYS })
    .fetch_all(&state.db)
    .await?;
    let dismissed: std::collections::HashSet<String> =
        sqlx::query_scalar("SELECT payee_key FROM dismissed_suggestions WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(&state.db)
            .await?
            .into_iter()
            .collect();
    // What is already looked after: an item for the same amount on the same account, around the same day. Investments
    // count even after they end, since their payments are no subscription either way.
    let tracked: Vec<(Uuid, i64, String, NaiveDate, String)> = sqlx::query_as(
        "SELECT r.account_id, r.amount_minor, r.frequency, r.next_run_on, r.kind FROM recurring_rules r
         WHERE r.user_id = $1 AND (r.status <> 'ended' OR EXISTS (SELECT 1 FROM investment_plans p WHERE p.rule_id = r.id))",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await?;
    let is_tracked = |s: &Suggestion| {
        tracked.iter().any(|(acct, amt, freq, next, kind)| {
            (kind == "income") == s.is_income()
                && *acct == s.account_id
                && *amt == s.amount_minor
                && same_day(freq, *next, s.last_on)
        })
    };

    let (today, _) = crate::insights::today_for(state, user_id).await?;
    let mut out: Vec<Suggestion> = vec![];
    // One group per account, direction and exact amount. A subscription on a credit card is found the same way as one on a bank account.
    let mut by_amount: HashMap<(Uuid, i64, bool), Vec<Hist>> = HashMap::new();
    // Cash taken from a machine is often the same amount. It is never a bill.
    for r in rows.into_iter().filter(|h| !is_cash(h)) {
        by_amount
            .entry((r.account_id, r.amount_minor, r.kind == "income"))
            .or_default()
            .push(r);
    }
    for ((acct, amount, income), g) in &by_amount {
        let key = format!("amt:{acct}:{amount}{}", if *income { ":in" } else { "" });
        for mut s in runs(g, &key, today) {
            // A salary, a pension or rent received comes every month. Other income that repeats is too often a coincidence,
            // and a salary that stopped is usually the one before a raise.
            if *income
                && (s.lapsed
                    || s.occurrences < 3
                    || (s.frequency.as_str(), s.interval_n) != ("monthly", 1))
            {
                continue;
            }
            s.dismissed = dismissed.contains(&s.key);
            if !is_tracked(&s) && (all || !s.dismissed) {
                out.push(s);
            }
        }
    }
    in_order(&mut out);
    if all {
        out.sort_by_key(|s| s.dismissed);
    } else {
        out.truncate(20);
    }
    Ok(out)
}

#[derive(Deserialize)]
struct Dismiss {
    key: String,
}

async fn dismiss_suggestion(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Dismiss>,
) -> AppResult<Json<serde_json::Value>> {
    let key = req.key.trim().to_lowercase();
    if key.is_empty() || key.len() > 200 {
        return Err(AppError::BadRequest("that suggestion isn't valid".into()));
    }
    sqlx::query("INSERT INTO dismissed_suggestions (user_id, payee_key) VALUES ($1,$2) ON CONFLICT DO NOTHING")
        .bind(user.id)
        .bind(key)
        .execute(&state.db)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Services that are only ever paid for by subscription, as banks write them.
const SERVICES: &[&str] = &[
    "netflix",
    "spotify",
    "hotstar",
    "prime video",
    "amazon prime",
    "primevideo",
    "sonyliv",
    "sony liv",
    "zee5",
    "youtube",
    "jiocinema",
    "disney",
    "hulu",
    "hbo",
    "paramount",
    "crunchyroll",
    "audible",
    "kindle unlimited",
    "gaana",
    "jiosaavn",
    "wynk",
    "apple.com/bill",
    "apple com bill",
    "itunes",
    "icloud",
    "google one",
    "google storage",
    "dropbox",
    "microsoft 365",
    "office 365",
    "adobe",
    "canva",
    "notion",
    "figma",
    "github",
    "openai",
    "chatgpt",
    "claude",
    "anthropic",
    "midjourney",
    "grammarly",
    "linkedin",
    "nordvpn",
    "expressvpn",
    "xbox",
    "playstation",
    "nintendo",
    "duolingo",
    "headspace",
    "calm",
    "strava",
    "patreon",
    "medium",
    "substack",
    "times prime",
    "cult.fit",
    "cultfit",
];

/// Categories that say the user already sees it as a subscription.
const SERVICE_CATEGORIES: &[&str] = &[
    "subscriptions",
    "streaming",
    "software & apps",
    "cloud storage",
    "memberships",
    "news & magazines",
];

fn is_known_service(h: &Hist) -> bool {
    let low = h.payee.to_lowercase();
    SERVICES.iter().any(|s| low.contains(s))
}

fn is_service(h: &Hist) -> bool {
    is_known_service(h)
        || h.category_name
            .as_deref()
            .is_some_and(|c| SERVICE_CATEGORIES.contains(&c.to_lowercase().as_str()))
}

fn is_cash(h: &Hist) -> bool {
    let low = h.payee.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphabetic()).collect();
    words
        .iter()
        .any(|w| ["atm", "nwd", "eaw", "wdl"].contains(w))
        || (words.contains(&"cash")
            && words
                .iter()
                .any(|w| w.starts_with("wdl") || w.starts_with("withdr")))
        || h.category_name
            .as_deref()
            .is_some_and(|c| c.to_lowercase().contains("cash withdrawal"))
}

/// Short forms that stay in capitals in a name.
const CAPITALS: &[&str] = &[
    "sip", "rd", "fd", "emi", "lic", "hdfc", "icici", "sbi", "ppf", "nps",
];

/// The words of a bank's text that can name who was paid.
fn name_words(p: &str) -> Vec<String> {
    const CODES: &[&str] = &[
        "upi", "neft", "imps", "rtgs", "pos", "ach", "ecs", "nach", "bbps", "txn", "ref",
    ];
    let mut out: Vec<String> = vec![];
    for w in p
        .split_whitespace()
        .filter(|w| !w.contains('@'))
        .flat_map(|w| w.split(|c: char| !c.is_alphabetic()))
    {
        let w = w.to_lowercase();
        if w.chars().count() >= 2 && !CODES.contains(&w.as_str()) && !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

/// A first name for the user to change: the bank's own words when they are always the same, otherwise a plain one.
fn label(g: &[Hist]) -> String {
    let Some(key) = one_payee(g).filter(|k| !k.is_empty()) else {
        return "Repeated charge".to_string();
    };
    if g.iter().any(is_known_service) {
        return title_case(&key);
    }
    // What every payment has in common, from the start.
    let mut common = name_words(&g[0].payee);
    for h in &g[1..] {
        let same = common
            .iter()
            .zip(name_words(&h.payee))
            .take_while(|(a, b)| *a == b)
            .count();
        common.truncate(same);
    }
    common.truncate(4);
    if common.is_empty() {
        return title_case(&key);
    }
    common
        .iter()
        .map(|w| {
            if CAPITALS.contains(&w.as_str()) {
                w.to_uppercase()
            } else {
                title_case(w)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The payee, when it is the same for all.
fn one_payee(g: &[Hist]) -> Option<String> {
    let first = payee_key(&g.first()?.payee);
    g.iter()
        .all(|h| payee_key(&h.payee) == first)
        .then_some(first)
}

/// Income and spending of `$1` that isn't part of a repeating item yet. Add conditions, then the order.
const UNUSED: &str = "SELECT t.id, t.kind, btrim(COALESCE(NULLIF(btrim(t.payee), ''), t.note, '')) AS payee, t.occurred_on, t.amount_minor, t.currency,
        t.account_id, a.name AS account_name, t.category_id, c.name AS category_name
    FROM transactions t JOIN accounts a ON a.id = t.account_id LEFT JOIN categories c ON c.id = t.category_id
    WHERE t.user_id = $1 AND t.kind <> 'transfer' AND t.deleted_at IS NULL AND t.recurring_rule_id IS NULL";

pub(crate) fn step(d: NaiveDate, freq: &str, n: i64) -> Option<NaiveDate> {
    let months = |m: i64| {
        let by = Months::new(m.unsigned_abs() as u32);
        if m < 0 {
            d.checked_sub_months(by)
        } else {
            d.checked_add_months(by)
        }
    };
    match freq {
        "daily" => d.checked_add_signed(Duration::days(n)),
        "weekly" => d.checked_add_signed(Duration::days(7 * n)),
        "monthly" => months(n),
        _ => months(12 * n),
    }
}

/// The payments of `g` (oldest first) that follow the rhythm from `seed` in both directions. One may be missing, such as
/// a month whose statement was never imported. A payment that doesn't fit is some other purchase of the same amount. When
/// two fit, the one to the same payee is taken.
fn chain(g: &[Hist], seed: usize, freq: &str, interval: i32) -> Vec<usize> {
    let off = match freq {
        "daily" => 0,
        "weekly" => 1,
        _ => 3,
    };
    let (who, cash) = (payee_key(&g[seed].payee), is_cash(&g[seed]));
    let beside = |from: usize, way: i64| {
        (1..=2).find_map(|k| {
            let want = step(g[from].occurred_on, freq, way * k * interval as i64)?;
            let days = Duration::days(off);
            let lo = g.partition_point(|h| h.occurred_on < want - days);
            let hi = g.partition_point(|h| h.occurred_on <= want + days);
            (lo..hi)
                .filter(|i| if way > 0 { *i > from } else { *i < from })
                .filter(|i| cash || !is_cash(&g[*i]))
                .min_by_key(|i| {
                    let h = &g[*i];
                    (
                        payee_key(&h.payee) != who,
                        (h.occurred_on - want).num_days().abs(),
                    )
                })
        })
    };
    let mut out = vec![seed];
    let mut at = seed;
    while let Some(i) = beside(at, -1) {
        at = i;
        out.push(i);
    }
    out.reverse();
    at = seed;
    while let Some(i) = beside(at, 1) {
        at = i;
        out.push(i);
    }
    out
}

fn pick(g: &[Hist], at: &[usize]) -> Vec<Hist> {
    at.iter().map(|i| g[*i].clone()).collect()
}

/// The rhythm that explains the most payments around `seed`: every month unless another one does better.
fn best_rhythm(g: &[Hist], seed: usize) -> (&'static str, i32) {
    let mut best = ("monthly", 1);
    let mut most = chain(g, seed, "monthly", 1).len();
    for r in [("yearly", 1), ("monthly", 3)] {
        let n = chain(g, seed, r.0, r.1).len();
        if n > most {
            (best, most) = (r, n);
        }
    }
    best
}

/// Every run of repeating payments in one amount on one account. A service can keep its price and get a new billing day,
/// so there can be more than one.
///
/// Amount and day decide. The payee only settles doubt: two payments to different payees are too few to go by, and one
/// payee paid on a steady rhythm is a run of its own among other payments of the same amount.
fn runs(g: &[Hist], key: &str, today: NaiveDate) -> Vec<Suggestion> {
    let mixed = one_payee(g).is_none();
    if !mixed || g.len() >= 3 {
        if let Some(s) = judge(g, key.to_string(), label(g), today) {
            if !mixed || s.occurrences >= 3 {
                return vec![s];
            }
        }
    }
    let mut out: Vec<Suggestion> = vec![];
    let mut left = g.to_vec();
    let name = |out: &[Suggestion], first: NaiveDate| {
        if out.is_empty() {
            key.to_string()
        } else {
            format!("{key}:{first}")
        }
    };
    if mixed {
        let mut by_payee: HashMap<String, Vec<Hist>> = HashMap::new();
        for h in g {
            by_payee
                .entry(payee_key(&h.payee))
                .or_default()
                .push(h.clone());
        }
        let mut each: Vec<(String, Vec<Hist>)> =
            by_payee.into_iter().filter(|(_, v)| v.len() >= 3).collect();
        each.sort_by_key(|(k, v)| (std::cmp::Reverse(v[v.len() - 1].occurred_on), k.clone()));
        for (who, mine) in each {
            let k = name(&out, mine[0].occurred_on);
            if let Some(s) = judge(&mine, k, label(&mine), today) {
                out.push(s);
                left.retain(|h| payee_key(&h.payee) != who);
            }
        }
    }
    while let Some(last) = left.len().checked_sub(1) {
        let (freq, n) = best_rhythm(&left, last);
        let at = chain(&left, last, freq, n);
        let mine = pick(&left, &at);
        let first = mine[0].occurred_on;
        // Everyday purchases of a round amount line up by chance. In a real run there is little else in between.
        let between = left.iter().filter(|h| h.occurred_on >= first).count() - mine.len();
        let steady = mine.len() >= 3 && between * 4 <= mine.len();
        // One payment is enough when it is to a service people subscribe to, or the user filed it as one.
        if steady || is_service(&mine[mine.len() - 1]) {
            let k = name(&out, first);
            out.push(describe(&mine, k, label(&mine), today, freq, n));
            let mut i = 0;
            left.retain(|_| {
                i += 1;
                !at.contains(&(i - 1))
            });
        } else {
            left.pop();
        }
    }
    out
}

/// Makes `members` the history of `rule`: each becomes a payment of it, on the day it was made.
async fn attach(conn: &mut PgConnection, rule: &Rule, members: &[Hist]) -> AppResult<()> {
    let near = match rule.frequency.as_str() {
        "daily" => 0,
        "weekly" => 3,
        _ => 7,
    };
    for h in members {
        // One it was waiting for is this payment, not one more.
        let waiting: Option<Uuid> = sqlx::query_scalar(
            "UPDATE recurring_occurrences SET status = 'posted', transaction_id = $2 WHERE id = (
                SELECT id FROM recurring_occurrences WHERE rule_id = $1 AND status = 'pending' AND transaction_id IS NULL
                   AND abs(due_on - $3) <= $4 ORDER BY abs(due_on - $3) LIMIT 1) RETURNING id",
        )
        .bind(rule.id)
        .bind(h.id)
        .bind(h.occurred_on)
        .bind(near)
        .fetch_optional(&mut *conn)
        .await?;
        let occ: Option<Uuid> = if waiting.is_some() {
            waiting
        } else {
            sqlx::query_scalar(
            "INSERT INTO recurring_occurrences (rule_id, user_id, due_on, status, transaction_id) VALUES ($1,$2,$3,'posted',$4)
             ON CONFLICT (rule_id, due_on) DO UPDATE SET status = 'posted', transaction_id = EXCLUDED.transaction_id
                WHERE recurring_occurrences.transaction_id IS NULL
             RETURNING id",
        )
        .bind(rule.id)
        .bind(rule.user_id)
        .bind(h.occurred_on)
        .bind(h.id)
        .fetch_optional(&mut *conn)
        .await?
        };
        if occ.is_none() {
            continue;
        }
        sqlx::query(
            "UPDATE transactions t SET recurring_rule_id = $2, updated_at = now(),
                category_id = CASE WHEN EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id) THEN category_id
                    ELSE COALESCE(category_id, $3) END
             WHERE id = $1",
        )
        .bind(h.id)
        .bind(rule.id)
        .bind(rule.category_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn unused_like(
    conn: &mut PgConnection,
    rule: &Rule,
    until: NaiveDate,
) -> AppResult<Vec<Hist>> {
    Ok(sqlx::query_as(&format!(
        "{UNUSED} AND t.account_id = $2 AND t.kind = $3 AND t.amount_minor = $4 AND t.occurred_on <= $5
         ORDER BY t.occurred_on, t.created_at FOR UPDATE OF t"
    ))
    .bind(rule.user_id)
    .bind(rule.account_id)
    .bind(&rule.kind)
    .bind(rule.amount_minor)
    .bind(until)
    .fetch_all(&mut *conn)
    .await?)
}

/// Gives a new item the payment it was made from, and the ones that belong with it up to `until`.
pub(crate) async fn link(
    conn: &mut PgConnection,
    rule: &Rule,
    seed: Uuid,
    until: NaiveDate,
) -> AppResult<()> {
    // The one it was made from can be later than the last payment the user chose. It still shows which ones belong.
    let g = unused_like(conn, rule, NaiveDate::MAX).await?;
    let Some(at) = g.iter().position(|h| h.id == seed) else {
        return Err(AppError::BadRequest(
            "That payment can't be used: it was changed, or it already belongs to a repeating item. Close this and open it again.".into(),
        ));
    };
    let mut mine = pick(&g, &chain(&g, at, &rule.frequency, rule.interval_n));
    mine.retain(|h| h.occurred_on <= until);
    if mine.is_empty() {
        return Err(AppError::BadRequest(
            "the last payment can't be before the first one on record".into(),
        ));
    }
    attach(conn, rule, &mine).await
}

/// The payments an item missed out on: made up to `until`, on its rhythm, at a time it has none. An item set up from its
/// next payment on has no history until it is asked when it ended.
pub(crate) async fn gather(
    conn: &mut PgConnection,
    rule: &Rule,
    until: NaiveDate,
) -> AppResult<()> {
    if rule.kind == "transfer" {
        return Ok(());
    }
    let have: Vec<NaiveDate> = sqlx::query_scalar(
        "SELECT t.occurred_on FROM transactions t WHERE t.recurring_rule_id = $1 AND t.deleted_at IS NULL",
    )
    .bind(rule.id)
    .fetch_all(&mut *conn)
    .await?;
    let room = match rule.frequency.as_str() {
        "daily" => 0,
        "weekly" => 3,
        _ => 14,
    };
    let anchor = rule.anchor() as i64;
    let g: Vec<Hist> = unused_like(conn, rule, until)
        .await?
        .into_iter()
        .filter(|h| {
            have.iter()
                .all(|d| (*d - h.occurred_on).num_days().abs() > room)
        })
        .collect();
    let on_day = |h: &Hist| {
        let apart = (h.occurred_on.day() as i64 - anchor).abs();
        matches!(rule.frequency.as_str(), "daily" | "weekly") || apart.min(31 - apart) <= 3
    };
    if let Some(at) = g.iter().rposition(on_day) {
        let mine = pick(&g, &chain(&g, at, &rule.frequency, rule.interval_n));
        attach(conn, rule, &mine).await?;
    }
    Ok(())
}

/// The ids of the payments that belong with `seed`, for an investment made from it.
pub(crate) async fn members(
    conn: &mut PgConnection,
    user_id: Uuid,
    seed: Uuid,
    freq: &str,
    interval: i32,
) -> AppResult<Vec<Uuid>> {
    let g = around(conn, user_id, seed).await?;
    let at = g.iter().position(|h| h.id == seed).unwrap_or(0);
    Ok(chain(&g, at, freq, interval)
        .into_iter()
        .map(|i| g[i].id)
        .collect())
}

/// The monthly payments of `amount` from `account` that lead up to `next`, with no month missing, oldest first.
pub(crate) async fn months_before(
    conn: &mut PgConnection,
    (user_id, account): (Uuid, Uuid),
    amount: i64,
    next: NaiveDate,
) -> AppResult<Vec<(Uuid, NaiveDate)>> {
    let g: Vec<Hist> = sqlx::query_as(&format!(
        "{UNUSED} AND t.kind = 'expense' AND t.account_id = $2 AND t.amount_minor = $3 AND t.occurred_on < $4
         ORDER BY t.occurred_on, t.created_at"
    ))
    .bind(user_id)
    .bind(account)
    .bind(amount)
    .bind(next)
    .fetch_all(&mut *conn)
    .await?;
    let month = |a: NaiveDate, b: NaiveDate| (20..=45).contains(&(b - a).num_days());
    let Some(last) = g.iter().rposition(|h| month(h.occurred_on, next)) else {
        return Ok(vec![]);
    };
    let mut out: Vec<(Uuid, NaiveDate)> = vec![];
    for i in chain(&g, last, "monthly", 1).into_iter().rev() {
        if i > last {
            continue;
        }
        if out.last().is_some_and(|o| !month(g[i].occurred_on, o.1)) {
            break;
        }
        out.push((g[i].id, g[i].occurred_on));
    }
    out.reverse();
    Ok(out)
}

/// Unused payments of the same kind and amount on the same account as `seed`, which is always one of them.
async fn around(conn: &mut PgConnection, user_id: Uuid, seed: Uuid) -> AppResult<Vec<Hist>> {
    let g: Vec<Hist> = sqlx::query_as(&format!(
        "{UNUSED} AND (t.account_id, t.kind, t.amount_minor) = (SELECT x.account_id, x.kind, x.amount_minor FROM transactions x WHERE x.id = $2 AND x.user_id = $1)
         ORDER BY t.occurred_on, t.created_at"
    ))
    .bind(user_id)
    .bind(seed)
    .fetch_all(&mut *conn)
    .await?;
    if g.iter().all(|h| h.id != seed) {
        return Err(AppError::BadRequest(
            "This can't be made into a repeating item: it is a transfer, or it already belongs to one.".into(),
        ));
    }
    Ok(g)
}

#[derive(Deserialize)]
struct RepeatsQuery {
    frequency: Option<String>,
    interval_n: Option<i32>,
}

#[derive(Serialize)]
struct Repeats {
    /// The payment and the ones that belong with it.
    found: Suggestion,
    /// The same service at another price, right before or right after: what it cost before a change of plan, or since.
    related: Vec<Suggestion>,
    /// Running items these payments already have to do with.
    existing: Vec<Existing>,
}

/// A running item for the same thing, so a second one isn't made next to it.
#[derive(Serialize)]
struct Existing {
    rule_id: Uuid,
    name: String,
    amount_minor: i64,
    currency: String,
    /// It is for this very amount: the payments belong in it. Otherwise it is the price from before, still running.
    same: bool,
    /// The last payment at the price from before.
    close_on: NaiveDate,
}

#[derive(FromRow)]
struct Running {
    id: Uuid,
    name: String,
    account_id: Uuid,
    amount_minor: i64,
    currency: String,
    frequency: String,
    next_run_on: NaiveDate,
    last_paid_on: Option<NaiveDate>,
}

impl Running {
    /// The same amount on the same account, around the same day.
    fn covers(&self, s: &Suggestion) -> bool {
        self.account_id == s.account_id
            && self.amount_minor == s.amount_minor
            && same_day(&self.frequency, self.next_run_on, s.last_on)
    }
}

fn same_day(freq: &str, a: NaiveDate, b: NaiveDate) -> bool {
    let apart = (a.day() as i64 - b.day() as i64).abs();
    matches!(freq, "daily" | "weekly") || apart.min(31 - apart) <= 5
}

/// What a transaction looks like as a repeating item, so it can be made into one from where it is shown.
async fn repeats(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<RepeatsQuery>,
) -> AppResult<Json<Repeats>> {
    let mut conn = state.db.acquire().await?;
    let g = around(&mut conn, user.id, id).await?;
    let at = g.iter().position(|h| h.id == id).unwrap_or(0);
    let (freq, n) = match q.frequency.as_deref() {
        None => {
            let (f, n) = best_rhythm(&g, at);
            (f.to_string(), n)
        }
        Some(f) if ["daily", "weekly", "monthly", "yearly"].contains(&f) => {
            (f.to_string(), q.interval_n.unwrap_or(1).clamp(1, 365))
        }
        Some(_) => return Err(AppError::BadRequest("invalid frequency".into())),
    };
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let mine = pick(&g, &chain(&g, at, &freq, n));
    let found = describe(&mine, String::new(), label(&mine), today, &freq, n);
    let who = payee_key(&g[at].payee);
    let mut related = vec![];
    if g[at].kind == "expense" && !who.is_empty() {
        let mut others: HashMap<(Uuid, i64), Vec<Hist>> = HashMap::new();
        let all: Vec<Hist> = sqlx::query_as(&format!(
            "{UNUSED} AND t.kind = 'expense' AND NOT a.archived ORDER BY t.occurred_on, t.created_at"
        ))
        .bind(user.id)
        .fetch_all(&mut *conn)
        .await?;
        for h in all.into_iter().filter(|h| {
            (h.account_id, h.amount_minor) != (g[at].account_id, g[at].amount_minor)
                && payee_key(&h.payee) == who
        }) {
            others
                .entry((h.account_id, h.amount_minor))
                .or_default()
                .push(h);
        }
        // A new plan starts within about one period of the old one's last payment, or two when a statement is missing.
        let k = if freq == "yearly" { 1 } else { 2 };
        let near = |a: NaiveDate, b: NaiveDate| {
            step(a, &freq, k * n as i64).is_some_and(|d| (a..=d + Duration::days(10)).contains(&b))
        };
        for g in others.values() {
            related.extend(
                runs(g, "", today)
                    .into_iter()
                    .filter(|s| near(s.last_on, found.first_on) || near(found.last_on, s.first_on)),
            );
        }
        related.sort_by_key(|s| s.first_on);
    }
    let running: Vec<Running> = sqlx::query_as(
        "SELECT r.id, COALESCE(s.service_name, r.payee, '') AS name, r.account_id, r.amount_minor, a.currency, r.frequency, r.next_run_on,
                (SELECT MAX(t.occurred_on) FROM transactions t WHERE t.recurring_rule_id = r.id AND t.deleted_at IS NULL) AS last_paid_on
         FROM recurring_rules r JOIN accounts a ON a.id = r.account_id LEFT JOIN subscriptions s ON s.rule_id = r.id
         WHERE r.user_id = $1 AND r.kind = $2 AND r.status <> 'ended' ORDER BY r.created_at",
    )
    .bind(user.id)
    .bind(&found.kind)
    .fetch_all(&mut *conn)
    .await?;
    let mut existing = vec![];
    for r in running {
        let same = r.covers(&found);
        let before = related.iter().position(|s| r.covers(s));
        if !same && before.is_none() && (who.is_empty() || payee_key(&r.name) != who) {
            continue;
        }
        // Its payments go to it when it is ended, so they aren't offered as an item of their own.
        let last = before
            .map(|i| related.remove(i).last_on)
            .max(r.last_paid_on);
        // One paid since is not the price from before.
        if same || last.is_none_or(|l| l < found.last_on) {
            existing.push(Existing {
                rule_id: r.id,
                name: r.name,
                amount_minor: r.amount_minor,
                currency: r.currency,
                same,
                close_on: last.unwrap_or(found.first_on - Duration::days(1)),
            });
        }
    }
    Ok(Json(Repeats {
        found,
        related,
        existing,
    }))
}

#[derive(Deserialize)]
struct AddTo {
    rule_id: Uuid,
}

/// Gives a payment, and the ones that belong with it, to an item that is already there.
async fn add_to(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<AddTo>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let rule = sqlx::query_as::<_, Rule>(&format!(
        "{RULE_SELECT} WHERE r.id = $1 AND r.user_id = $2 FOR UPDATE OF r"
    ))
    .bind(req.rule_id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    link(&mut tx, &rule, id, today).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/recurring/suggestions", get(list_suggestions))
        .route("/recurring/suggestions/dismiss", post(dismiss_suggestion))
        .route("/transactions/{id}/repeats", get(repeats).post(add_to))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payee_key_ignores_bank_decoration() {
        assert_eq!(
            payee_key("UPI-NETFLIX-402938@okaxis"),
            payee_key("NETFLIX.COM 77123")
        );
        assert_eq!(payee_key("Spotify India"), "spotify");
        assert_eq!(payee_key("12345"), "12345");
    }

    fn ds(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn hist(day: &str, amt: i64) -> Hist {
        Hist {
            id: Uuid::nil(),
            kind: "expense".into(),
            payee: "x".into(),
            occurred_on: NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap(),
            amount_minor: amt,
            currency: "INR".into(),
            account_id: Uuid::nil(),
            account_name: "Bank".into(),
            category_id: None,
            category_name: None,
        }
    }

    #[test]
    fn two_months_on_the_same_day_is_enough_but_drift_and_weekly_are_not() {
        let two = [hist("2026-10-05", 64900), hist("2026-11-05", 64900)];
        let sg = judge(&two, "k".into(), "x".into(), ds("2026-11-20")).unwrap();
        assert_eq!(sg.next_on, ds("2026-12-05"));
        // Always ahead of today, even when a month was never imported.
        assert!(
            judge(&two, "k".into(), "x".into(), ds("2027-01-20"))
                .unwrap()
                .next_on
                > ds("2027-01-20")
        );
        let drifting = [
            hist("2026-08-02", 64900),
            hist("2026-09-12", 64900),
            hist("2026-10-20", 64900),
            hist("2026-11-30", 64900),
        ];
        assert!(judge(&drifting, "k".into(), "x".into(), ds("2026-12-01")).is_none());
        let one = [hist("2026-11-05", 64900)];
        assert!(judge(&one, "k".into(), "x".into(), ds("2026-12-01")).is_none());
        let close = [hist("2026-11-05", 64900), hist("2026-11-15", 64900)];
        assert!(judge(&close, "k".into(), "x".into(), ds("2026-12-01")).is_none());
        let weekly = [
            hist("2026-11-02", 5000),
            hist("2026-11-09", 5000),
            hist("2026-11-16", 5000),
        ];
        assert!(judge(&weekly, "k".into(), "x".into(), ds("2026-12-01")).is_none());
        let month_end = [
            hist("2026-09-30", 19900),
            hist("2026-11-01", 19900),
            hist("2026-11-30", 19900),
        ];
        assert!(judge(&month_end, "k".into(), "x".into(), ds("2026-12-01")).is_some());
    }

    #[test]
    fn bank_text_hints_at_an_investment() {
        assert_eq!(investment_hint("ACH-AXIS SIP-9921"), Some("sip"));
        assert_eq!(investment_hint("Hdfc Mutual Fund"), Some("sip"));
        assert_eq!(investment_hint("RD INSTALLMENT 000123"), Some("rd"));
        assert_eq!(investment_hint("MG RD STORES"), None);
        assert_eq!(investment_hint("GOSSIP CAFE"), None);
    }

    #[test]
    fn a_missed_charge_marks_it_as_maybe_ended_and_puts_it_last() {
        let pay = |days: &[&str], amt| days.iter().map(|d| hist(d, amt)).collect::<Vec<_>>();
        let at = |h: &[Hist], today| judge(h, "k".into(), "x".into(), ds(today)).unwrap();
        let cook = pay(&["2026-06-05", "2026-07-05", "2026-08-05"], 900_000);
        // Due on 5 September; a few days late is still fine.
        assert!(!at(&cook, "2026-08-20").lapsed);
        assert!(!at(&cook, "2026-09-12").lapsed);
        assert!(at(&cook, "2026-09-13").lapsed);
        assert_eq!(at(&cook, "2026-12-29").last_on, ds("2026-08-05"));
        // A yearly charge isn't due for a year.
        let yearly = pay(&["2025-03-10", "2026-03-10"], 149_900);
        assert!(!at(&yearly, "2026-12-29").lapsed);
        assert!(at(&yearly, "2027-04-01").lapsed);

        let today = "2026-12-29";
        let older = pay(&["2026-04-02", "2026-05-02"], 5_000_000);
        let small = pay(&["2026-11-20", "2026-12-20"], 19_900);
        let big = pay(&["2026-11-25", "2026-12-25"], 64_900);
        let mut all: Vec<_> = [&older, &cook, &small, &big]
            .map(|h| at(h, today))
            .into_iter()
            .collect();
        in_order(&mut all);
        let amounts: Vec<i64> = all.iter().map(|s| s.amount_minor).collect();
        assert_eq!(amounts, [64_900, 19_900, 900_000, 5_000_000]);
    }

    #[test]
    fn payments_on_the_rhythm_belong_together_and_others_do_not() {
        let days = [
            "2026-01-05",
            "2026-02-05",
            "2026-02-20",
            "2026-03-06",
            "2026-05-05",
            "2026-06-04",
            "2026-11-05",
        ];
        let g: Vec<Hist> = days.iter().map(|d| hist(d, 49_900)).collect();
        // April is missing; the 20th is another purchase; November is too long after.
        assert_eq!(chain(&g, 3, "monthly", 1), [0, 1, 3, 4, 5]);
        assert_eq!(chain(&g, 6, "monthly", 1), [6]);
        let q: Vec<Hist> = ["2026-01-31", "2026-04-30", "2026-07-31"]
            .iter()
            .map(|d| hist(d, 1))
            .collect();
        assert_eq!(best_rhythm(&q, 1), ("monthly", 3));
        assert_eq!(best_rhythm(&q[..1], 0), ("monthly", 1));
    }

    fn paid(payee: &str, day: &str) -> Hist {
        Hist {
            payee: payee.into(),
            ..hist(day, 200_000)
        }
    }

    #[test]
    fn a_steady_payee_is_found_among_others_of_the_same_amount() {
        let mut g = vec![];
        for m in 1..=12 {
            g.push(paid("ACH-AXIS SIP-99", &format!("2026-{m:02}-10")));
        }
        for d in [
            "2026-02-03",
            "2026-03-22",
            "2026-05-09",
            "2026-07-17",
            "2026-09-28",
        ] {
            g.push(paid("Ravi Stores", d));
        }
        g.sort_by_key(|h| h.occurred_on);
        let r = runs(&g, "k", ds("2026-12-29"));
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].payee.as_str(), r[0].occurrences, r[0].lapsed),
            ("Axis SIP", 12, false)
        );
        // The shop's payment on 9 May is a day before the SIP's own, and doesn't take its place.
        let sip = g.iter().rposition(|h| h.payee.contains("SIP")).unwrap();
        let mine = pick(&g, &chain(&g, sip, "monthly", 1));
        assert_eq!(mine.len(), 12);
        assert!(mine.iter().all(|h| h.payee.contains("SIP")));
    }

    #[test]
    fn two_payees_need_more_than_two_payments_and_cash_never_counts() {
        let two = [
            paid("Big Bazaar", "2026-10-05"),
            paid("Croma", "2026-11-05"),
        ];
        assert!(runs(&two, "k", ds("2026-11-20")).is_empty());
        let same = [
            paid("Sharma Properties", "2026-10-05"),
            paid("Sharma Properties", "2026-11-05"),
        ];
        let r = runs(&same, "k", ds("2026-11-20"));
        assert_eq!(
            (r[0].payee.as_str(), r[0].service),
            ("Sharma Properties", false)
        );
        assert!(is_cash(&paid("ATM WDL MG ROAD", "2026-10-05")));
        assert!(is_cash(&paid("Cash Withdrawal", "2026-10-05")));
        // An import can leave only this much of “ATM WDL”.
        assert!(is_cash(&paid("Wdl", "2026-10-05")));
        assert!(!is_cash(&paid("Cashify", "2026-10-05")));
    }

    #[test]
    fn a_new_billing_day_makes_a_second_run_and_small_change_makes_none() {
        let days = [
            "2026-01-05",
            "2026-02-05",
            "2026-03-05",
            "2026-04-05",
            "2026-05-19",
            "2026-06-19",
            "2026-07-19",
        ];
        let g: Vec<Hist> = days.iter().map(|d| hist(d, 49_900)).collect();
        let r = runs(&g, "k", ds("2026-08-01"));
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].first_on, r[0].lapsed), (ds("2026-05-19"), false));
        assert_eq!((r[1].last_on, r[1].lapsed), (ds("2026-04-05"), true));
        let tea: Vec<Hist> = (1..=90)
            .map(|n| {
                let mut h = hist("2026-01-01", 2_000);
                h.occurred_on += Duration::days(n * 2);
                h
            })
            .collect();
        assert!(runs(&tea, "k", ds("2026-08-01")).is_empty());
        // One payment is enough for a known service.
        let mut one = hist("2026-07-19", 64_900);
        one.payee = "NETFLIX.COM MUMBAI".into();
        let r = runs(&[one], "k", ds("2026-08-01"));
        assert_eq!(
            (r.len(), r[0].payee.as_str(), r[0].next_on),
            (1, "Netflix", ds("2026-08-19"))
        );
    }
}
