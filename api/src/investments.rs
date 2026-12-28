//! Investment plans: SIPs, RDs, FDs and the like. A plan owns an investment account (created with it) that holds what
//! has been put in, plus the recurring transfer feeding it. Money moved there is a transfer, never spending, and the
//! balance carries no interest or growth: it is the user's total contribution.

use axum::{
    extract::{Path, State},
    routing::{get, patch, post},
    Json, Router,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    accounts::SIGNED_AMOUNT,
    auth::AuthUser,
    error::{AppError, AppResult},
    recurring::{insert_rule, run_due, NewRule},
    AppState,
};

const KINDS: &[&str] = &["sip", "rd", "fd", "other"];

#[derive(Serialize, FromRow)]
struct PlanOut {
    id: Uuid,
    kind: String,
    name: String,
    notes: Option<String>,
    account_id: Uuid,
    rule_id: Option<Uuid>,
    currency: String,
    /// What has been put in so far (the plan account's balance).
    invested_minor: i64,
    /// One instalment (the recurring transfer's amount), if the plan repeats.
    instalment_minor: Option<i64>,
    frequency: Option<String>,
    interval_n: Option<i32>,
    next_instalment_on: Option<NaiveDate>,
    from_account_name: Option<String>,
    maturity_on: Option<NaiveDate>,
    /// active | ended (no more instalments are due) | closed (stopped by the user)
    status: String,
    monthly_equivalent_minor: i64,
}

#[derive(Serialize)]
struct PlansResp {
    items: Vec<PlanOut>,
    /// Totals in the user's base currency, active and ended plans.
    invested_total_minor: i64,
    monthly_total_minor: i64,
}

