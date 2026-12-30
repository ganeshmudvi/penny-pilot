//! Net worth (accounts + manually valued holdings) and savings goals.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, patch},
    Json, Router,
};
use chrono::{Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    accounts::SIGNED_AMOUNT,
    auth::AuthUser,
    error::{AppError, AppResult},
    AppState,
};

const MAX_MINOR: i64 = 100_000_000_000_000;
const CLASSES: &[&str] = &[
    "property",
    "vehicle",
    "gold",
    "fixed_deposit",
    "retirement",
    "investment",
    "loan",
    "other",
];

fn clean_name(raw: &str) -> AppResult<String> {
    let n = raw.trim();
    if n.is_empty() || n.chars().count() > 80 {
        return Err(AppError::BadRequest(
            "name must be 1 to 80 characters".into(),
        ));
    }
    Ok(n.to_string())
}

fn check_amount(v: i64, what: &str) -> AppResult<()> {
    if !(0..=MAX_MINOR).contains(&v) {
        return Err(AppError::BadRequest(format!("{what} is out of range")));
    }
    Ok(())
}

async fn base_currency(state: &AppState, user_id: Uuid) -> AppResult<String> {
    Ok(
        sqlx::query_scalar("SELECT base_currency FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.db)
            .await?,
    )
}

async fn currency_exists(state: &AppState, code: &str) -> AppResult<()> {
    let ok: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM currencies WHERE code = $1)")
        .bind(code)
        .fetch_one(&state.db)
        .await?;
    if ok {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!("unknown currency {code}")))
    }
}

// ---------- Holdings ----------

#[derive(Serialize, FromRow)]
struct Holding {
    id: Uuid,
    name: String,
    class: String,
    is_liability: bool,
    currency: String,
    archived: bool,
    value_minor: Option<i64>,
    value_as_of: Option<NaiveDate>,
    /// Value converted to the user's base currency at today's rate.
    base_value_minor: Option<i64>,
}

const HOLDING_SELECT: &str = "SELECT h.id, h.name, h.class, h.is_liability, h.currency, h.archived,
        v.value_minor, v.as_of AS value_as_of,
        convert_minor(v.value_minor, h.currency, u.base_currency) AS base_value_minor
     FROM holdings h
     JOIN users u ON u.id = h.user_id
     LEFT JOIN LATERAL (SELECT value_minor, as_of FROM holding_values WHERE holding_id = h.id ORDER BY as_of DESC LIMIT 1) v ON TRUE
     WHERE h.user_id = $1 AND ($2::uuid IS NULL OR h.id = $2)
     ORDER BY h.archived, h.is_liability, h.created_at";

async fn fetch_holdings(state: &AppState, uid: Uuid, id: Option<Uuid>) -> AppResult<Vec<Holding>> {
    Ok(sqlx::query_as::<_, Holding>(HOLDING_SELECT)
        .bind(uid)
        .bind(id)
        .fetch_all(&state.db)
        .await?)
}

