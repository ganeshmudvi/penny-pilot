//! Cash-flow forecast, safe-to-spend, period comparison and the rule-based insights feed.

use std::collections::HashMap;

use axum::{
    extract::{Query, State},
    routing::{get, post},
    Json, Router,
};
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    accounts::SIGNED_AMOUNT,
    auth::AuthUser,
    error::{AppError, AppResult},
    recurring::project,
    AppState,
};

pub(crate) const SPENDABLE: &str = "('bank','cash','wallet','savings')";

pub(crate) async fn today_for(state: &AppState, uid: Uuid) -> AppResult<(NaiveDate, String)> {
    Ok(sqlx::query_as(
        "SELECT (now() AT TIME ZONE timezone)::date, base_currency FROM users WHERE id = $1",
    )
    .bind(uid)
    .fetch_one(&state.db)
    .await?)
}

/// Multiplier-free conversion: amount in `cur` to base, using the stored rates.
async fn base_factors(
    state: &AppState,
    base: &str,
    currencies: impl Iterator<Item = String>,
) -> AppResult<HashMap<String, Option<i64>>> {
    let codes: Vec<String> = currencies
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    // Value of 10^9 minor units, which keeps four-plus digits of precision after scaling back down.
    let factors = crate::fx::convert_all(
        &state.db,
        base,
        codes.iter().map(|c| (1_000_000_000, c.clone())),
    )
    .await?;
    Ok(codes.into_iter().zip(factors).collect())
}

fn scale(amount: i64, factor: Option<i64>) -> i64 {
    match factor {
        Some(f) => ((amount as i128 * f as i128 + 500_000_000).div_euclid(1_000_000_000)) as i64,
        None => 0,
    }
}

// ---------- Forecast ----------

#[derive(Deserialize)]
struct ForecastQuery {
    days: Option<i64>,
    /// Flag days where the projected balance dips below this (base currency, minor units).
    min_balance_minor: Option<i64>,
}

#[derive(Serialize)]
struct ForecastDay {
    date: NaiveDate,
    /// Balance counting only scheduled items.
    committed_minor: i64,
    /// Balance after also subtracting typical day-to-day spending.
    expected_minor: i64,
}

#[derive(Serialize)]
struct ForecastItem {
    date: NaiveDate,
    label: String,
    kind: String,
    /// Effect on spendable money, base currency (negative = money out).
    delta_minor: i64,
    /// The recurring rule behind this item (none for what-if additions).
    rule_id: Option<Uuid>,
}

#[derive(Serialize)]
struct Breach {
    date: NaiveDate,
    balance_minor: i64,
    /// Scheduled items landing on or just before that day, newest first.
    items: Vec<ForecastItem>,
}

#[derive(Serialize)]
struct Forecast {
    currency: String,
    days: i64,
    start_balance_minor: i64,
    /// Average non-scheduled spending per day over the recent past.
    daily_spend_minor: i64,
    min_balance_minor: i64,
    series: Vec<ForecastDay>,
    items: Vec<ForecastItem>,
    first_breach: Option<Breach>,
    lowest: Option<ForecastDay>,
    safe_to_spend: SafeToSpend,
}

#[derive(Serialize)]
struct SafeToSpend {
    week_minor: i64,
    per_day_minor: i64,
    /// What is held back: scheduled bills this week and each goal's share of the week.
    committed_minor: i64,
    goals_minor: i64,
}

async fn forecast(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<ForecastQuery>,
) -> AppResult<Json<Forecast>> {
    let days = q.days.unwrap_or(30);
    Ok(Json(
        compute(
            &state,
            user.id,
            days,
            q.min_balance_minor.unwrap_or(0),
            &WhatIf::default(),
        )
        .await?,
    ))
}

// ---------- What-if scenarios (FC-3) ----------

#[derive(Deserialize, Default)]
struct WhatIf {
    /// One-off money in (positive) or out (negative), base currency, on a future date.
    #[serde(default)]
    one_offs: Vec<OneOff>,
    /// Leave out a recurring item: every occurrence in the window, or just the one on `date`.
    #[serde(default)]
    skip: Vec<Skip>,
    /// Pretend a recurring item has a different amount (base currency, always positive).
    #[serde(default)]
    change: Vec<Change>,
}

#[derive(Deserialize)]
struct OneOff {
    date: NaiveDate,
    amount_minor: i64,
    label: Option<String>,
}

#[derive(Deserialize)]
struct Skip {
    rule_id: Uuid,
    date: Option<NaiveDate>,
}

#[derive(Deserialize)]
struct Change {
    rule_id: Uuid,
    amount_minor: i64,
}