fn select() -> String {
    format!("SELECT p.id, p.kind, p.name, p.notes, p.account_id, p.rule_id, a.currency,
        (a.opening_balance_minor + COALESCE((SELECT SUM({SIGNED_AMOUNT})
            FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0))::bigint AS invested_minor,
        r.amount_minor AS instalment_minor, r.frequency, r.interval_n,
        CASE WHEN r.status = 'active' THEN r.next_run_on END AS next_instalment_on,
        fa.name AS from_account_name, p.maturity_on,
        CASE WHEN p.closed_at IS NOT NULL THEN 'closed' WHEN r.id IS NULL OR r.status = 'ended' THEN 'ended' ELSE 'active' END AS status,
        CASE WHEN p.closed_at IS NOT NULL OR r.id IS NULL OR r.status <> 'active' OR p.kind = 'fd' THEN 0
             ELSE ROUND(r.amount_minor::float8 * CASE r.frequency
                WHEN 'daily' THEN 30.4375 / r.interval_n WHEN 'weekly' THEN 4.348125 / r.interval_n
                WHEN 'monthly' THEN 1.0 / r.interval_n ELSE 1.0 / (12.0 * r.interval_n) END)::bigint END AS monthly_equivalent_minor
     FROM investment_plans p
     JOIN accounts a ON a.id = p.account_id
     LEFT JOIN recurring_rules r ON r.id = p.rule_id
     LEFT JOIN accounts fa ON fa.id = r.account_id")
}

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<PlansResp>> {
    let items = sqlx::query_as::<_, PlanOut>(&format!(
        "{} WHERE p.user_id = $1 ORDER BY (p.closed_at IS NOT NULL), p.created_at",
        select()
    ))
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let (invested_total_minor, monthly_total_minor): (i64, i64) = sqlx::query_as(&format!(
        "SELECT COALESCE(SUM(convert_minor(x.invested, x.currency, u.base_currency)), 0)::bigint,
                COALESCE(SUM(convert_minor(x.monthly, x.currency, u.base_currency)), 0)::bigint
         FROM (SELECT a.currency,
                  (a.opening_balance_minor + COALESCE((SELECT SUM({SIGNED_AMOUNT})
                      FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0))::bigint AS invested,
                  CASE WHEN p.closed_at IS NOT NULL OR r.id IS NULL OR r.status <> 'active' OR p.kind = 'fd' THEN 0
                       ELSE ROUND(r.amount_minor::float8 * CASE r.frequency
                          WHEN 'daily' THEN 30.4375 / r.interval_n WHEN 'weekly' THEN 4.348125 / r.interval_n
                          WHEN 'monthly' THEN 1.0 / r.interval_n ELSE 1.0 / (12.0 * r.interval_n) END)::bigint END AS monthly
               FROM investment_plans p JOIN accounts a ON a.id = p.account_id LEFT JOIN recurring_rules r ON r.id = p.rule_id
               WHERE p.user_id = $1) x
         CROSS JOIN users u WHERE u.id = $1",
    ))
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(PlansResp {
        items,
        invested_total_minor,
        monthly_total_minor,
    }))
}

#[derive(Deserialize)]
struct NewPlan {
    kind: String,
    name: String,
    /// The account the money comes out of.
    from_account_id: Uuid,
    amount_minor: i64,
    /// monthly (default), weekly or yearly. Ignored for an FD, which is a single deposit.
    frequency: Option<String>,
    start_on: NaiveDate,
    /// Last date money goes in (for example an RD's final instalment).
    end_on: Option<NaiveDate>,
    maturity_on: Option<NaiveDate>,
    notes: Option<String>,
    /// Already put in before the first instalment tracked here.
    already_invested_minor: Option<i64>,
}

fn clean_name(s: &str) -> AppResult<String> {
    let n = s.trim();
    if n.is_empty() || n.chars().count() > 100 {
        return Err(AppError::BadRequest(
            "give the plan a name of up to 100 characters, for example “Axis Bluechip SIP”".into(),
        ));
    }
    Ok(n.to_string())
}

fn clean_notes(s: Option<&str>) -> AppResult<Option<String>> {
    let n = s.map(str::trim).filter(|s| !s.is_empty());
    if n.is_some_and(|n| n.len() > 2000) {
        return Err(AppError::BadRequest(
            "notes are too long (max 2000 characters)".into(),
        ));
    }
    Ok(n.map(str::to_string))
}

async fn create(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<NewPlan>,
) -> AppResult<Json<PlanOut>> {
    if !KINDS.contains(&req.kind.as_str()) {
        return Err(AppError::BadRequest("invalid plan type".into()));
    }
    let name = clean_name(&req.name)?;
    let notes = clean_notes(req.notes.as_deref())?;
    if req.amount_minor <= 0 {
        return Err(AppError::BadRequest(
            "enter the amount you put in each time".into(),
        ));
    }
    let already = req.already_invested_minor.unwrap_or(0);
    if !(0..=100_000_000_000_000).contains(&already) {
        return Err(AppError::BadRequest(
            "the amount already invested is out of range".into(),
        ));
    }
    let frequency = req.frequency.as_deref().unwrap_or("monthly");
    if !["weekly", "monthly", "yearly"].contains(&frequency) {
        return Err(AppError::BadRequest(
            "an investment plan repeats weekly, monthly or yearly".into(),
        ));
    }
    if req.end_on.is_some_and(|e| e < req.start_on) {
        return Err(AppError::BadRequest(
            "the last instalment can't be before the first".into(),
        ));
    }
    let from: Option<String> = sqlx::query_scalar(
        "SELECT currency FROM accounts WHERE id = $1 AND user_id = $2 AND NOT archived AND type <> 'investment'",
    )
    .bind(req.from_account_id)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await?;
    let currency = from.ok_or_else(|| {
        AppError::BadRequest("pick the bank or cash account the money comes from".into())
    })?;

    let account_id: Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (user_id, name, type, currency, opening_balance_minor) VALUES ($1,$2,'investment',$3,$4) RETURNING id",
    )
    .bind(user.id)
    .bind(&name)
    .bind(&currency)
    .bind(already)
    .fetch_one(&state.db)
    .await?;

    let one_time = req.kind == "fd";
    let rule = NewRule {
        kind: "transfer".into(),
        amount_minor: req.amount_minor,
        account_id: req.from_account_id,
        to_account_id: Some(account_id),
        category_id: None,
        payee: Some(name.clone()),
        note: None,
        frequency: if one_time {
            "monthly".into()
        } else {
            frequency.into()
        },
        interval_n: Some(1),
        day_of_month: None,
        last_day_of_month: false,
        start_on: req.start_on,
        end_on: if one_time { None } else { req.end_on },
        max_occurrences: one_time.then_some(1),
        mode: Some("auto_post".into()),
        variable: None,
        subscription: None,
    };
    let rule_id = match insert_rule(&state, user.id, rule).await {
        Ok(id) => id,
        Err(e) => {
            // Leave nothing behind: the account existed only for this plan.
            let _ = sqlx::query("DELETE FROM accounts WHERE id = $1")
                .bind(account_id)
                .execute(&state.db)
                .await;
            return Err(e);
        }
    };
    let plan_id: Uuid = sqlx::query_scalar(
        "INSERT INTO investment_plans (user_id, account_id, rule_id, kind, name, notes, maturity_on) VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING id",
    )
    .bind(user.id)
    .bind(account_id)
    .bind(rule_id)
    .bind(&req.kind)
    .bind(&name)
    .bind(notes)
    .bind(req.maturity_on)
    .fetch_one(&state.db)
    .await?;
    // Instalments already due (a plan that started earlier) post now, matching entries you imported.
    run_due(&state.db, state.cache.as_deref()).await?;
    Ok(Json(load(&state, user.id, plan_id).await?))
}

async fn load(state: &AppState, uid: Uuid, id: Uuid) -> AppResult<PlanOut> {
    Ok(
        sqlx::query_as::<_, PlanOut>(&format!("{} WHERE p.id = $1 AND p.user_id = $2", select()))
            .bind(id)
            .bind(uid)
            .fetch_one(&state.db)
            .await?,
    )
}

#[derive(Deserialize)]
struct PlanPatch {
    name: String,
    notes: Option<String>,
    /// Always the full value: null clears the date.
    maturity_on: Option<NaiveDate>,
    /// New instalment for the payments still to come.
    amount_minor: Option<i64>,
}

async fn update(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<PlanPatch>,
) -> AppResult<Json<PlanOut>> {
    let name = clean_name(&req.name)?;
    let notes = clean_notes(req.notes.as_deref())?;
    if req.amount_minor.is_some_and(|a| a <= 0) {
        return Err(AppError::BadRequest(
            "enter the amount you put in each time".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "UPDATE investment_plans SET name = $3, notes = $4, maturity_on = $5
         WHERE id = $1 AND user_id = $2 AND closed_at IS NULL RETURNING account_id, rule_id",
    )
    .bind(id)
    .bind(user.id)
    .bind(&name)
    .bind(notes)
    .bind(req.maturity_on)
    .fetch_optional(&mut *tx)
    .await?;
    let (account_id, rule_id) = row.ok_or(AppError::NotFound)?;
    sqlx::query("UPDATE accounts SET name = $2 WHERE id = $1")
        .bind(account_id)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    if let (Some(amount), Some(rule_id)) = (req.amount_minor, rule_id) {
        sqlx::query("UPDATE recurring_rules SET amount_minor = $2, payee = $3 WHERE id = $1 AND status = 'active'")
            .bind(rule_id)
            .bind(amount)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(load(&state, user.id, id).await?))
}

/// Stops the plan: no more instalments are created. What was put in so far stays in the account and in history.
async fn stop(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let rule_id: Option<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE investment_plans SET closed_at = now() WHERE id = $1 AND user_id = $2 AND closed_at IS NULL RETURNING rule_id",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?;
    let rule_id = rule_id.ok_or(AppError::NotFound)?;
    if let Some(rule_id) = rule_id {
        sqlx::query("UPDATE recurring_rules SET status = 'ended' WHERE id = $1")
            .bind(rule_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/investments", get(list).post(create))
        .route("/investments/{id}", patch(update))
        .route("/investments/{id}/stop", post(stop))
}
