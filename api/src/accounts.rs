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
    investments::CAME_BACK,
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

/// SQL expression for the signed effect of a transaction row `t` on its account balance. A payment that nothing confirms has
/// none (see `unconfirmed`).
pub const SIGNED_AMOUNT: &str = "CASE WHEN t.uncounted THEN 0 ELSE CASE t.kind WHEN 'income' THEN t.amount_minor WHEN 'expense' THEN -t.amount_minor \
     WHEN 'transfer' THEN CASE t.transfer_dir WHEN 'in' THEN t.amount_minor ELSE -t.amount_minor END END END";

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
    /// Credit cards only: the day of the month a bill is due.
    pub due_day: Option<i16>,
    /// Tell the user when the balance is below this.
    pub low_balance_minor: Option<i64>,
    /// `loan` or `investment` when a loan or a plan owns it. Those are changed on their own screen.
    pub belongs_to: Option<String>,
    /// Its loan is paid off, or its plan is closed, and nothing is left in it. It is kept for its history only.
    pub finished: bool,
}

pub async fn fetch_accounts(
    state: &AppState,
    user_id: Uuid,
    id: Option<Uuid>,
) -> AppResult<Vec<Account>> {
    let sql = format!(
        "SELECT a.id, a.name, a.type, a.currency, a.opening_balance_minor, a.archived, a.credit_limit_minor, a.due_day, a.low_balance_minor,
                CASE WHEN EXISTS (SELECT 1 FROM loans l WHERE l.account_id = a.id) THEN 'loan'
                     WHEN EXISTS (SELECT 1 FROM investment_plans p WHERE p.account_id = a.id) THEN 'investment' END AS belongs_to,
                (EXISTS (SELECT 1 FROM loans l WHERE l.account_id = a.id AND l.closed_at IS NOT NULL)
                    OR EXISTS (SELECT 1 FROM investment_plans p WHERE p.account_id = a.id AND (p.closed_at IS NOT NULL OR ({CAME_BACK}))))
                    AND a.opening_balance_minor + COALESCE(SUM({SIGNED_AMOUNT}), 0) = 0 AS finished,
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
    due_day: Option<i16>,
    low_balance_minor: Option<i64>,
}

fn check_due_day(day: Option<i16>) -> AppResult<()> {
    if day.is_some_and(|d| !(1..=31).contains(&d)) {
        return Err(AppError::BadRequest(
            "the due day must be a day of the month, from 1 to 31".into(),
        ));
    }
    Ok(())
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
    check_opening(req.low_balance_minor)?;
    check_due_day(req.due_day)?;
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
        "INSERT INTO accounts (user_id, name, type, currency, opening_balance_minor, credit_limit_minor, due_day, low_balance_minor) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
    )
    .bind(user.id)
    .bind(name)
    .bind(&req.kind)
    .bind(currency)
    .bind(req.opening_balance_minor.unwrap_or(0))
    .bind(req.credit_limit_minor)
    .bind(req.due_day)
    .bind(req.low_balance_minor)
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
    /// Fix a wrongly chosen type.
    #[serde(rename = "type")]
    kind: Option<String>,
    opening_balance_minor: Option<i64>,
    archived: Option<bool>,
    credit_limit_minor: Option<i64>,
    /// Fix a wrongly chosen currency. `currency_mode`: "relabel" (default) keeps the numbers, "convert" applies today's rate.
    currency: Option<String>,
    currency_mode: Option<String>,
    /// Omit to keep, null to clear.
    #[serde(default, deserialize_with = "crate::recurring::double_opt")]
    due_day: Option<Option<i16>>,
    #[serde(default, deserialize_with = "crate::recurring::double_opt")]
    low_balance_minor: Option<Option<i64>>,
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
    // What its statements said was in the old currency.
    sqlx::query("UPDATE import_batches SET statement_on = NULL WHERE account_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE accounts SET matched_on = NULL WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if mode == "relabel" {
        relabel_goals(&mut tx, user_id, &from, &to, Some(id)).await?;
    }
    sqlx::query(&format!(
        "UPDATE loans l SET borrowed_minor = {f}(l.borrowed_minor, a.currency, $2) FROM accounts a WHERE a.id = l.account_id AND a.id = $1"
    ))
    .bind(id)
    .bind(&to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        "UPDATE accounts SET opening_balance_minor = {f}(opening_balance_minor, currency, $3),
            credit_limit_minor = {f}(credit_limit_minor, currency, $3),
            low_balance_minor = {f}(low_balance_minor, currency, $3), currency = $3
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
    // Remembered for a card, so that importing older bills later doesn't undo it.
    sqlx::query(
        "UPDATE accounts a SET matched_minor = $2, matched_on = COALESCE($3,
            (SELECT (now() AT TIME ZONE u.timezone)::date FROM users u WHERE u.id = a.user_id))
         WHERE a.id = $1 AND a.type = 'credit_card'",
    )
    .bind(id)
    .bind(req.balance_minor)
    .bind(req.as_of)
    .execute(&mut *tx)
    .await?;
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

/// Corrects an account's type. Its entries stay; only what the new type can't have is cleared.
async fn change_type(
    state: &AppState,
    user_id: Uuid,
    id: Uuid,
    (from, to): (&str, &str),
    limit: Option<i64>,
) -> AppResult<()> {
    if !ACCOUNT_TYPES.contains(&to) {
        return Err(AppError::BadRequest("invalid account type".into()));
    }
    let plan: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM investment_plans WHERE account_id = $1)")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
    if plan {
        return Err(AppError::Conflict(
            "This account belongs to an investment plan, so its type can't change. Edit or delete the plan under Investments instead.".into(),
        ));
    }
    if from == "loan" {
        return Err(AppError::Conflict(
            "This account belongs to a loan, so its type can't change. Edit or delete the loan under Loans instead.".into(),
        ));
    }
    if to == "credit_card" && limit.is_none() {
        return Err(AppError::BadRequest("enter the card's credit limit".into()));
    }
    let mut tx = state.db.begin().await?;
    if (from == "credit_card") != (to == "credit_card") {
        // Money coming in is filed under spending on a card (a refund) and under income anywhere else.
        let fits = if to == "credit_card" {
            "expense"
        } else {
            "income"
        };
        sqlx::query(
            "INSERT INTO transaction_history (transaction_id, user_id, action, snapshot)
             SELECT t.id, t.user_id, 'update', to_jsonb(t) FROM transactions t JOIN categories c ON c.id = t.category_id
             WHERE t.account_id = $1 AND t.kind = 'income' AND t.deleted_at IS NULL AND c.kind <> $2",
        )
        .bind(id)
        .bind(fits)
        .execute(&mut *tx)
        .await?;
        for table in ["transactions", "recurring_rules"] {
            sqlx::query(&format!(
                "UPDATE {table} t SET category_id = NULL FROM categories c
                 WHERE c.id = t.category_id AND t.account_id = $1 AND t.kind = 'income' AND c.kind <> $2"
            ))
            .bind(id)
            .bind(fits)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "DELETE FROM transaction_splits s USING transactions t, categories c
             WHERE t.id = s.transaction_id AND c.id = s.category_id AND t.account_id = $1 AND t.kind = 'income' AND c.kind <> $2",
        )
        .bind(id)
        .bind(fits)
        .execute(&mut *tx)
        .await?;
        // Changing the type and back is a slip put right: what the first change cleared, and nobody has touched since,
        // returns.
        sqlx::query(
            "UPDATE transactions t SET category_id = c.id FROM transaction_history h, categories c
             WHERE t.account_id = $1 AND t.kind = 'income' AND t.deleted_at IS NULL AND t.category_id IS NULL
               AND h.id = (SELECT max(x.id) FROM transaction_history x WHERE x.transaction_id = t.id)
               AND h.snapshot->>'kind' = 'income' AND c.id = (h.snapshot->>'category_id')::uuid
               AND c.user_id = t.user_id AND c.kind = $2
               AND NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id)",
        )
        .bind(id)
        .bind(fits)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE accounts SET type = $3, matched_on = CASE WHEN $3 = 'credit_card' THEN matched_on END,
            credit_limit_minor = CASE WHEN $3 = 'credit_card' THEN $4 END WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user_id)
    .bind(to)
    .bind(limit)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn update_account(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateAccount>,
) -> AppResult<Json<Account>> {
    check_opening(req.opening_balance_minor)?;
    check_due_day(req.due_day.flatten())?;
    check_opening(req.low_balance_minor.flatten())?;
    let kind: String =
        sqlx::query_scalar("SELECT type FROM accounts WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
    let to = req.kind.clone().unwrap_or_else(|| kind.clone());
    check_limit(&to, req.credit_limit_minor)?;
    if to != kind {
        change_type(&state, user.id, id, (&kind, &to), req.credit_limit_minor).await?;
    }
    if let Some(cur) = &req.currency {
        let mode = req.currency_mode.as_deref().unwrap_or("relabel");
        change_account_currency(&state, user.id, id, cur, mode).await?;
    }
    let mut tx = state.db.begin().await?;
    let n = sqlx::query(
        "UPDATE accounts SET name = COALESCE($3, name),
            matched_on = CASE WHEN $4 <> opening_balance_minor THEN NULL ELSE matched_on END,
            opening_balance_minor = COALESCE($4, opening_balance_minor),
            archived = COALESCE($5, archived),
            credit_limit_minor = COALESCE($6, credit_limit_minor),
            due_day = CASE WHEN $7 THEN $8 ELSE due_day END,
            low_balance_minor = CASE WHEN $9 THEN $10 ELSE low_balance_minor END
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
    .bind(req.due_day.is_some())
    .bind(req.due_day.flatten())
    .bind(req.low_balance_minor.is_some())
    .bind(req.low_balance_minor.flatten())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    if to != kind {
        // A card's own bills say what it owes, whatever was typed.
        crate::balances::settle(&mut tx, id).await?;
    }
    tx.commit().await?;
    let acc = fetch_accounts(&state, user.id, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    Ok(Json(acc))
}

/// Removes an account that nothing uses. Entries that were deleted before go with it.
pub(crate) async fn delete_empty(conn: &mut sqlx::PgConnection, id: Uuid) -> AppResult<()> {
    let (entries, rules, imports): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM transactions WHERE account_id = $1 AND deleted_at IS NULL),
                (SELECT count(*) FROM recurring_rules WHERE account_id = $1 OR to_account_id = $1),
                (SELECT count(*) FROM import_batches WHERE account_id = $1 AND status = 'committed')",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    let uses = [
        (entries, "transaction", "transactions"),
        (rules, "repeating item", "repeating items"),
        (imports, "imported statement", "imported statements"),
    ];
    let left: Vec<String> = uses
        .iter()
        .filter(|u| u.0 > 0)
        .map(|(n, one, many)| format!("{n} {}", if *n == 1 { one } else { many }))
        .collect();
    if !left.is_empty() {
        return Err(AppError::Conflict(format!(
            "This account still has {}. Move or delete them first, or archive the account to keep its history.",
            left.join(" and ")
        )));
    }
    for q in [
        "DELETE FROM import_batches WHERE account_id = $1",
        "DELETE FROM transactions WHERE account_id = $1",
        "DELETE FROM accounts WHERE id = $1",
    ] {
        sqlx::query(q).bind(id).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Deletes an account that was a mistake.
async fn delete_account(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let owner: Option<bool> = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM loans WHERE account_id = a.id) OR EXISTS (SELECT 1 FROM investment_plans WHERE account_id = a.id)
         FROM accounts a WHERE a.id = $1 AND a.user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?;
    if owner.ok_or(AppError::NotFound)? {
        return Err(AppError::Conflict(
            "This account belongs to a loan or an investment plan. Delete it on the Loans or Investments screen instead.".into(),
        ));
    }
    delete_empty(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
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
    /// Omit to keep, null for the top level.
    #[serde(default, deserialize_with = "crate::recurring::double_opt")]
    parent_id: Option<Option<Uuid>>,
    /// Only while nothing uses it: a spending category can't hold income.
    kind: Option<String>,
}

async fn update_category(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateCategory>,
) -> AppResult<Json<Category>> {
    let mut tx = state.db.begin().await?;
    let (was_parent, was_kind): (Option<Uuid>, String) = sqlx::query_as(
        "SELECT parent_id, kind FROM categories WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let kind = req.kind.unwrap_or_else(|| was_kind.clone());
    if kind != "income" && kind != "expense" {
        return Err(AppError::BadRequest(
            "kind must be income or expense".into(),
        ));
    }
    let changed = kind != was_kind;
    // One of another kind can't stay under its old parent.
    let parent = match req.parent_id {
        Some(p) => p,
        None if changed => None,
        None => was_parent,
    };
    let children: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM categories WHERE parent_id = $1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if children && (parent.is_some() || changed) {
        return Err(AppError::Conflict(
            "This category has subcategories. Move or delete them first, then change where it belongs.".into(),
        ));
    }
    if changed {
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM transactions WHERE category_id = $1 AND deleted_at IS NULL)
                 OR EXISTS (SELECT 1 FROM transaction_splits WHERE category_id = $1)
                 OR EXISTS (SELECT 1 FROM recurring_rules WHERE category_id = $1 AND status <> 'ended')
                 OR EXISTS (SELECT 1 FROM budgets WHERE category_id = $1)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if used {
            return Err(AppError::Conflict(
                "Transactions, a budget or a recurring item use this category, so it can't switch between income and expense. Give them another category first.".into(),
            ));
        }
    }
    if let Some(pid) = parent.filter(|_| parent != was_parent) {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND id <> $4 AND user_id = $2 AND kind = $3 AND parent_id IS NULL)",
        )
        .bind(pid)
        .bind(user.id)
        .bind(&kind)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !ok {
            return Err(AppError::BadRequest("invalid parent category".into()));
        }
    }
    let cat = sqlx::query_as::<_, Category>(
        "UPDATE categories SET name = COALESCE($2, name), icon = COALESCE($3, icon), color = COALESCE($4, color),
            parent_id = $5, kind = $6 WHERE id = $1 RETURNING id, parent_id, name, kind, icon, color",
    )
    .bind(id)
    .bind(req.name.map(|s| s.trim().chars().take(100).collect::<String>()).filter(|s| !s.is_empty()))
    .bind(req.icon)
    .bind(req.color)
    .bind(parent)
    .bind(&kind)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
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
        .route(
            "/accounts/{id}",
            patch(update_account).delete(delete_account),
        )
        .route("/accounts/{id}/reconcile", axum::routing::post(reconcile))
        .route("/categories", get(list_categories).post(create_category))
        .route(
            "/categories/{id}",
            patch(update_category).delete(delete_category),
        )
        .route("/tags", get(list_tags))
}
