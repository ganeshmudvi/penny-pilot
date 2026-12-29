use axum::{
    extract::{Path, State},
    routing::{get, patch},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    AppState,
};

pub const ACCOUNT_TYPES: &[&str] = &[
    "cash",
    "bank",
    "credit_card",
    "wallet",
    "savings",
    "investment",
];

/// SQL expression for the signed effect of a transaction row `t` on its account balance.
pub const SIGNED_AMOUNT: &str = "CASE t.kind WHEN 'income' THEN t.amount_minor WHEN 'expense' THEN -t.amount_minor \
     WHEN 'transfer' THEN CASE t.transfer_dir WHEN 'in' THEN t.amount_minor ELSE -t.amount_minor END END";

#[derive(Serialize, FromRow)]
pub struct Account {
    pub id: Uuid,
    pub name: String,
    #[sqlx(rename = "type")]
    #[serde(rename = "type")]
    pub kind: String,
    pub currency: String,
    pub opening_balance_minor: i64,
    pub balance_minor: i64,
    pub archived: bool,
    /// Credit cards only: the card's limit. Available credit = limit + balance (balance is negative when owed).
    pub credit_limit_minor: Option<i64>,
}

pub async fn fetch_accounts(
    state: &AppState,
    user_id: Uuid,
    id: Option<Uuid>,
) -> AppResult<Vec<Account>> {
    let sql = format!(
        "SELECT a.id, a.name, a.type, a.currency, a.opening_balance_minor, a.archived, a.credit_limit_minor,
                a.opening_balance_minor + COALESCE(SUM({SIGNED_AMOUNT}), 0)::bigint AS balance_minor
         FROM accounts a
         LEFT JOIN transactions t ON t.account_id = a.id AND t.deleted_at IS NULL
         WHERE a.user_id = $1 AND ($2::uuid IS NULL OR a.id = $2)
         GROUP BY a.id ORDER BY a.archived, a.created_at"
    );
    Ok(sqlx::query_as::<_, Account>(&sql)
        .bind(user_id)
        .bind(id)
        .fetch_all(&state.db)
        .await?)
}

