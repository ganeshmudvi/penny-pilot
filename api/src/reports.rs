use axum::{
    extract::{Path, Query, State},
    routing::{delete, get},
    Json, Router,
};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    accounts::fetch_accounts,
    auth::AuthUser,
    error::{AppError, AppResult},
    txns::{TxnRow, TXN_SELECT},
    AppState,
};

// ---------- Budgets ----------

#[derive(Deserialize)]
struct MonthQuery {
    /// YYYY-MM; defaults to the current month.
    month: Option<String>,
}

fn month_bounds(month: &Option<String>, today: NaiveDate) -> AppResult<(NaiveDate, NaiveDate)> {
    let start = match month {
        Some(m) => NaiveDate::parse_from_str(&format!("{m}-01"), "%Y-%m-%d")
            .ok()
            .filter(|d| (1970..=2100).contains(&d.year()))
            .ok_or_else(|| {
                AppError::BadRequest("month must be YYYY-MM, between 1970 and 2100".into())
            })?,
        None => NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today),
    };
    let next = if start.month() == 12 {
        NaiveDate::from_ymd_opt(start.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(start.year(), start.month() + 1, 1)
    }
    .ok_or_else(|| AppError::BadRequest("month is out of range".into()))?;
    let end = next
        .pred_opt()
        .ok_or_else(|| AppError::BadRequest("month is out of range".into()))?;
    Ok((start, end))
}

type BudgetRow = crate::budgets::Status;

async fn list_budgets(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<MonthQuery>,
) -> AppResult<Json<Vec<BudgetRow>>> {
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let (from, to) = month_bounds(&q.month, today)?;
    // The current month is measured up to today; other months at their last day.
    let on = if today >= from && today <= to {
        today
    } else {
        to
    };
    let mut rows = crate::budgets::statuses(&state.db, user.id, on).await?;
    // Committed spending still to come: recurring expenses due between today and the end of each period.
    if rows
        .iter()
        .any(|b| b.period_start <= today && today <= b.period_end)
    {
        let furthest = rows.iter().map(|b| b.period_end).max().unwrap_or(today);
        let days = (furthest - today).num_days().clamp(0, 400);
        let items = crate::recurring::project(&state, user.id, days).await?;
        let base: String = sqlx::query_scalar("SELECT base_currency FROM users WHERE id = $1")
            .bind(user.id)
            .fetch_one(&state.db)
            .await?;
        let parents: std::collections::HashMap<Uuid, Option<Uuid>> =
            sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
                "SELECT id, parent_id FROM categories WHERE user_id = $1",
            )
            .bind(user.id)
            .fetch_all(&state.db)
            .await?
            .into_iter()
            .collect();
        // No stored rate for a currency: leave that item out rather than failing the page.
        let converted = crate::fx::convert_all(
            &state.db,
            &base,
            items.iter().map(|i| (i.amount_minor, i.currency.clone())),
        )
        .await?;
        for b in rows
            .iter_mut()
            .filter(|b| b.period_start <= today && today <= b.period_end)
        {
            let mut total = 0i64;
            for (it, amount) in items
                .iter()
                .zip(&converted)
                .filter(|(i, _)| i.kind == "expense" && i.date >= today && i.date <= b.period_end)
            {
                let matches = match b.category_id {
                    None => true,
                    Some(c) => {
                        it.category_id == Some(c)
                            || it
                                .category_id
                                .and_then(|x| parents.get(&x).copied().flatten())
                                == Some(c)
                    }
                };
                if matches {
                    total += amount.unwrap_or(0);
                }
            }
            b.upcoming_committed_minor = total;
        }
    }
    Ok(Json(rows))
}

#[derive(Deserialize)]
struct SetBudget {
    /// The budget being edited, so that it can move to another category.
    id: Option<Uuid>,
    category_id: Option<Uuid>,
    amount_minor: i64,
    /// weekly, monthly (default), quarterly or yearly
    period: Option<String>,
    rollover: Option<bool>,
}