async fn list_holdings(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<Holding>>> {
    Ok(Json(fetch_holdings(&state, user.id, None).await?))
}

#[derive(Deserialize)]
struct NewHolding {
    name: String,
    class: String,
    is_liability: Option<bool>,
    currency: Option<String>,
    value_minor: i64,
    as_of: Option<NaiveDate>,
}

async fn create_holding(
    State(state): State<AppState>,
    user: AuthUser,
    Json(b): Json<NewHolding>,
) -> AppResult<(StatusCode, Json<Holding>)> {
    let name = clean_name(&b.name)?;
    if !CLASSES.contains(&b.class.as_str()) {
        return Err(AppError::BadRequest("unknown asset class".into()));
    }
    check_amount(b.value_minor, "value")?;
    if b.as_of
        .is_some_and(|d| d > Utc::now().date_naive() + chrono::Duration::days(1))
    {
        return Err(AppError::BadRequest(
            "valuation date cannot be in the future".into(),
        ));
    }
    let currency = match b.currency {
        Some(c) => c.to_uppercase(),
        None => base_currency(&state, user.id).await?,
    };
    currency_exists(&state, &currency).await?;
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let liability = b.is_liability.unwrap_or(b.class == "loan");
    let mut tx = state.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO holdings (user_id, name, class, is_liability, currency) VALUES ($1,$2,$3,$4,$5) RETURNING id",
    )
    .bind(user.id)
    .bind(&name)
    .bind(&b.class)
    .bind(liability)
    .bind(&currency)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO holding_values (holding_id, as_of, value_minor) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(b.as_of.unwrap_or(today))
        .bind(b.value_minor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let h = fetch_holdings(&state, user.id, Some(id)).await?.remove(0);
    Ok((StatusCode::CREATED, Json(h)))
}

#[derive(Deserialize)]
struct UpdateHolding {
    name: Option<String>,
    archived: Option<bool>,
    class: Option<String>,
    is_liability: Option<bool>,
    /// Corrects a currency chosen by mistake: the numbers stay the same.
    currency: Option<String>,
}

async fn update_holding(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<UpdateHolding>,
) -> AppResult<Json<Holding>> {
    let name = b.name.as_deref().map(clean_name).transpose()?;
    if b.class.as_deref().is_some_and(|c| !CLASSES.contains(&c)) {
        return Err(AppError::BadRequest("unknown asset class".into()));
    }
    let liability = b.is_liability.or(b.class.as_deref().map(|c| c == "loan"));
    let currency = b.currency.map(|c| c.trim().to_uppercase());
    if let Some(c) = &currency {
        currency_exists(&state, c).await?;
    }
    let mut tx = state.db.begin().await?;
    let was: String = sqlx::query_scalar(
        "SELECT currency FROM holdings WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if let Some(c) = currency.as_ref().filter(|c| **c != was) {
        sqlx::query("UPDATE holding_values SET value_minor = relabel_minor(value_minor, $2, $3) WHERE holding_id = $1")
            .bind(id)
            .bind(&was)
            .bind(c)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE holdings SET name = COALESCE($2, name), archived = COALESCE($3, archived), class = COALESCE($4, class),
            is_liability = COALESCE($5, is_liability), currency = COALESCE($6, currency) WHERE id = $1",
    )
    .bind(id)
    .bind(name)
    .bind(b.archived)
    .bind(b.class)
    .bind(liability)
    .bind(currency)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(
        fetch_holdings(&state, user.id, Some(id)).await?.remove(0),
    ))
}