#[derive(Deserialize)]
struct WhatIfReq {
    days: Option<i64>,
    min_balance_minor: Option<i64>,
    #[serde(flatten)]
    scenario: WhatIf,
}

#[derive(Serialize)]
struct WhatIfResp {
    baseline: Forecast,
    scenario: Forecast,
    /// Scenario minus baseline: balance on the last day, and the lowest point.
    end_diff_minor: i64,
    lowest_diff_minor: i64,
    safe_to_spend_diff_minor: i64,
}

async fn what_if(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<WhatIfReq>,
) -> AppResult<Json<WhatIfResp>> {
    let days = req.days.unwrap_or(30);
    if !(7..=90).contains(&days) {
        return Err(AppError::BadRequest("days must be between 7 and 90".into()));
    }
    let sc = &req.scenario;
    if sc.one_offs.len() + sc.skip.len() + sc.change.len() > 30 {
        return Err(AppError::BadRequest(
            "That's a lot of what-ifs at once. Try up to 30 changes.".into(),
        ));
    }
    let (today, _) = today_for(&state, user.id).await?;
    for o in &sc.one_offs {
        if o.amount_minor == 0 || o.amount_minor.abs() > 100_000_000_000_000 {
            return Err(AppError::BadRequest(
                "A one-off needs a non-zero amount.".into(),
            ));
        }
        let last = today.checked_add_signed(Duration::days(days));
        if o.date <= today || last.is_none_or(|l| o.date > l) {
            return Err(AppError::BadRequest(
                "A one-off has to fall within the forecast window, from tomorrow onwards.".into(),
            ));
        }
    }
    if sc
        .change
        .iter()
        .any(|c| c.amount_minor <= 0 || c.amount_minor > 100_000_000_000_000)
    {
        return Err(AppError::BadRequest(
            "A changed amount must be above zero.".into(),
        ));
    }
    let min = req.min_balance_minor.unwrap_or(0);
    let baseline = compute(&state, user.id, days, min, &WhatIf::default()).await?;
    let scenario = compute(&state, user.id, days, min, sc).await?;
    let end = |f: &Forecast| {
        f.series
            .last()
            .map_or(f.start_balance_minor, |d| d.expected_minor)
    };
    let low = |f: &Forecast| {
        f.lowest
            .as_ref()
            .map_or(f.start_balance_minor, |d| d.expected_minor)
    };
    Ok(Json(WhatIfResp {
        end_diff_minor: end(&scenario) - end(&baseline),
        lowest_diff_minor: low(&scenario) - low(&baseline),
        safe_to_spend_diff_minor: scenario.safe_to_spend.week_minor
            - baseline.safe_to_spend.week_minor,
        baseline,
        scenario,
    }))
}

/// The first day within `days` on which a balance that is above zero now is expected to be below it, with that balance.
pub(crate) async fn runs_out(
    state: &AppState,
    user: Uuid,
    days: i64,
) -> AppResult<Option<(NaiveDate, i64, String)>> {
    let f = compute(state, user, days, 0, &WhatIf::default()).await?;
    let above = f.start_balance_minor >= 0;
    Ok(f.first_breach
        .filter(|_| above)
        .map(|b| (b.date, b.balance_minor, f.currency)))
}