async fn set_budget(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<SetBudget>,
) -> AppResult<Json<serde_json::Value>> {
    if req.amount_minor <= 0 {
        return Err(AppError::BadRequest(
            "budget must be greater than zero".into(),
        ));
    }
    if let Some(cid) = req.category_id {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND user_id = $2 AND kind = 'expense')",
        )
        .bind(cid)
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
        if !ok {
            return Err(AppError::BadRequest(
                "budgets can only target expense categories".into(),
            ));
        }
    }
    if req.amount_minor > 100_000_000_000_000 {
        return Err(AppError::BadRequest("budget is too large".into()));
    }
    let period = req.period.as_deref().unwrap_or("monthly");
    if !crate::budgets::PERIODS.contains(&period) {
        return Err(AppError::BadRequest(
            "period must be weekly, monthly, quarterly or yearly".into(),
        ));
    }
    if let Some(id) = req.id {
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM budgets WHERE user_id = $1 AND category_id IS NOT DISTINCT FROM $2 AND id <> $3)",
        )
        .bind(user.id)
        .bind(req.category_id)
        .bind(id)
        .fetch_one(&state.db)
        .await?;
        if taken {
            return Err(AppError::Conflict(
                "There's already a budget for that. Edit or delete that one instead.".into(),
            ));
        }
        sqlx::query("UPDATE budgets SET category_id = $3 WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .bind(req.category_id)
            .execute(&state.db)
            .await?;
    }
    sqlx::query(
        "INSERT INTO budgets (user_id, category_id, amount_minor, period, rollover) VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (user_id, category_id) DO UPDATE SET amount_minor = EXCLUDED.amount_minor,
            period = EXCLUDED.period, rollover = EXCLUDED.rollover,
            created_at = CASE WHEN budgets.period <> EXCLUDED.period OR budgets.rollover <> EXCLUDED.rollover THEN now() ELSE budgets.created_at END",
    )
    .bind(user.id)
    .bind(req.category_id)
    .bind(req.amount_minor)
    .bind(period)
    .bind(req.rollover.unwrap_or(false))
    .execute(&state.db)
    .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn delete_budget(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let n = sqlx::query("DELETE FROM budgets WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&state.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------- Dashboard ----------

#[derive(Deserialize)]
struct DashQuery {
    from: NaiveDate,
    to: NaiveDate,
}

#[derive(Serialize, FromRow)]
struct CategorySpend {
    category_id: Option<Uuid>,
    name: String,
    total_minor: i64,
}

#[derive(Serialize, FromRow)]
struct SeriesPoint {
    bucket: NaiveDate,
    income_minor: i64,
    expense_minor: i64,
}

#[derive(Serialize)]
struct Dashboard {
    /// Everything owned less everything owed, investments included. For a history of it, see net worth.
    net_balance_minor: i64,
    /// Money that can be used today: bank, savings, cash and wallet accounts.
    available_minor: i64,
    /// Owed on credit cards.
    card_debt_minor: i64,
    income_minor: i64,
    /// Spending after refunds on credit cards.
    expense_minor: i64,
    /// The refunds already taken off `expense_minor`.
    refunds_minor: i64,
    by_category: Vec<CategorySpend>,
    series: Vec<SeriesPoint>,
    series_unit: &'static str,
    budgets: Vec<BudgetRow>,
    subscription_monthly_minor: i64,
    recent: Vec<TxnRow>,
    /// Accounts and transactions left out of the totals because no exchange rate is stored for their currency.
    unconverted_count: i64,
}

async fn dashboard(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<DashQuery>,
) -> AppResult<Json<Dashboard>> {
    if q.to < q.from || (q.to - q.from).num_days() > 3660 {
        return Err(AppError::BadRequest("invalid date range".into()));
    }
    let accounts = fetch_accounts(&state, user.id, None).await?;
    let base: String = sqlx::query_scalar("SELECT base_currency FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    // Each account's balance is converted into the base currency at the latest stored rate.
    let (mut net_balance_minor, mut available_minor, mut card_debt_minor) = (0i64, 0i64, 0i64);
    let mut unconverted_count: i64 = 0;
    let open: Vec<_> = accounts.iter().filter(|a| !a.archived).collect();
    let balances = open.iter().map(|a| (a.balance_minor, a.currency.clone()));
    let converted = crate::fx::convert_all(&state.db, &base, balances).await?;
    for (a, converted) in open.iter().zip(converted) {
        match converted {
            Some(c) => {
                net_balance_minor += c;
                match a.kind.as_str() {
                    t if crate::insights::SPENDABLE.contains(&format!("'{t}'")) => {
                        available_minor += c
                    }
                    "credit_card" => card_debt_minor += (-c).max(0),
                    _ => {}
                }
            }
            None => unconverted_count += 1,
        }
    }
    unconverted_count += sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM transactions WHERE user_id=$1 AND deleted_at IS NULL AND occurred_on BETWEEN $2 AND $3
           AND kind IN ('income','expense') AND convert_minor(amount_minor, currency, $4) IS NULL",
    )
    .bind(user.id)
    .bind(q.from)
    .bind(q.to)
    .bind(&base)
    .fetch_one(&state.db)
    .await?;

    let (income_minor, expense_minor, refunds_minor): (i64, i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(convert_minor(amount_minor, currency, $4)) FILTER (WHERE kind='income'),0)::bigint,
                COALESCE(SUM(convert_minor(amount_minor, currency, $4)) FILTER (WHERE kind='expense'),0)::bigint,
                COALESCE(-SUM(convert_minor(amount_minor, currency, $4)) FILTER (WHERE card_credit='refund'),0)::bigint
         FROM txn_flow WHERE user_id=$1 AND deleted_at IS NULL AND occurred_on BETWEEN $2 AND $3",
    )
    .bind(user.id)
    .bind(q.from)
    .bind(q.to)
    .bind(&base)
    .fetch_one(&state.db)
    .await?;

    // Roll sub-categories up into their parent for the breakdown.
    let by_category = sqlx::query_as::<_, CategorySpend>(
        "SELECT COALESCE(p.id, c.id) AS category_id, COALESCE(p.name, c.name, 'Uncategorized') AS name,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $4)), 0)::bigint AS total_minor
         FROM txn_cat t
         LEFT JOIN categories c ON c.id = t.category_id
         LEFT JOIN categories p ON p.id = c.parent_id
         WHERE t.user_id=$1 AND t.kind='expense' AND t.deleted_at IS NULL AND t.occurred_on BETWEEN $2 AND $3
         GROUP BY 1, 2 ORDER BY total_minor DESC",
    )
    .bind(user.id)
    .bind(q.from)
    .bind(q.to)
    .bind(&base)
    .fetch_all(&state.db)
    .await?;

    let unit = if (q.to - q.from).num_days() > 92 {
        "month"
    } else {
        "day"
    };
    let series = sqlx::query_as::<_, SeriesPoint>(
        "SELECT date_trunc($4, t.occurred_on)::date AS bucket,
                COALESCE(SUM(convert_minor(amount_minor, currency, $5)) FILTER (WHERE kind='income'),0)::bigint AS income_minor,
                COALESCE(SUM(convert_minor(amount_minor, currency, $5)) FILTER (WHERE kind='expense'),0)::bigint AS expense_minor
         FROM txn_flow t
         WHERE t.user_id=$1 AND t.kind IN ('income','expense') AND t.deleted_at IS NULL AND t.occurred_on BETWEEN $2 AND $3
         GROUP BY 1 ORDER BY 1",
    )
    .bind(user.id)
    .bind(q.from)
    .bind(q.to)
    .bind(unit)
    .bind(&base)
    .fetch_all(&state.db)
    .await?;

    // Budgets are monthly; show the month containing the end of the selected range.
    let month = Some(format!("{:04}-{:02}", q.to.year(), q.to.month()));
    let budgets = list_budgets(
        State(state.clone()),
        AuthUser { id: user.id },
        Query(MonthQuery { month }),
    )
    .await?
    .0;

    let subscription_monthly_minor = subscription_monthly_total(&state, user.id).await?;

    let recent_sql = format!(
        "{} WHERE t.user_id = $1 AND t.deleted_at IS NULL AND (t.transfer_dir IS NULL OR t.transfer_dir = 'out')
         ORDER BY t.occurred_on DESC, t.created_at DESC LIMIT 8", *TXN_SELECT
    );
    let recent = sqlx::query_as::<_, TxnRow>(&recent_sql)
        .bind(user.id)
        .fetch_all(&state.db)
        .await?;

    Ok(Json(Dashboard {
        net_balance_minor,
        available_minor,
        card_debt_minor,
        income_minor,
        expense_minor,
        refunds_minor,
        by_category,
        series,
        series_unit: unit,
        budgets,
        subscription_monthly_minor,
        recent,
        unconverted_count,
    }))
}

/// Monthly-equivalent cost of all active subscriptions.
pub async fn subscription_monthly_total(state: &AppState, user_id: Uuid) -> AppResult<i64> {
    Ok(subscription_totals(state, user_id).await?.0)
}

/// Monthly and yearly cost of all active subscriptions, in the base currency.
pub async fn subscription_totals(state: &AppState, user_id: Uuid) -> AppResult<(i64, i64)> {
    let total: Option<f64> = sqlx::query_scalar(
        "SELECT SUM(convert_minor(r.amount_minor, a.currency, u.base_currency)::float8 * CASE r.frequency
                WHEN 'daily' THEN 365.25 / r.interval_n
                WHEN 'weekly' THEN 52.1775 / r.interval_n
                WHEN 'monthly' THEN 12.0 / r.interval_n
                WHEN 'yearly' THEN 1.0 / r.interval_n END)
         FROM subscriptions s JOIN recurring_rules r ON r.id = s.rule_id
         JOIN accounts a ON a.id = r.account_id JOIN users u ON u.id = s.user_id
         WHERE s.user_id = $1 AND s.cancelled_at IS NULL AND r.status = 'active'",
    )
    .bind(user_id)
    .fetch_one(&state.db)
    .await?;
    let yearly = total.unwrap_or(0.0);
    Ok(((yearly / 12.0).round() as i64, yearly.round() as i64))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/budgets", get(list_budgets).put(set_budget))
        .route("/budgets/{id}", delete(delete_budget))
        .route("/reports/dashboard", get(dashboard))
}