async fn list_accounts(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<Account>>> {
    Ok(Json(fetch_accounts(&state, user.id, None).await?))
}

#[derive(Deserialize)]
struct NewAccount {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    currency: Option<String>,
    opening_balance_minor: Option<i64>,
    credit_limit_minor: Option<i64>,
}

const MAX_MINOR: i64 = 100_000_000_000_000;

fn check_limit(kind: &str, limit: Option<i64>) -> AppResult<()> {
    if let Some(l) = limit {
        if kind != "credit_card" {
            return Err(AppError::BadRequest(
                "only credit cards have a credit limit".into(),
            ));
        }
        if l <= 0 || l > MAX_MINOR {
            return Err(AppError::BadRequest(
                "credit limit must be greater than zero".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn check_opening(v: Option<i64>) -> AppResult<()> {
    if v.is_some_and(|v| v.abs() > MAX_MINOR) {
        return Err(AppError::BadRequest("opening balance is too large".into()));
    }
    Ok(())
}

async fn create_account(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<NewAccount>,
) -> AppResult<Json<Account>> {
    check_opening(req.opening_balance_minor)?;
    let name = req.name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::BadRequest("name is required".into()));
    }
    if !ACCOUNT_TYPES.contains(&req.kind.as_str()) {
        return Err(AppError::BadRequest("invalid account type".into()));
    }
    check_limit(&req.kind, req.credit_limit_minor)?;
    if req.kind == "credit_card" && req.credit_limit_minor.is_none() {
        return Err(AppError::BadRequest("credit limit is required".into()));
    }
    let currency: String = match req.currency {
        Some(c) => c.to_uppercase(),
        None => {
            sqlx::query_scalar("SELECT base_currency FROM users WHERE id = $1")
                .bind(user.id)
                .fetch_one(&state.db)
                .await?
        }
    };
    let known: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM currencies WHERE code = $1)")
            .bind(&currency)
            .fetch_one(&state.db)
            .await?;
    if !known {
        return Err(AppError::BadRequest(format!(
            "{currency} is not a supported currency"
        )));
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (user_id, name, type, currency, opening_balance_minor, credit_limit_minor) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id",
    )
    .bind(user.id)
    .bind(name)
    .bind(&req.kind)
    .bind(currency)
    .bind(req.opening_balance_minor.unwrap_or(0))
    .bind(req.credit_limit_minor)
    .fetch_one(&state.db)
    .await?;
    let acc = fetch_accounts(&state, user.id, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    Ok(Json(acc))
}

#[derive(Deserialize)]
struct UpdateAccount {
    name: Option<String>,
    opening_balance_minor: Option<i64>,
    archived: Option<bool>,
    credit_limit_minor: Option<i64>,
    /// Fix a wrongly chosen currency. `currency_mode`: "relabel" (default) keeps the numbers, "convert" applies today's rate.
    currency: Option<String>,
    currency_mode: Option<String>,
}

/// Goals carry their own currency. When a label is corrected without converting, they are corrected with it (all goals
/// in the old currency, or only those tracking one account), so progress stays the same.
pub async fn relabel_goals(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    from: &str,
    to: &str,
    account: Option<Uuid>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE goal_contributions c SET amount_minor = relabel_minor(c.amount_minor, $2, $3)
         FROM goals g WHERE g.id = c.goal_id AND g.user_id = $1 AND g.currency = $2 AND ($4::uuid IS NULL OR g.account_id = $4)",
    )
    .bind(user_id)
    .bind(from)
    .bind(to)
    .bind(account)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE goals SET target_minor = GREATEST(1, relabel_minor(target_minor, $2, $3)), currency = $3
         WHERE user_id = $1 AND currency = $2 AND ($4::uuid IS NULL OR account_id = $4)",
    )
    .bind(user_id)
    .bind(from)
    .bind(to)
    .bind(account)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn change_account_currency(
    state: &AppState,
    user_id: Uuid,
    id: Uuid,
    to: &str,
    mode: &str,
) -> AppResult<()> {
    if mode != "relabel" && mode != "convert" {
        return Err(AppError::BadRequest(
            "currency_mode must be relabel or convert".into(),
        ));
    }
    let to = to.trim().to_uppercase();
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM currencies c JOIN exchange_rates r ON r.quote = c.code WHERE c.code = $1)",
    )
    .bind(&to)
    .fetch_one(&state.db)
    .await?;
    if !known {
        return Err(AppError::BadRequest(format!(
            "{to} is not a supported currency"
        )));
    }
    let from: String =
        sqlx::query_scalar("SELECT currency FROM accounts WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
    if from == to {
        return Ok(());
    }
    if mode == "convert" {
        // GREATEST(1, NULL) would quietly turn every amount into 1, so a missing rate must stop us here.
        let rated: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM exchange_rates WHERE quote = $1 OR quote = $2",
        )
        .bind(&from)
        .bind(&to)
        .fetch_one(&state.db)
        .await?;
        if rated < 2 {
            return Err(AppError::BadRequest(format!(
                "There's no exchange rate stored for {from} or {to} yet, so the amounts can't be converted. Try again later, or choose to keep the numbers as they are."
            )));
        }
    }
    let cross: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM transactions t JOIN transactions o ON o.transfer_pair_id = t.transfer_pair_id AND o.id <> t.id
                  WHERE t.account_id = $1 AND t.user_id = $2 AND o.account_id <> $1 AND t.deleted_at IS NULL AND o.deleted_at IS NULL)
              + (SELECT count(*) FROM recurring_rules WHERE to_account_id = $1 AND user_id = $2 AND status <> 'ended')",
    )
    .bind(id)
    .bind(user_id)
    .fetch_one(&state.db)
    .await?;
    if cross > 0 {
        return Err(AppError::Conflict(
            "This account has transfers to or from your other accounts, and changing its currency would put the two sides of each transfer out of step. Delete or re-enter those transfers first, or leave the currency as it is.".into(),
        ));
    }
    let f = if mode == "convert" {
        "convert_minor"
    } else {
        "relabel_minor"
    };
    let mut tx = state.db.begin().await?;
    // Recurring rules/overrides are priced in the account's currency: update before the account row.
    sqlx::query(&format!(
        "UPDATE recurring_rules SET amount_minor = GREATEST(1, {f}(amount_minor, $3, $4))
         WHERE account_id = $1 AND user_id = $2"
    ))
    .bind(id)
    .bind(user_id)
    .bind(&from)
    .bind(&to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        "UPDATE recurring_occurrences o SET amount_override = GREATEST(1, {f}(o.amount_override, $3, $4))
         FROM recurring_rules r WHERE o.rule_id = r.id AND r.account_id = $1 AND o.user_id = $2
           AND o.amount_override IS NOT NULL"
    ))
    .bind(id)
    .bind(user_id)
    .bind(&from)
    .bind(&to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        "UPDATE transactions SET amount_minor = GREATEST(1, {f}(amount_minor, currency, $3)),
            currency = $3, updated_at = now()
         WHERE account_id = $1 AND user_id = $2 AND currency <> $3"
    ))
    .bind(id)
    .bind(user_id)
    .bind(&to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO transaction_history (transaction_id, user_id, action, snapshot)
         SELECT id, user_id, 'currency_change', to_jsonb(t) FROM transactions t
         WHERE account_id = $1 AND user_id = $2 AND updated_at = now() AND currency = $3",
    )
    .bind(id)
    .bind(user_id)
    .bind(&to)
    .execute(&mut *tx)
    .await?;
    sqlx::query("SELECT rebalance_splits($1)")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    if mode == "relabel" {
        relabel_goals(&mut tx, user_id, &from, &to, Some(id)).await?;
    }
    sqlx::query(&format!(
        "UPDATE accounts SET opening_balance_minor = {f}(opening_balance_minor, currency, $3),
            credit_limit_minor = {f}(credit_limit_minor, currency, $3), currency = $3
         WHERE id = $1 AND user_id = $2"
    ))
    .bind(id)
    .bind(user_id)
    .bind(&to)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize)]