async fn compute(
    state: &AppState,
    uid: Uuid,
    days: i64,
    min_balance: i64,
    wi: &WhatIf,
) -> AppResult<Forecast> {
    if !(7..=90).contains(&days) {
        return Err(AppError::BadRequest("days must be between 7 and 90".into()));
    }
    let (today, base) = today_for(state, uid).await?;

    // Spendable accounts (not credit cards: their cost reaches the bank when the bill is paid).
    let accts = sqlx::query_as::<_, (Uuid, i64, String)>(&format!(
        "SELECT a.id, a.opening_balance_minor + COALESCE(SUM({SIGNED_AMOUNT}), 0)::bigint, a.currency
         FROM accounts a LEFT JOIN transactions t ON t.account_id = a.id AND t.deleted_at IS NULL AND t.occurred_on <= $2
         WHERE a.user_id = $1 AND NOT a.archived AND a.type IN {SPENDABLE} GROUP BY a.id"
    ))
    .bind(uid)
    .bind(today)
    .fetch_all(&state.db)
    .await?;
    let spendable: std::collections::HashSet<Uuid> = accts.iter().map(|a| a.0).collect();

    let items = project(state, uid, days).await?;
    let bills = crate::recurring::card_bills(state, uid, today, days).await?;
    let factors = base_factors(
        state,
        &base,
        accts
            .iter()
            .map(|a| a.2.clone())
            .chain(items.iter().map(|i| i.currency.clone()))
            .chain(bills.iter().map(|b| b.currency.clone())),
    )
    .await?;

    let start: i64 = accts
        .iter()
        .map(|a| scale(a.1, factors.get(&a.2).copied().flatten()))
        .sum();

    // Typical non-scheduled spending per day: last 90 days of one-off expenses on spendable accounts
    // still in use (an account you closed says nothing about what you'll spend next).
    let (spent, first_day): (Option<i64>, Option<NaiveDate>) = sqlx::query_as(&format!(
        "SELECT SUM(convert_minor(t.amount_minor, t.currency, $2))::bigint, MIN(t.occurred_on)
         FROM transactions t JOIN accounts a ON a.id = t.account_id
         WHERE t.user_id = $1 AND t.deleted_at IS NULL AND t.kind = 'expense' AND t.recurring_rule_id IS NULL
           AND NOT a.archived AND a.type IN {SPENDABLE} AND t.occurred_on > $3 - 90 AND t.occurred_on <= $3
           -- A bill that is now a recurring rule is already in the schedule, even where it was entered by hand before.
           AND NOT EXISTS (SELECT 1 FROM recurring_rules r WHERE r.user_id = t.user_id AND r.status = 'active' AND r.kind <> 'income'
                AND r.account_id = t.account_id AND r.amount_minor = t.amount_minor
                AND (r.frequency IN ('daily','weekly') OR LEAST(
                     abs(extract(day FROM t.occurred_on) - extract(day FROM r.next_run_on)),
                     31 - abs(extract(day FROM t.occurred_on) - extract(day FROM r.next_run_on))) <= 3))"
    ))
    .bind(uid)
    .bind(&base)
    .bind(today)
    .fetch_one(&state.db)
    .await?;
    let window = first_day
        .map(|d| ((today - d).num_days() + 1).clamp(14, 90))
        .unwrap_or(90);
    let daily = spent.unwrap_or(0) / window;

    let mut flow: Vec<ForecastItem> = vec![];
    for i in &items {
        let f = factors.get(&i.currency).copied().flatten();
        let amt = scale(i.amount_minor, f);
        let from_s = spendable.contains(&i.account_id);
        let to_s = i.to_account_id.is_some_and(|t| spendable.contains(&t));
        let delta = match i.kind.as_str() {
            "income" if from_s => amt,
            "expense" if from_s => -amt,
            "transfer" => (if to_s { amt } else { 0 }) - (if from_s { amt } else { 0 }),
            _ => 0,
        };
        if delta != 0 {
            flow.push(ForecastItem {
                date: i.date,
                label: i.label.clone(),
                kind: i.kind.clone(),
                delta_minor: delta,
                rule_id: i.rule_id,
            });
        }
    }
    // Spending on a card reaches the bank when its bill is paid.
    for b in bills {
        let amount = scale(b.amount_minor, factors.get(&b.currency).copied().flatten());
        if amount > 0 {
            flow.push(ForecastItem {
                date: b.date,
                label: if b.estimate {
                    format!("{} bill (estimate)", b.name)
                } else {
                    format!("{} bill", b.name)
                },
                kind: "card_bill".into(),
                delta_minor: -amount,
                rule_id: None,
            });
        }
    }
    // Entries already recorded with a later date move the balance on that date, not now. A transfer between two spendable
    // accounts changes nothing overall.
    let dated = sqlx::query_as::<_, (NaiveDate, String, Option<String>, i64)>(&format!(
        "SELECT t.occurred_on, t.kind, t.payee, convert_minor({SIGNED_AMOUNT}, t.currency, $2)
         FROM transactions t JOIN accounts a ON a.id = t.account_id
         WHERE t.user_id = $1 AND t.deleted_at IS NULL AND NOT a.archived AND a.type IN {SPENDABLE}
           AND t.occurred_on > $3 AND t.occurred_on <= $4 AND convert_minor(t.amount_minor, t.currency, $2) IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM transactions o JOIN accounts oa ON oa.id = o.account_id
                WHERE o.transfer_pair_id = t.transfer_pair_id AND o.id <> t.id AND o.deleted_at IS NULL
                  AND NOT oa.archived AND oa.type IN {SPENDABLE})"
    ))
    .bind(uid)
    .bind(&base)
    .bind(today)
    .bind(today + Duration::days(days))
    .fetch_all(&state.db)
    .await?;
    for (date, kind, payee, delta_minor) in dated {
        flow.push(ForecastItem {
            date,
            label: payee.unwrap_or_else(|| "Entry with a later date".into()),
            kind,
            delta_minor,
            rule_id: None,
        });
    }
    for sk in &wi.skip {
        flow.retain(|f| !(f.rule_id == Some(sk.rule_id) && sk.date.is_none_or(|d| d == f.date)));
    }
    for c in &wi.change {
        for f in flow.iter_mut().filter(|f| f.rule_id == Some(c.rule_id)) {
            f.delta_minor = f.delta_minor.signum() * c.amount_minor;
        }
    }
    for o in &wi.one_offs {
        flow.push(ForecastItem {
            date: o.date,
            label: o
                .label
                .clone()
                .filter(|l| !l.trim().is_empty())
                .unwrap_or_else(|| "What-if".into()),
            kind: "what_if".into(),
            delta_minor: o.amount_minor,
            rule_id: None,
        });
    }
    flow.sort_by_key(|f| f.date);

    let mut series = Vec::with_capacity(days as usize);
    let (mut committed, mut expected) = (start, start);
    let mut first_breach: Option<Breach> = None;
    let mut lowest: Option<ForecastDay> = None;
    for n in 1..=days {
        let date = today + Duration::days(n);
        let day_delta: i64 = flow
            .iter()
            .filter(|f| f.date == date || (n == 1 && f.date <= date))
            .map(|f| f.delta_minor)
            .sum();
        committed += day_delta;
        expected += day_delta - daily;
        if first_breach.is_none() && expected < min_balance {
            let mut contributing: Vec<ForecastItem> = flow
                .iter()
                .filter(|f| {
                    f.date <= date && f.date >= date - Duration::days(7) && f.delta_minor < 0
                })
                .map(|f| ForecastItem {
                    date: f.date,
                    label: f.label.clone(),
                    kind: f.kind.clone(),
                    delta_minor: f.delta_minor,
                    rule_id: f.rule_id,
                })
                .collect();
            contributing.sort_by_key(|i| std::cmp::Reverse(i.date));
            first_breach = Some(Breach {
                date,
                balance_minor: expected,
                items: contributing,
            });
        }
        if lowest.as_ref().is_none_or(|l| expected < l.expected_minor) {
            lowest = Some(ForecastDay {
                date,
                committed_minor: committed,
                expected_minor: expected,
            });
        }
        series.push(ForecastDay {
            date,
            committed_minor: committed,
            expected_minor: expected,
        });
    }

    // Safe to spend over the next 7 days: money now, minus bills due, minus each goal's share. Expected
    // income is deliberately not counted; it is only safe once it arrives.
    let horizon = today + Duration::days(7);
    let bills: i64 = flow
        .iter()
        .filter(|f| f.date <= horizon && f.delta_minor < 0)
        .map(|f| -f.delta_minor)
        .sum();
    let goals = goal_set_aside_week(state, uid, &base, today).await?;
    let week = (start - bills - goals).max(0);

    Ok(Forecast {
        currency: base,
        days,
        start_balance_minor: start,
        daily_spend_minor: daily,
        min_balance_minor: min_balance,
        series,
        items: flow,
        first_breach,
        lowest,
        safe_to_spend: SafeToSpend {
            week_minor: week,
            per_day_minor: week / 7,
            committed_minor: bills,
            goals_minor: goals,
        },
    })
}