async fn delete_holding(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query("DELETE FROM holdings WHERE id = $1 AND user_id = $2")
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

#[derive(Deserialize)]
struct NewValue {
    value_minor: i64,
    as_of: Option<NaiveDate>,
}

#[derive(Serialize, FromRow)]
struct HoldingValue {
    as_of: NaiveDate,
    value_minor: i64,
}

async fn owned_holding(state: &AppState, uid: Uuid, id: Uuid) -> AppResult<()> {
    let ok: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM holdings WHERE id = $1 AND user_id = $2)")
            .bind(id)
            .bind(uid)
            .fetch_one(&state.db)
            .await?;
    if ok {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

async fn add_value(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<NewValue>,
) -> AppResult<Json<Holding>> {
    owned_holding(&state, user.id, id).await?;
    check_amount(b.value_minor, "value")?;
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let as_of = b.as_of.unwrap_or(today);
    if as_of > Utc::now().date_naive() + chrono::Duration::days(1) {
        return Err(AppError::BadRequest(
            "valuation date cannot be in the future".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO holding_values (holding_id, as_of, value_minor) VALUES ($1,$2,$3)
         ON CONFLICT (holding_id, as_of) DO UPDATE SET value_minor = EXCLUDED.value_minor",
    )
    .bind(id)
    .bind(as_of)
    .bind(b.value_minor)
    .execute(&state.db)
    .await?;
    Ok(Json(
        fetch_holdings(&state, user.id, Some(id)).await?.remove(0),
    ))
}

async fn value_history(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Vec<HoldingValue>>> {
    owned_holding(&state, user.id, id).await?;
    Ok(Json(
        sqlx::query_as::<_, HoldingValue>(
            "SELECT as_of, value_minor FROM holding_values WHERE holding_id = $1 ORDER BY as_of DESC LIMIT 200",
        )
        .bind(id)
        .fetch_all(&state.db)
        .await?,
    ))
}

/// Removes a value entered for the wrong day. The last one left stays: a holding needs a value.
async fn delete_value(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, as_of)): Path<(Uuid, NaiveDate)>,
) -> AppResult<Json<Holding>> {
    owned_holding(&state, user.id, id).await?;
    let n = sqlx::query(
        "DELETE FROM holding_values WHERE holding_id = $1 AND as_of = $2
           AND EXISTS (SELECT 1 FROM holding_values o WHERE o.holding_id = $1 AND o.as_of <> $2)",
    )
    .bind(id)
    .bind(as_of)
    .execute(&state.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::BadRequest(
            "this is the only value on record, so add the right one before removing it".into(),
        ));
    }
    Ok(Json(
        fetch_holdings(&state, user.id, Some(id)).await?.remove(0),
    ))
}

// ---------- Net worth ----------

#[derive(Serialize)]
struct ClassTotal {
    class: String,
    total_minor: i64,
}

#[derive(Serialize)]
struct TrendPoint {
    month: String,
    assets_minor: i64,
    liabilities_minor: i64,
    net_minor: i64,
}

#[derive(Serialize)]
struct NetWorth {
    currency: String,
    assets_minor: i64,
    liabilities_minor: i64,
    net_minor: i64,
    by_class: Vec<ClassTotal>,
    trend: Vec<TrendPoint>,
    /// Holdings or accounts that could not be converted because no rate is stored.
    unconverted: i64,
}

async fn net_worth(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<NetWorth>> {
    let base = base_currency(&state, user.id).await?;

    // Current position by class. Accounts: positive balances are assets, negative are liabilities
    // (credit cards owing money, overdrafts). Holdings: by is_liability.
    let sql = format!(
        "WITH acct AS (
            SELECT a.type AS class,
                   convert_minor(a.opening_balance_minor + COALESCE(SUM({SIGNED_AMOUNT}), 0)::bigint, a.currency, $2) AS v,
                   a.opening_balance_minor + COALESCE(SUM({SIGNED_AMOUNT}), 0)::bigint AS raw
            FROM accounts a LEFT JOIN transactions t ON t.account_id = a.id AND t.deleted_at IS NULL
            WHERE a.user_id = $1 AND NOT a.archived GROUP BY a.id
         ), hold AS (
            SELECT h.class, h.is_liability, convert_minor(v.value_minor, h.currency, $2) AS v, v.value_minor AS raw
            FROM holdings h
            JOIN LATERAL (SELECT value_minor FROM holding_values WHERE holding_id = h.id ORDER BY as_of DESC LIMIT 1) v ON TRUE
            WHERE h.user_id = $1 AND NOT h.archived
         )
         SELECT class, (CASE WHEN v < 0 THEN 'debt' ELSE 'asset' END) AS side, SUM(ABS(v))::bigint AS total, COUNT(*) FILTER (WHERE v IS NULL)::bigint AS missing
           FROM (SELECT class, v FROM acct UNION ALL SELECT class, CASE WHEN is_liability THEN -v ELSE v END FROM hold) x
          GROUP BY class, side"
    );
    #[derive(FromRow)]
    struct Row {
        class: String,
        side: String,
        total: Option<i64>,
        missing: i64,
    }
    let rows = sqlx::query_as::<_, Row>(&sql)
        .bind(user.id)
        .bind(&base)
        .fetch_all(&state.db)
        .await?;
    let (mut assets, mut liabs, mut missing) = (0i64, 0i64, 0i64);
    let mut by_class: Vec<ClassTotal> = vec![];
    for r in rows {
        missing += r.missing;
        let t = r.total.unwrap_or(0);
        if r.side == "debt" {
            liabs += t;
            by_class.push(ClassTotal {
                class: format!("{}_debt", r.class),
                total_minor: -t,
            });
        } else {
            assets += t;
            by_class.push(ClassTotal {
                class: r.class,
                total_minor: t,
            });
        }
    }
    by_class.sort_by_key(|c| std::cmp::Reverse(c.total_minor.abs()));

    // Trend: month-end positions for the last 12 months, converted at today's rates.
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let trend_sql = format!(
        "WITH months AS (
            SELECT (date_trunc('month', $3::date) - (n || ' month')::interval + interval '1 month' - interval '1 day')::date AS d, n
            FROM generate_series(0, 11) n
         ),
         acct AS (
            SELECT m.d, convert_minor(a.opening_balance_minor + COALESCE(SUM({SIGNED_AMOUNT}) FILTER (WHERE t.occurred_on <= m.d), 0)::bigint, a.currency, $2) AS v
            FROM months m CROSS JOIN accounts a
            LEFT JOIN transactions t ON t.account_id = a.id AND t.deleted_at IS NULL
            WHERE a.user_id = $1 AND NOT a.archived
              AND LEAST(a.created_at::date, (SELECT MIN(f.occurred_on) FROM transactions f WHERE f.account_id = a.id AND f.deleted_at IS NULL)) <= m.d
            GROUP BY m.d, a.id
         ),
         hold AS (
            SELECT m.d, h.is_liability, convert_minor(v.value_minor, h.currency, $2) AS v
            FROM months m CROSS JOIN holdings h
            JOIN LATERAL (SELECT value_minor FROM holding_values WHERE holding_id = h.id AND as_of <= m.d ORDER BY as_of DESC LIMIT 1) v ON TRUE
            WHERE h.user_id = $1 AND NOT h.archived
         )
         SELECT to_char(m.d, 'YYYY-MM') AS month,
                (COALESCE((SELECT SUM(v) FROM acct WHERE acct.d = m.d AND v > 0), 0) + COALESCE((SELECT SUM(v) FROM hold WHERE hold.d = m.d AND NOT is_liability), 0))::bigint AS assets,
                (COALESCE((SELECT SUM(-v) FROM acct WHERE acct.d = m.d AND v < 0), 0) + COALESCE((SELECT SUM(v) FROM hold WHERE hold.d = m.d AND is_liability), 0))::bigint AS liabs
         FROM months m ORDER BY m.d"
    );
    #[derive(FromRow)]
    struct TRow {
        month: String,
        assets: i64,
        liabs: i64,
    }
    let trend = sqlx::query_as::<_, TRow>(&trend_sql)
        .bind(user.id)
        .bind(&base)
        .bind(today)
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .map(|r| TrendPoint {
            month: r.month,
            assets_minor: r.assets,
            liabilities_minor: r.liabs,
            net_minor: r.assets - r.liabs,
        })
        .collect();

    Ok(Json(NetWorth {
        currency: base,
        assets_minor: assets,
        liabilities_minor: liabs,
        net_minor: assets - liabs,
        by_class,
        trend,
        unconverted: missing,
    }))
}

// ---------- Goals ----------

#[derive(Serialize, FromRow)]
struct GoalRow {
    id: Uuid,
    name: String,
    target_minor: i64,
    currency: String,
    target_date: Option<NaiveDate>,
    account_id: Option<Uuid>,
    account_name: Option<String>,
    archived: bool,
    kind: String,
    saved_minor: i64,
    /// Added to this goal during the current calendar month (manual goals).
    added_this_month_minor: i64,
    /// Average amount added per month over the last 90 days (manual goals only).
    pace_minor: i64,
}

#[derive(Serialize)]
struct Goal {
    #[serde(flatten)]
    row: GoalRow,
    percent: i64,
    remaining_minor: i64,
    /// What to set aside each month to hit the target date.
    suggested_monthly_minor: Option<i64>,
    /// Sinking funds: this month's set-aside amount, and how much of it is still to put in.
    set_aside_minor: Option<i64>,
    set_aside_left_minor: Option<i64>,
    projected_completion: Option<NaiveDate>,
    status: &'static str,
}

async fn fetch_goals(state: &AppState, uid: Uuid, id: Option<Uuid>) -> AppResult<Vec<Goal>> {
    let sql = format!(
        "SELECT g.id, g.name, g.target_minor, g.currency, g.target_date, g.account_id, a.name AS account_name, g.archived, g.kind,
            CASE WHEN g.account_id IS NULL
                 THEN COALESCE((SELECT SUM(amount_minor) FROM goal_contributions WHERE goal_id = g.id), 0)
                 ELSE GREATEST(0, relabel_or_convert(
                        a.opening_balance_minor + COALESCE((SELECT SUM({SIGNED_AMOUNT}) FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0)::bigint,
                        a.currency, g.currency)) END::bigint AS saved_minor,
            COALESCE((SELECT SUM(amount_minor) FROM goal_contributions WHERE goal_id = g.id AND made_on >= date_trunc('month', (SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1))::date AND made_on <= (SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1)), 0)::bigint AS added_this_month_minor,
            floor(COALESCE((SELECT SUM(amount_minor) FROM goal_contributions WHERE goal_id = g.id AND made_on > (SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1) - 90 AND made_on <= (SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1)), 0) / 3.0)::bigint AS pace_minor
         FROM goals g LEFT JOIN accounts a ON a.id = g.account_id
         WHERE g.user_id = $1 AND ($2::uuid IS NULL OR g.id = $2)
         ORDER BY g.archived, g.created_at"
    )
    .replace("relabel_or_convert", "convert_minor");
    let rows = sqlx::query_as::<_, GoalRow>(&sql)
        .bind(uid)
        .bind(id)
        .fetch_all(&state.db)
        .await?;
    let (today, _) = crate::insights::today_for(state, uid).await?;
    Ok(rows.into_iter().map(|r| decorate(r, today)).collect())
}

fn months_between(from: NaiveDate, to: NaiveDate) -> i64 {
    let m = (to.year() - from.year()) as i64 * 12 + to.month() as i64 - from.month() as i64;
    // Part of a month counts as a month so the suggestion is never too optimistic.
    if to.day() > from.day() {
        m + 1
    } else {
        m
    }
}

/// Full months, so that the last one saved for has ended when the money is needed.
fn full_months(from: NaiveDate, to: NaiveDate) -> i64 {
    let m = (to.year() - from.year()) as i64 * 12 + to.month() as i64 - from.month() as i64;
    if to.day() < from.day() {
        m - 1
    } else {
        m
    }
}

fn decorate(r: GoalRow, today: NaiveDate) -> Goal {
    let remaining = (r.target_minor - r.saved_minor).max(0);
    let percent = if r.target_minor > 0 {
        (r.saved_minor.max(0) as i128 * 100 / r.target_minor as i128) as i64
    } else {
        0
    };
    let suggested = match r.target_date {
        Some(d) if remaining > 0 && d > today => {
            let m = full_months(today, d).max(1);
            Some((remaining + m - 1) / m)
        }
        _ => None,
    };
    let projected = if remaining == 0 {
        Some(today)
    } else if r.pace_minor > 0 {
        let m = (remaining + r.pace_minor - 1) / r.pace_minor;
        today.checked_add_months(chrono::Months::new(m.min(1200) as u32))
    } else {
        None
    };
    let status = if remaining == 0 {
        "reached"
    } else {
        match (r.target_date, projected) {
            (Some(d), _) if d <= today => "overdue",
            (Some(d), Some(p)) if p > d => "behind",
            (Some(_), Some(_)) => "on_track",
            _ => "in_progress",
        }
    };
    // Fixed for the whole month: what was left at the start of the month, spread over the months to the due date.
    let set_aside = match r.target_date {
        Some(d) if r.kind == "sinking" && d > today => {
            let start = (r.target_minor - (r.saved_minor - r.added_this_month_minor)).max(0);
            let m = months_between(today.with_day(1).unwrap_or(today), d).max(1);
            Some((start + m - 1) / m)
        }
        _ => None,
    };
    let set_aside_left = set_aside.map(|a| (a - r.added_this_month_minor).clamp(0, remaining));
    Goal {
        row: r,
        percent,
        remaining_minor: remaining,
        set_aside_minor: set_aside,
        set_aside_left_minor: set_aside_left,
        suggested_monthly_minor: suggested,
        projected_completion: projected,
        status,
    }
}

async fn list_goals(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Goal>>> {
    Ok(Json(fetch_goals(&state, user.id, None).await?))
}

#[derive(Deserialize)]
struct NewGoal {
    name: String,
    target_minor: i64,
    target_date: Option<NaiveDate>,
    account_id: Option<Uuid>,
    currency: Option<String>,
    /// "goal" (default) or "sinking" (an irregular expense saved for monthly).
    kind: Option<String>,
}

async fn create_goal(
    State(state): State<AppState>,
    user: AuthUser,
    Json(b): Json<NewGoal>,
) -> AppResult<(StatusCode, Json<Goal>)> {
    let name = clean_name(&b.name)?;
    if b.target_minor <= 0 || b.target_minor > MAX_MINOR {
        return Err(AppError::BadRequest(
            "target must be greater than zero".into(),
        ));
    }
    if let Some(d) = b.target_date {
        if d <= Utc::now().date_naive() {
            return Err(AppError::BadRequest(
                "target date must be in the future".into(),
            ));
        }
    }
    let kind = b.kind.as_deref().unwrap_or("goal");
    if !["goal", "sinking"].contains(&kind) {
        return Err(AppError::BadRequest("kind must be goal or sinking".into()));
    }
    if kind == "sinking" && b.target_date.is_none() {
        return Err(AppError::BadRequest(
            "A sinking fund needs a due date, so we can work out what to set aside each month."
                .into(),
        ));
    }
    if kind == "sinking" && b.account_id.is_some() {
        return Err(AppError::BadRequest(
            "Sinking funds are filled by monthly set-asides, not by an account balance.".into(),
        ));
    }
    let currency = match (&b.account_id, b.currency) {
        (Some(aid), _) => sqlx::query_scalar::<_, String>(
            "SELECT currency FROM accounts WHERE id = $1 AND user_id = $2 AND NOT archived",
        )
        .bind(aid)
        .bind(user.id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::BadRequest("linked account not found".into()))?,
        (None, Some(c)) => c.to_uppercase(),
        (None, None) => base_currency(&state, user.id).await?,
    };
    currency_exists(&state, &currency).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO goals (user_id, name, target_minor, currency, target_date, account_id, kind) VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING id",
    )
    .bind(user.id)
    .bind(&name)
    .bind(b.target_minor)
    .bind(&currency)
    .bind(b.target_date)
    .bind(b.account_id)
    .bind(kind)
    .fetch_one(&state.db)
    .await?;
    let g = fetch_goals(&state, user.id, Some(id)).await?.remove(0);
    Ok((StatusCode::CREATED, Json(g)))
}

#[derive(Deserialize)]
struct UpdateGoal {
    name: Option<String>,
    target_minor: Option<i64>,
    /// Omit to keep, null to clear.
    #[serde(default, deserialize_with = "crate::recurring::double_opt")]
    target_date: Option<Option<NaiveDate>>,
    /// The account it tracks. Omit to keep, null for contributions by hand.
    #[serde(default, deserialize_with = "crate::recurring::double_opt")]
    account_id: Option<Option<Uuid>>,
    kind: Option<String>,
    archived: Option<bool>,
}

async fn update_goal(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<UpdateGoal>,
) -> AppResult<Json<Goal>> {
    let old = fetch_goals(&state, user.id, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?
        .row;
    let name = b.name.as_deref().map(clean_name).transpose()?;
    let date = b.target_date.unwrap_or(old.target_date);
    // One already past stays until it is changed.
    if date != old.target_date && date.is_some_and(|d| d <= Utc::now().date_naive()) {
        return Err(AppError::BadRequest(
            "target date must be in the future".into(),
        ));
    }
    if let Some(t) = b.target_minor {
        if t <= 0 || t > MAX_MINOR {
            return Err(AppError::BadRequest(
                "target must be greater than zero".into(),
            ));
        }
    }
    let kind = b.kind.unwrap_or(old.kind);
    if !["goal", "sinking"].contains(&kind.as_str()) {
        return Err(AppError::BadRequest("kind must be goal or sinking".into()));
    }
    if kind == "sinking" && date.is_none() {
        return Err(AppError::BadRequest(
            "A sinking fund needs a due date, so we can work out what to set aside each month."
                .into(),
        ));
    }
    let account = b.account_id.unwrap_or(old.account_id);
    if kind == "sinking" && account.is_some() {
        return Err(AppError::BadRequest(
            "Sinking funds are filled by monthly set-asides, not by an account balance.".into(),
        ));
    }
    let mut currency = old.currency.clone();
    if let Some(aid) = account.filter(|_| account != old.account_id) {
        currency = sqlx::query_scalar(
            "SELECT currency FROM accounts WHERE id = $1 AND user_id = $2 AND NOT archived",
        )
        .bind(aid)
        .bind(user.id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::BadRequest("linked account not found".into()))?;
        let by_hand: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM goal_contributions WHERE goal_id = $1)",
        )
        .bind(id)
        .fetch_one(&state.db)
        .await?;
        if currency != old.currency && by_hand {
            return Err(AppError::BadRequest(format!(
                "this goal has contributions in {} and that account is in {currency}. Pick an account in {}, or remove the contributions first",
                old.currency, old.currency
            )));
        }
    }
    sqlx::query(
        "UPDATE goals SET name = COALESCE($3, name), target_minor = COALESCE($4, target_minor), target_date = $5,
                archived = COALESCE($6, archived), account_id = $7, kind = $8, currency = $9
         WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .bind(name)
    .bind(b.target_minor)
    .bind(date)
    .bind(b.archived)
    .bind(account)
    .bind(kind)
    .bind(currency)
    .execute(&state.db)
    .await?;
    Ok(Json(
        fetch_goals(&state, user.id, Some(id)).await?.remove(0),
    ))
}

async fn delete_goal(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query("DELETE FROM goals WHERE id = $1 AND user_id = $2")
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

#[derive(Deserialize)]
struct NewContribution {
    /// Negative to withdraw.
    amount_minor: i64,
    made_on: Option<NaiveDate>,
    note: Option<String>,
}

const MILESTONES: [i64; 4] = [25, 50, 75, 100];

async fn add_contribution(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<NewContribution>,
) -> AppResult<Json<Goal>> {
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    // Lock the goal so two simultaneous withdrawals can't both pass the balance check.
    let mut tx = state.db.begin().await?;
    let locked: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM goals WHERE id = $1 AND user_id = $2 FOR UPDATE")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&mut *tx)
            .await?;
    if locked.is_none() {
        return Err(AppError::NotFound);
    }
    let before = fetch_goals(&state, user.id, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    if before.row.archived {
        return Err(AppError::BadRequest(
            "restore this goal before adding to it".into(),
        ));
    }
    if b.made_on
        .is_some_and(|d| d > Utc::now().date_naive() + chrono::Duration::days(1))
    {
        return Err(AppError::BadRequest(
            "contribution date can't be in the future".into(),
        ));
    }
    if before.row.account_id.is_some() {
        return Err(AppError::BadRequest(
            "this goal tracks its account's balance; move money into the account instead".into(),
        ));
    }
    if b.amount_minor == 0 || b.amount_minor.abs() > MAX_MINOR {
        return Err(AppError::BadRequest(
            "amount must be a non-zero value".into(),
        ));
    }
    if b.amount_minor < 0 && before.row.saved_minor + b.amount_minor < 0 {
        return Err(AppError::BadRequest(
            "cannot withdraw more than has been saved".into(),
        ));
    }
    let note = b
        .note
        .map(|n| n.trim().chars().take(200).collect::<String>())
        .filter(|n| !n.is_empty());
    sqlx::query("INSERT INTO goal_contributions (goal_id, amount_minor, made_on, note) VALUES ($1,$2,$3,$4)")
        .bind(id)
        .bind(b.amount_minor)
        .bind(b.made_on.unwrap_or(today))
        .bind(note)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let after = fetch_goals(&state, user.id, Some(id)).await?.remove(0);
    // Gentle milestone notifications, once each.
    for m in MILESTONES {
        if before.percent < m && after.percent >= m {
            let msg = if m == 100 {
                format!("Goal reached: {}. Nicely done.", after.row.name)
            } else {
                format!("{} is {m}% funded.", after.row.name)
            };
            sqlx::query("INSERT INTO notifications (user_id, kind, message, dedupe_key, link) VALUES ($1,'goal',$2,$3,'/goals') ON CONFLICT DO NOTHING")
                .bind(user.id)
                .bind(msg)
                .bind(format!("goal:{id}:{m}"))
                .execute(&state.db)
                .await?;
        }
    }
    Ok(Json(after))
}

#[derive(Serialize, FromRow)]
struct Contribution {
    id: Uuid,
    amount_minor: i64,
    made_on: NaiveDate,
    note: Option<String>,
}

async fn list_contributions(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Vec<Contribution>>> {
    Ok(Json(
        sqlx::query_as::<_, Contribution>(
            "SELECT c.id, c.amount_minor, c.made_on, c.note FROM goal_contributions c JOIN goals g ON g.id = c.goal_id
             WHERE g.id = $1 AND g.user_id = $2 ORDER BY c.made_on DESC, c.created_at DESC LIMIT 200",
        )
        .bind(id)
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

/// Removes a contribution entered by mistake.
async fn delete_contribution(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, contribution)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Goal>> {
    let mut tx = state.db.begin().await?;
    sqlx::query_scalar::<_, Uuid>("SELECT id FROM goals WHERE id = $1 AND user_id = $2 FOR UPDATE")
        .bind(id)
        .bind(user.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    sqlx::query_scalar::<_, Uuid>(
        "DELETE FROM goal_contributions WHERE id = $1 AND goal_id = $2 RETURNING id",
    )
    .bind(contribution)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let left: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_minor), 0)::bigint FROM goal_contributions WHERE goal_id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if left < 0 {
        return Err(AppError::BadRequest(
            "more has been taken out since than would be left. Remove what was taken out first"
                .into(),
        ));
    }
    tx.commit().await?;
    Ok(Json(
        fetch_goals(&state, user.id, Some(id)).await?.remove(0),
    ))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/networth", get(net_worth))
        .route("/holdings", get(list_holdings).post(create_holding))
        .route(
            "/holdings/{id}",
            patch(update_holding).delete(delete_holding),
        )
        .route("/holdings/{id}/values", get(value_history).post(add_value))
        .route("/goals", get(list_goals).post(create_goal))
        .route("/goals/{id}", patch(update_goal).delete(delete_goal))
        .route(
            "/goals/{id}/contributions",
            get(list_contributions).post(add_contribution),
        )
        .route(
            "/goals/{id}/contributions/{contribution}",
            delete(delete_contribution),
        )
        .route("/holdings/{id}/values/{as_of}", delete(delete_value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn partial_months_round_up() {
        assert_eq!(months_between(d(2026, 1, 10), d(2026, 3, 10)), 2);
        assert_eq!(months_between(d(2026, 1, 10), d(2026, 3, 11)), 3);
        assert_eq!(months_between(d(2026, 12, 20), d(2027, 1, 5)), 1);
        // Five salaries come between 30 December and 1 June.
        assert_eq!(full_months(d(2026, 12, 30), d(2027, 6, 1)), 5);
        assert_eq!(full_months(d(2026, 1, 10), d(2026, 3, 10)), 2);
    }

    fn row(target: i64, saved: i64, pace: i64, date: Option<NaiveDate>) -> GoalRow {
        GoalRow {
            id: Uuid::nil(),
            name: "g".into(),
            target_minor: target,
            currency: "USD".into(),
            target_date: date,
            account_id: None,
            account_name: None,
            archived: false,
            kind: "goal".into(),
            added_this_month_minor: 0,
            saved_minor: saved,
            pace_minor: pace,
        }
    }

    #[test]
    fn goal_math() {
        let today = d(2026, 1, 1);
        let g = decorate(row(120_000, 20_000, 0, Some(d(2026, 11, 1))), today);
        assert_eq!(g.percent, 16);
        assert_eq!(g.remaining_minor, 100_000);
        assert_eq!(g.suggested_monthly_minor, Some(10_000));
        assert_eq!(g.status, "in_progress");
        let done = decorate(row(100, 150, 0, None), today);
        assert_eq!(done.status, "reached");
        assert_eq!(done.remaining_minor, 0);
        let behind = decorate(row(100_000, 0, 1_000, Some(d(2026, 6, 1))), today);
        assert_eq!(behind.status, "behind");
        let ok = decorate(row(10_000, 0, 5_000, Some(d(2026, 6, 1))), today);
        assert_eq!(ok.status, "on_track");
    }
}