struct Reconcile {
    /// What the account really held on `as_of`, signed (a card that owes 25,000 is -25,000).
    balance_minor: i64,
    /// The statement date; defaults to today.
    as_of: Option<chrono::NaiveDate>,
}

/// Works out the balance the account started with so that, on `as_of`, the recorded entries add up to the balance the
/// bank or card statement states. Nothing is capped or hidden: the opening balance is derived from a number the user
/// can read off a statement.
async fn reconcile(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<Reconcile>,
) -> AppResult<Json<Account>> {
    check_opening(Some(req.balance_minor))?;
    let mut tx = state.db.begin().await?;
    let sql = format!(
        "UPDATE accounts a SET opening_balance_minor = $3 - COALESCE(
            (SELECT SUM({SIGNED_AMOUNT})::bigint FROM transactions t
             WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.occurred_on <= COALESCE($4,
                (SELECT (now() AT TIME ZONE u.timezone)::date FROM users u WHERE u.id = a.user_id))), 0)
         WHERE a.id = $1 AND a.user_id = $2"
    );
    let done = sqlx::query(&sql)
        .bind(id)
        .bind(user.id)
        .bind(req.balance_minor)
        .bind(req.as_of)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    check_opening(
        sqlx::query_scalar::<_, i64>("SELECT opening_balance_minor FROM accounts WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?,
    )?;
    tx.commit().await?;
    let acc = fetch_accounts(&state, user.id, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    Ok(Json(acc))
}

async fn update_account(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateAccount>,
) -> AppResult<Json<Account>> {
    check_opening(req.opening_balance_minor)?;
    let kind: String =
        sqlx::query_scalar("SELECT type FROM accounts WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
    check_limit(&kind, req.credit_limit_minor)?;
    if let Some(cur) = &req.currency {
        let mode = req.currency_mode.as_deref().unwrap_or("relabel");
        change_account_currency(&state, user.id, id, cur, mode).await?;
    }
    let n = sqlx::query(
        "UPDATE accounts SET name = COALESCE($3, name),
            opening_balance_minor = COALESCE($4, opening_balance_minor),
            archived = COALESCE($5, archived),
            credit_limit_minor = COALESCE($6, credit_limit_minor)
         WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .bind(
        req.name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    )
    .bind(req.opening_balance_minor)
    .bind(req.archived)
    .bind(req.credit_limit_minor)
    .execute(&state.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    let acc = fetch_accounts(&state, user.id, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    Ok(Json(acc))
}

// ---- Categories ----

#[derive(Serialize, FromRow)]
pub struct Category {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub name: String,
    pub kind: String,
    pub icon: Option<String>,
    pub color: Option<String>,
}

async fn list_categories(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<Category>>> {
    Ok(Json(
        sqlx::query_as::<_, Category>(
            "SELECT id, parent_id, name, kind, icon, color FROM categories WHERE user_id = $1 ORDER BY kind, name",
        )
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

#[derive(Deserialize)]
struct NewCategory {
    name: String,
    kind: String,
    parent_id: Option<Uuid>,
    icon: Option<String>,
    color: Option<String>,
}

async fn create_category(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<NewCategory>,
) -> AppResult<Json<Category>> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::BadRequest("name is required".into()));
    }
    if req.kind != "income" && req.kind != "expense" {
        return Err(AppError::BadRequest(
            "kind must be income or expense".into(),
        ));
    }
    if let Some(pid) = req.parent_id {
        // Parent must belong to the user, have the same kind, and itself be top-level.
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND user_id = $2 AND kind = $3 AND parent_id IS NULL)",
        )
        .bind(pid)
        .bind(user.id)
        .bind(&req.kind)
        .fetch_one(&state.db)
        .await?;
        if !ok {
            return Err(AppError::BadRequest("invalid parent category".into()));
        }
    }
    let cat = sqlx::query_as::<_, Category>(
        "INSERT INTO categories (user_id, parent_id, name, kind, icon, color) VALUES ($1,$2,$3,$4,$5,$6)
         RETURNING id, parent_id, name, kind, icon, color",
    )
    .bind(user.id)
    .bind(req.parent_id)
    .bind(name)
    .bind(&req.kind)
    .bind(req.icon)
    .bind(req.color)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(cat))
}

#[derive(Deserialize)]
struct UpdateCategory {
    name: Option<String>,
    icon: Option<String>,
    color: Option<String>,
}

async fn update_category(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateCategory>,
) -> AppResult<Json<Category>> {
    let cat = sqlx::query_as::<_, Category>(
        "UPDATE categories SET name = COALESCE($3, name), icon = COALESCE($4, icon), color = COALESCE($5, color)
         WHERE id = $1 AND user_id = $2 RETURNING id, parent_id, name, kind, icon, color",
    )
    .bind(id)
    .bind(user.id)
    .bind(req.name.map(|s| s.trim().chars().take(100).collect::<String>()).filter(|s| !s.is_empty()))
    .bind(req.icon)
    .bind(req.color)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(cat))
}

async fn delete_category(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND user_id = $2)",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    let children: i64 =
        sqlx::query_scalar("SELECT count(*) FROM categories WHERE parent_id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_one(&state.db)
            .await?;
    if children > 0 {
        return Err(AppError::Conflict(format!(
            "This category has {children} subcategor{}. Move or delete {} first, so nothing is uncategorised by accident.",
            if children == 1 { "y" } else { "ies" },
            if children == 1 { "it" } else { "them" }
        )));
    }
    let splits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM transaction_splits WHERE category_id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
    if splits > 0 {
        return Err(AppError::Conflict(format!(
            "This category is used in {splits} split transaction{}. Re-categorise those splits first, then delete it.",
            if splits == 1 { "" } else { "s" }
        )));
    }
    let n = sqlx::query("DELETE FROM categories WHERE id = $1 AND user_id = $2")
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

async fn list_tags(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<String>>> {
    Ok(Json(
        sqlx::query_scalar("SELECT name FROM tags WHERE user_id = $1 ORDER BY name")
            .bind(user.id)
            .fetch_all(&state.db)
            .await?,
    ))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/accounts", get(list_accounts).post(create_account))
        .route("/accounts/{id}", patch(update_account))
        .route("/accounts/{id}/reconcile", axum::routing::post(reconcile))
        .route("/categories", get(list_categories).post(create_category))
        .route(
            "/categories/{id}",
            patch(update_category).delete(delete_category),
        )
        .route("/tags", get(list_tags))
}