/// One week's share of what each manual goal with a target date needs per month (base currency).
async fn goal_set_aside_week(
    state: &AppState,
    uid: Uuid,
    base: &str,
    today: NaiveDate,
) -> AppResult<i64> {
    let rows = sqlx::query_as::<_, (i64, String, NaiveDate, i64)>(
        "SELECT g.target_minor, g.currency, g.target_date,
                COALESCE((SELECT SUM(amount_minor) FROM goal_contributions WHERE goal_id = g.id), 0)::bigint
         FROM goals g WHERE g.user_id = $1 AND NOT g.archived AND g.account_id IS NULL
           AND g.target_date IS NOT NULL AND g.target_date > $2",
    )
    .bind(uid)
    .bind(today)
    .fetch_all(&state.db)
    .await?;
    let factors = base_factors(state, base, rows.iter().map(|r| r.1.clone())).await?;
    let mut total = 0i64;
    for (target, cur, date, saved) in rows {
        let remaining = (target - saved).max(0);
        if remaining == 0 {
            continue;
        }
        let months = ((date - today).num_days() as f64 / 30.44).ceil().max(1.0) as i64;
        let monthly = (remaining + months - 1) / months;
        total += scale(monthly, factors.get(&cur).copied().flatten()) * 7 / 30;
    }
    Ok(total)
}

// ---------- Comparison ----------

#[derive(Deserialize)]
struct CompareQuery {
    /// Month to look at, YYYY-MM (defaults to the current one).
    month: Option<String>,
    /// `prev` (the month before) or `year` (the same month last year).
    against: Option<String>,
}

#[derive(Serialize, FromRow)]
struct CompareRow {
    category_id: Option<Uuid>,
    category: String,
    current_minor: i64,
    previous_minor: i64,
}

#[derive(Serialize)]
struct Compare {
    currency: String,
    current: PeriodTotals,
    previous: PeriodTotals,
    categories: Vec<CompareRowOut>,
}

#[derive(Serialize)]
struct PeriodTotals {
    label: String,
    from: NaiveDate,
    to: NaiveDate,
    income_minor: i64,
    expense_minor: i64,
}

#[derive(Serialize)]
struct CompareRowOut {
    #[serde(flatten)]
    row: CompareRow,
    delta_minor: i64,
    /// Percentage change; null when there was nothing to compare with.
    delta_pct: Option<i64>,
}

fn month_range(first: NaiveDate) -> (NaiveDate, NaiveDate) {
    let next = if first.month() == 12 {
        NaiveDate::from_ymd_opt(first.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(first.year(), first.month() + 1, 1)
    }
    .unwrap();
    (first, next.pred_opt().unwrap())
}

fn shift_months(d: NaiveDate, back: u32) -> NaiveDate {
    d.checked_sub_months(chrono::Months::new(back)).unwrap_or(d)
}

async fn totals(
    state: &AppState,
    uid: Uuid,
    base: &str,
    from: NaiveDate,
    to: NaiveDate,
    label: String,
) -> AppResult<PeriodTotals> {
    let (inc, exp): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(convert_minor(amount_minor, currency, $2)) FILTER (WHERE kind='income'),0)::bigint,
                COALESCE(SUM(convert_minor(amount_minor, currency, $2)) FILTER (WHERE kind='expense'),0)::bigint
         FROM txn_flow WHERE user_id = $1 AND deleted_at IS NULL AND occurred_on BETWEEN $3 AND $4",
    )
    .bind(uid)
    .bind(base)
    .bind(from)
    .bind(to)
    .fetch_one(&state.db)
    .await?;
    Ok(PeriodTotals {
        label,
        from,
        to,
        income_minor: inc,
        expense_minor: exp,
    })
}

async fn compare(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<CompareQuery>,
) -> AppResult<Json<Compare>> {
    let (today, base) = today_for(&state, user.id).await?;
    let first = match &q.month {
        Some(m) => NaiveDate::parse_from_str(&format!("{m}-01"), "%Y-%m-%d")
            .ok()
            .filter(|d| (1970..=2100).contains(&d.year()))
            .ok_or_else(|| AppError::BadRequest("month must be YYYY-MM".into()))?,
        None => NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap(),
    };
    let prev_first = match q.against.as_deref().unwrap_or("prev") {
        "prev" => shift_months(first, 1),
        "year" => shift_months(first, 12),
        _ => return Err(AppError::BadRequest("against must be prev or year".into())),
    };
    let (cf, ct) = month_range(first);
    let (pf, pt) = month_range(prev_first);

    let rows = sqlx::query_as::<_, CompareRow>(
        "SELECT COALESCE(p.id, c.id) AS category_id, COALESCE(p.name, c.name, 'Uncategorized') AS category,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)) FILTER (WHERE t.occurred_on BETWEEN $3 AND $4), 0)::bigint AS current_minor,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)) FILTER (WHERE t.occurred_on BETWEEN $5 AND $6), 0)::bigint AS previous_minor
         FROM txn_cat t LEFT JOIN categories c ON c.id = t.category_id LEFT JOIN categories p ON p.id = c.parent_id
         WHERE t.user_id = $1 AND t.deleted_at IS NULL AND t.kind = 'expense'
           AND ((t.occurred_on BETWEEN $3 AND $4) OR (t.occurred_on BETWEEN $5 AND $6))
         GROUP BY 1, 2
         ORDER BY 3 DESC",
    )
    .bind(user.id)
    .bind(&base)
    .bind(cf)
    .bind(ct)
    .bind(pf)
    .bind(pt)
    .fetch_all(&state.db)
    .await?;
    let mut categories: Vec<CompareRowOut> = rows
        .into_iter()
        .map(|r| {
            let delta = r.current_minor - r.previous_minor;
            let pct = (r.previous_minor > 0)
                .then(|| (delta as i128 * 100 / r.previous_minor as i128) as i64);
            CompareRowOut {
                row: r,
                delta_minor: delta,
                delta_pct: pct,
            }
        })
        .collect();
    categories.sort_by_key(|c| std::cmp::Reverse(c.delta_minor.abs()));

    Ok(Json(Compare {
        currency: base.clone(),
        current: totals(
            &state,
            user.id,
            &base,
            cf,
            ct,
            cf.format("%B %Y").to_string(),
        )
        .await?,
        previous: totals(
            &state,
            user.id,
            &base,
            pf,
            pt,
            pf.format("%B %Y").to_string(),
        )
        .await?,
        categories,
    }))
}

// ---------- Insights feed ----------

#[derive(Serialize)]
struct Insight {
    id: String,
    kind: &'static str,
    /// info | good | watch
    tone: &'static str,
    title: String,
    detail: String,
    /// Where to see the transactions behind it (query string for /transactions).
    link: Option<String>,
}

#[derive(Serialize)]
struct InsightsResp {
    currency: String,
    items: Vec<Insight>,
}

fn money(minor: i64, base: &str, digits: i32) -> String {
    let v = (minor as f64 / 10f64.powi(digits)).round() as i64;
    let raw = v.abs().to_string();
    let mut grouped = String::new();
    // Rupees are grouped in lakhs and crores, as everywhere else in the app: 98,94,663.
    let rupees = base == "INR";
    for (i, ch) in raw.chars().enumerate() {
        let left = raw.len() - i;
        let comma = if rupees && left > 3 {
            (left - 3).is_multiple_of(2)
        } else {
            left.is_multiple_of(3)
        };
        if i > 0 && comma {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let sign = if v < 0 { "-" } else { "" };
    if rupees {
        return format!("{sign}₹{grouped}");
    }
    format!("{base} {sign}{grouped}")
}

async fn insights(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<InsightsResp>> {
    let (today, base) = today_for(&state, user.id).await?;
    let digits: i32 =
        sqlx::query_scalar("SELECT minor_digits::int FROM currencies WHERE code = $1")
            .bind(&base)
            .fetch_optional(&state.db)
            .await?
            .unwrap_or(2);
    let first = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap();
    let (_, month_end) = month_range(first);
    let days_in_month = month_end.day() as f64;
    let elapsed = today.day() as f64;
    let prior_from = shift_months(first, 3);
    let prior_to = first.pred_opt().unwrap();
    let mut out: Vec<Insight> = vec![];

    // Months of history behind the average: someone two months in is compared with one month, not with a third of it.
    let started: Option<NaiveDate> = sqlx::query_scalar(
        "SELECT MIN(occurred_on) FROM transactions WHERE user_id = $1 AND deleted_at IS NULL",
    )
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    let history = started
        .map_or(3, |d| {
            (first.year() - d.year()) as i64 * 12 + first.month() as i64 - d.month() as i64
        })
        .clamp(1, 3);

    // 1. Category spending versus the recent average, scaled to how far into the month we are.
    #[derive(FromRow)]
    struct Cat {
        category_id: Uuid,
        name: String,
        mtd: i64,
        avg: i64,
    }
    let cats = sqlx::query_as::<_, Cat>(
        "SELECT t.category_id, c.name,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)) FILTER (WHERE t.occurred_on >= $3), 0)::bigint AS mtd,
                (COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)) FILTER (WHERE t.occurred_on BETWEEN $4 AND $5), 0) / $6)::bigint AS avg
         FROM txn_cat t JOIN categories c ON c.id = t.category_id
         WHERE t.user_id = $1 AND t.deleted_at IS NULL AND t.kind = 'expense' AND t.occurred_on BETWEEN $4 AND $7
           -- A premium that is known to come every few months is no surprise in the month it comes.
           AND NOT EXISTS (SELECT 1 FROM recurring_rules r WHERE r.id = t.recurring_rule_id AND (r.frequency = 'yearly' OR (r.frequency = 'monthly' AND r.interval_n > 1)))
         GROUP BY t.category_id, c.name",
    )
    .bind(user.id)
    .bind(&base)
    .bind(first)
    .bind(prior_from)
    .bind(prior_to)
    .bind(history)
    .bind(today)
    .fetch_all(&state.db)
    .await?;
    let min_signal = 50 * 10i64.pow(digits as u32); // ignore anything under 50 units of base currency
    for c in cats {
        if c.avg < min_signal && c.mtd < min_signal {
            continue;
        }
        let expected_so_far = (c.avg as f64 * elapsed / days_in_month) as i64;
        let link = Some(format!(
            "category_id={}&kind=expense&from={}&to={}",
            c.category_id, first, today
        ));
        if c.avg > 0 && expected_so_far > 0 && elapsed >= 5.0 {
            let ratio = c.mtd as f64 / expected_so_far as f64;
            // Above pace AND already beyond what a whole typical month brings, so a rent paid on day 1 isn't "high".
            if ratio >= 1.3
                && c.mtd - expected_so_far >= min_signal / 2
                && c.mtd as f64 > c.avg as f64 * 1.1
            {
                out.push(Insight {
                    id: format!("cat-up:{}", c.category_id),
                    kind: "category_up",
                    tone: "watch",
                    title: format!("{} is running high", c.name),
                    detail: format!(
                        "{} so far this month, about {}% above your usual pace ({history}-month average {} a month).",
                        money(c.mtd, &base, digits),
                        ((ratio - 1.0) * 100.0).round(),
                        money(c.avg, &base, digits)
                    ),
                    link,
                });
            } else if ratio <= 0.6 && expected_so_far >= min_signal {
                out.push(Insight {
                    id: format!("cat-down:{}", c.category_id),
                    kind: "category_down",
                    tone: "good",
                    title: format!("{} is below your usual", c.name),
                    detail: format!(
                        "{} so far, versus about {} by now in a typical month.",
                        money(c.mtd.max(0), &base, digits),
                        money(expected_so_far, &base, digits)
                    ),
                    link,
                });
            }
        } else if c.avg == 0 && c.mtd >= min_signal * 2 {
            out.push(Insight {
                id: format!("cat-new:{}", c.category_id),
                kind: "category_new",
                tone: "info",
                title: format!("New spending in {}", c.name),
                detail: format!(
                    "{} this month and nothing in this category over the last three.",
                    money(c.mtd, &base, digits)
                ),
                link,
            });
        }
    }

    // 2. Unusually large single charges this month, judged against the payee's own history.
    #[derive(FromRow)]
    struct Big {
        id: Uuid,
        payee: String,
        amount: i64,
        typical: i64,
        occurred_on: NaiveDate,
    }
    let big = sqlx::query_as::<_, Big>(
        "WITH history AS (
            -- Each payee charged this month, worked out once rather than for every one of its charges.
            SELECT lower(p.payee) AS payee, COUNT(*) AS n,
                   percentile_cont(0.5) WITHIN GROUP (ORDER BY convert_minor(p.amount_minor, p.currency, $2)) AS typical
            FROM transactions p
            WHERE p.user_id = $1 AND p.kind = 'expense' AND p.deleted_at IS NULL AND p.occurred_on < $3 AND p.occurred_on >= $3 - 365
              AND lower(p.payee) IN (SELECT lower(m.payee) FROM transactions m
                   WHERE m.user_id = $1 AND m.kind = 'expense' AND m.deleted_at IS NULL AND m.occurred_on BETWEEN $3 AND $5)
            GROUP BY lower(p.payee)
         )
         SELECT t.id, t.payee, convert_minor(t.amount_minor, t.currency, $2) AS amount, h.typical::bigint AS typical, t.occurred_on
         FROM transactions t
         JOIN history h ON h.payee = lower(t.payee) AND h.n >= 3
         WHERE t.user_id = $1 AND t.deleted_at IS NULL AND t.kind = 'expense' AND t.payee IS NOT NULL AND t.occurred_on BETWEEN $3 AND $5
           AND convert_minor(t.amount_minor, t.currency, $2) >= h.typical * 3 AND convert_minor(t.amount_minor, t.currency, $2) >= $4
         ORDER BY convert_minor(t.amount_minor, t.currency, $2) DESC LIMIT 3",
    )
    .bind(user.id)
    .bind(&base)
    .bind(first)
    .bind(min_signal)
    .bind(today)
    .fetch_all(&state.db)
    .await?;
    for b in big {
        out.push(Insight {
            id: format!("big:{}", b.id),
            kind: "large_charge",
            tone: "watch",
            title: format!("{} charged more than usual", b.payee),
            detail: format!(
                "{} on {}, versus a typical {}.",
                money(b.amount, &base, digits),
                b.occurred_on.format("%b %-d"),
                money(b.typical, &base, digits)
            ),
            link: Some(format!(
                "q={}&from={}&to={}",
                urlencode(&b.payee),
                first,
                today
            )),
        });
    }

    // 3. Budgets being used faster than their period is passing.
    for b in crate::budgets::statuses(&state.db, user.id, today).await? {
        let amount = b.amount_minor + b.carried_minor;
        if amount <= 0 {
            continue;
        }
        let spent = b.spent_minor;
        let cat = b.category_id;
        let used = spent as f64 / amount as f64;
        let len = ((b.period_end - b.period_start).num_days() + 1) as f64;
        let passed = ((today - b.period_start).num_days() + 1) as f64;
        let time = passed / len;
        let first = b.period_start;
        let unit = match b.period.as_str() {
            "weekly" => "week",
            "quarterly" => "quarter",
            "yearly" => "year",
            _ => "month",
        };
        let label = b.category_name.clone().unwrap_or_else(|| "Overall".into());
        if used >= 1.0 {
            out.push(Insight {
                id: format!(
                    "budget-over:{}",
                    cat.map(|c| c.to_string()).unwrap_or_default()
                ),
                kind: "budget_over",
                tone: "watch",
                title: format!("{label} budget is used up"),
                detail: format!(
                    "{} spent of {} with {} left.",
                    money(spent, &base, digits),
                    money(amount, &base, digits),
                    match (len - passed) as i64 {
                        1 => "1 day".to_string(),
                        n => format!("{n} days"),
                    }
                ),
                link: cat.map(|c| format!("category_id={c}&kind=expense&from={first}&to={today}")),
            });
        } else if used > time + 0.2 && time >= 0.15 {
            out.push(Insight {
                id: format!(
                    "budget-pace:{}",
                    cat.map(|c| c.to_string()).unwrap_or_default()
                ),
                kind: "budget_pace",
                tone: "watch",
                title: format!("{label} is spending faster than the {unit}"),
                detail: format!(
                    "{}% of the budget gone, {}% of the {unit} elapsed.",
                    (used * 100.0).round(),
                    (time * 100.0).round()
                ),
                link: cat.map(|c| format!("category_id={c}&kind=expense&from={first}&to={today}")),
            });
        }
    }

    // 4. Subscription changes in the last 30 days.
    let subs = sqlx::query_as::<_, (String, bool)>(
        "SELECT s.service_name, (s.cancelled_at IS NOT NULL) FROM subscriptions s
         JOIN recurring_rules r ON r.id = s.rule_id
         WHERE s.user_id = $1
           AND CASE WHEN s.cancelled_at IS NULL
                -- One made from payments that go back further is new here, not in the user's life.
                THEN r.created_at > now() - interval '30 days' AND NOT EXISTS (SELECT 1 FROM transactions t
                    WHERE t.recurring_rule_id = r.id AND t.deleted_at IS NULL AND t.occurred_on < CURRENT_DATE - 35)
                -- One saved as ended was over before, and a new price is not the end of the service.
                ELSE s.cancelled_at > now() - interval '30 days' AND s.cancelled_at > r.created_at + interval '1 minute'
                    AND NOT EXISTS (SELECT 1 FROM subscriptions o WHERE o.user_id = s.user_id AND o.id <> s.id
                        AND o.cancelled_at IS NULL AND lower(btrim(o.service_name)) = lower(btrim(s.service_name))) END",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    for (name, cancelled) in subs {
        out.push(Insight {
            id: format!("sub:{name}:{cancelled}"),
            kind: "subscription",
            tone: if cancelled { "good" } else { "info" },
            title: if cancelled {
                format!("{name} was cancelled")
            } else {
                format!("{name} was added")
            },
            detail: if cancelled {
                "One less recurring charge. It stays in your history.".into()
            } else {
                "A new recurring charge in the last 30 days.".into()
            },
            link: None,
        });
    }

    Ok(Json(InsightsResp {
        currency: base,
        items: out,
    }))
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/forecast", get(forecast))
        .route("/forecast/what-if", post(what_if))
        .route("/insights", get(insights))
        .route("/insights/compare", get(compare))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_is_exact_for_identity_and_halves() {
        assert_eq!(scale(12_345, Some(1_000_000_000)), 12_345);
        assert_eq!(scale(1_000, Some(500_000_000)), 500);
        assert_eq!(scale(1_000, None), 0);
    }

    #[test]
    fn months_shift_across_years() {
        let d = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        assert_eq!(
            shift_months(d, 1),
            NaiveDate::from_ymd_opt(2025, 12, 1).unwrap()
        );
        assert_eq!(
            month_range(d).1,
            NaiveDate::from_ymd_opt(2026, 1, 31).unwrap()
        );
    }

    #[test]
    fn urlencodes_payees() {
        assert_eq!(urlencode("Cafe & Co"), "Cafe%20%26%20Co");
    }
}
