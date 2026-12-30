use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    AppState,
};

#[derive(Deserialize, Clone)]
pub struct SplitIn {
    pub category_id: Uuid,
    pub amount_minor: i64,
}

#[derive(Deserialize)]
pub struct NewTxn {
    pub kind: String,
    pub amount_minor: i64,
    pub account_id: Uuid,
    pub to_account_id: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub occurred_on: NaiveDate,
    pub payee: Option<String>,
    pub note: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Divide an income or expense across several categories (2 to 10 parts that add up to the amount).
    #[serde(default)]
    pub splits: Vec<SplitIn>,
    #[serde(skip)]
    pub recurring_rule_id: Option<Uuid>,
    #[serde(skip)]
    pub idempotency_key: Option<String>,
}

fn clean(s: &Option<String>, max: usize) -> AppResult<Option<String>> {
    if s.as_deref().is_some_and(|v| v.contains('\0')) {
        return Err(AppError::BadRequest(
            "text contains an invalid character".into(),
        ));
    }
    match s.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) if v.chars().count() > max => {
            Err(AppError::BadRequest(format!("text too long (max {max})")))
        }
        Some(v) => Ok(Some(v.to_string())),
        None => Ok(None),
    }
}

pub(crate) fn normalize_tags(tags: &[String]) -> AppResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim().trim_start_matches('#').to_lowercase();
        if t.is_empty() {
            continue;
        }
        if t.chars().count() > 40 {
            return Err(AppError::BadRequest("tag too long".into()));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > 10 {
        return Err(AppError::BadRequest("at most 10 tags".into()));
    }
    Ok(out)
}

/// Returns the currency of an account owned by the user, or errors.
async fn account_currency(
    conn: &mut PgConnection,
    user_id: Uuid,
    account_id: Uuid,
    allow_archived: bool,
) -> AppResult<String> {
    let row: Option<(String, bool)> =
        sqlx::query_as("SELECT currency, archived FROM accounts WHERE id = $1 AND user_id = $2")
            .bind(account_id)
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?;
    match row {
        None => Err(AppError::BadRequest("account not found".into())),
        Some((_, true)) if !allow_archived => {
            Err(AppError::BadRequest("account is archived".into()))
        }
        Some((c, _)) => Ok(c),
    }
}

/// The kind of category an entry takes. Money credited to a card is a refund, so it goes under the spending it undoes.
async fn category_kind<'a>(
    conn: &mut PgConnection,
    account_id: Uuid,
    kind: &'a str,
) -> AppResult<&'a str> {
    if kind != "income" {
        return Ok(kind);
    }
    let on_card: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE id = $1 AND type = 'credit_card')",
    )
    .bind(account_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(if on_card { "expense" } else { kind })
}

async fn check_category(
    conn: &mut PgConnection,
    user_id: Uuid,
    category_id: Uuid,
    account_id: Uuid,
    kind: &str,
) -> AppResult<()> {
    let side = category_kind(conn, account_id, kind).await?;
    // Money back in a bank account can go under the spending it undoes, instead of being income.
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND user_id = $2 AND (kind = $3 OR $4))",
    )
    .bind(category_id)
    .bind(user_id)
    .bind(side)
    .bind(kind == "income" && side == "income")
    .fetch_one(&mut *conn)
    .await?;
    if ok {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!(
            "category must be an existing {kind} category"
        )))
    }
}

async fn set_tags(
    conn: &mut PgConnection,
    user_id: Uuid,
    txn_id: Uuid,
    tags: &[String],
) -> AppResult<()> {
    sqlx::query("DELETE FROM transaction_tags WHERE transaction_id = $1")
        .bind(txn_id)
        .execute(&mut *conn)
        .await?;
    for t in tags {
        let tag_id: Uuid = sqlx::query_scalar(
            "INSERT INTO tags (user_id, name) VALUES ($1,$2)
             ON CONFLICT (user_id, name) DO UPDATE SET name = EXCLUDED.name RETURNING id",
        )
        .bind(user_id)
        .bind(t)
        .fetch_one(&mut *conn)
        .await?;
        sqlx::query("INSERT INTO transaction_tags (transaction_id, tag_id) VALUES ($1,$2) ON CONFLICT DO NOTHING")
            .bind(txn_id)
            .bind(tag_id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

pub(crate) async fn record_history(
    conn: &mut PgConnection,
    txn_id: Uuid,
    action: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO transaction_history (transaction_id, user_id, action, snapshot)
         SELECT id, user_id, $2, to_jsonb(t) FROM transactions t WHERE id = $1",
    )
    .bind(txn_id)
    .bind(action)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// True for an entry (`t` is its alias) that stands on its own, not only as the other half of a transfer: it is on its
/// own account's statement, or it was income or spending before. Taking the transfer apart must not remove it.
pub(crate) fn own_life(t: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM import_batches ob WHERE ob.id = {t}.import_batch_id AND ob.account_id = {t}.account_id AND ob.status = 'committed')
          OR EXISTS (SELECT 1 FROM import_rows ir JOIN import_batches ob ON ob.id = ir.batch_id
                     WHERE ir.matched_txn_id = {t}.id AND ob.account_id = {t}.account_id AND ob.status = 'committed')
          OR EXISTS (SELECT 1 FROM import_rows ir JOIN import_batches ob ON ob.id = ir.batch_id
                     WHERE ir.linked_txn_id = {t}.id AND ob.status = 'committed')
          OR EXISTS (SELECT 1 FROM transaction_history oh WHERE oh.transaction_id = {t}.id AND oh.snapshot->>'kind' <> 'transfer'))"
    )
}

/// The category a transfer half had while it was income or spending, if it still exists.
fn category_before(t: &str) -> String {
    format!(
        "(SELECT bc.id FROM categories bc WHERE bc.user_id = {t}.user_id AND bc.id = COALESCE(
            (SELECT (oh.snapshot->>'category_id')::uuid FROM transaction_history oh WHERE oh.transaction_id = {t}.id
              AND oh.snapshot->>'kind' = CASE {t}.transfer_dir WHEN 'in' THEN 'income' ELSE 'expense' END ORDER BY oh.id DESC LIMIT 1),
            (SELECT ir.linked_prev_category_id FROM import_rows ir WHERE ir.linked_txn_id = {t}.id LIMIT 1)))"
    )
}

/// Notes what an entry looked like before it becomes half of a transfer. Imported entries have no history until then.
pub(crate) async fn keep_before(conn: &mut PgConnection, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO transaction_history (transaction_id, user_id, action, changed_at, snapshot)
         SELECT t.id, t.user_id, 'create', t.created_at, to_jsonb(t) FROM transactions t
         WHERE t.id = $1 AND t.kind <> 'transfer' AND NOT EXISTS (SELECT 1 FROM transaction_history h WHERE h.transaction_id = t.id)",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Half of a transfer goes back to being income or spending. Its account and direction stay, so no balance changes.
pub(crate) async fn restore_half(conn: &mut PgConnection, id: Uuid) -> AppResult<()> {
    sqlx::query(&format!(
        "UPDATE transactions t SET kind = CASE t.transfer_dir WHEN 'in' THEN 'income' ELSE 'expense' END, category_id = {},
            transfer_pair_id = NULL, transfer_dir = NULL, updated_at = now() WHERE t.id = $1 AND t.transfer_pair_id IS NOT NULL",
        category_before("t")
    ))
    .bind(id)
    .execute(&mut *conn)
    .await?;
    record_history(conn, id, "update").await
}

/// The destination of a transfer, checked.
async fn transfer_to(
    conn: &mut PgConnection,
    user_id: Uuid,
    req: &NewTxn,
    currency: &str,
) -> AppResult<Uuid> {
    let to = req
        .to_account_id
        .ok_or_else(|| AppError::BadRequest("transfer needs a destination account".into()))?;
    if to == req.account_id {
        return Err(AppError::BadRequest(
            "source and destination must differ".into(),
        ));
    }
    if req.category_id.is_some() {
        return Err(AppError::BadRequest(
            "transfers cannot have a category".into(),
        ));
    }
    if account_currency(conn, user_id, to, true).await? != currency {
        return Err(AppError::BadRequest(
            "Transfers between accounts in different currencies aren't supported yet. Record it as an expense on one account and income on the other".into(),
        ));
    }
    Ok(to)
}

/// Gives a transfer its other half on `account`. It may already exist as a plain entry (a card bill paid is an expense
/// on the bank statement and a credit on the card's), which is used rather than counting the same money twice.
pub(crate) async fn add_half(
    conn: &mut PgConnection,
    (user_id, pair): (Uuid, Uuid),
    (account, dir): (Uuid, &str),
    req: &NewTxn,
    currency: &str,
) -> AppResult<Uuid> {
    let there: Option<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM transactions t
         WHERE t.user_id = $1 AND t.account_id = $2 AND t.kind = $3 AND t.amount_minor = $4
           AND t.deleted_at IS NULL AND t.occurred_on BETWEEN $5::date - 3 AND $5::date + 3
         ORDER BY abs(t.occurred_on - $5::date), t.created_at LIMIT 1 FOR UPDATE",
    )
    .bind(user_id)
    .bind(account)
    .bind(if dir == "in" { "income" } else { "expense" })
    .bind(req.amount_minor)
    .bind(req.occurred_on)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(id) = there {
        keep_before(conn, id).await?;
        sqlx::query(
            "UPDATE transactions SET category_id = NULL, kind = 'transfer', transfer_pair_id = $2, transfer_dir = $3, updated_at = now()
             WHERE id = $1",
        )
        .bind(id)
        .bind(pair)
        .bind(dir)
        .execute(&mut *conn)
        .await?;
        sqlx::query("DELETE FROM transaction_splits WHERE transaction_id = $1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        record_history(conn, id, "update").await?;
        return Ok(id);
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO transactions (user_id, account_id, kind, amount_minor, currency, occurred_on, payee, note, transfer_pair_id, transfer_dir)
         VALUES ($1,$2,'transfer',$3,$4,$5,$6,$7,$8,$9) RETURNING id",
    )
    .bind(user_id)
    .bind(account)
    .bind(req.amount_minor)
    .bind(currency)
    .bind(req.occurred_on)
    .bind(clean(&req.payee, 200)?)
    .bind(clean(&req.note, 1000)?)
    .bind(pair)
    .bind(dir)
    .fetch_one(&mut *conn)
    .await?;
    record_history(conn, id, "create").await?;
    Ok(id)
}

fn validate_common(n: &NewTxn) -> AppResult<()> {
    if !["income", "expense", "transfer"].contains(&n.kind.as_str()) {
        return Err(AppError::BadRequest(
            "kind must be income, expense or transfer".into(),
        ));
    }
    if n.amount_minor <= 0 {
        return Err(AppError::BadRequest(
            "amount must be greater than zero".into(),
        ));
    }
    if n.amount_minor > 100_000_000_000_000 {
        return Err(AppError::BadRequest("amount is too large".into()));
    }
    if !n.splits.is_empty() {
        if n.kind == "transfer" {
            return Err(AppError::BadRequest(
                "transfers can't be split across categories".into(),
            ));
        }
        if n.splits.len() < 2 || n.splits.len() > 10 {
            return Err(AppError::BadRequest("a split needs 2 to 10 parts".into()));
        }
        if n.splits.iter().any(|s| s.amount_minor <= 0) {
            return Err(AppError::BadRequest(
                "every part of a split must be more than zero".into(),
            ));
        }
        let sum: i64 = n.splits.iter().map(|s| s.amount_minor).sum();
        if sum != n.amount_minor {
            return Err(AppError::BadRequest(
                "the parts of a split must add up to the full amount".into(),
            ));
        }
    }
    Ok(())
}

/// Replaces the splits of a transaction (an empty list clears them). The row's own category becomes the
/// biggest part's, so category pickers and old clients still show something sensible.
async fn save_splits(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
    n: &NewTxn,
) -> AppResult<()> {
    sqlx::query("DELETE FROM transaction_splits WHERE transaction_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    if n.splits.is_empty() {
        return Ok(());
    }
    for s in &n.splits {
        check_category(conn, user_id, s.category_id, n.account_id, &n.kind).await?;
        sqlx::query("INSERT INTO transaction_splits (transaction_id, category_id, amount_minor) VALUES ($1,$2,$3)")
            .bind(id)
            .bind(s.category_id)
            .bind(s.amount_minor)
            .execute(&mut *conn)
            .await?;
    }
    let main = n
        .splits
        .iter()
        .max_by_key(|s| s.amount_minor)
        .map(|s| s.category_id);
    sqlx::query("UPDATE transactions SET category_id = $2 WHERE id = $1")
        .bind(id)
        .bind(main)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Creates a transaction (two linked rows for a transfer). Returns the primary row id.
pub async fn create_txn(conn: &mut PgConnection, user_id: Uuid, n: &NewTxn) -> AppResult<Uuid> {
    validate_common(n)?;
    if let Some(key) = &n.idempotency_key {
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM transactions WHERE user_id = $1 AND idempotency_key = $2",
        )
        .bind(user_id)
        .bind(key)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = existing {
            return Ok(id);
        }
    }
    let payee = clean(&n.payee, 200)?;
    let note = clean(&n.note, 1000)?;
    let tags = normalize_tags(&n.tags)?;
    let currency =
        account_currency(conn, user_id, n.account_id, n.recurring_rule_id.is_some()).await?;

    if n.kind == "transfer" {
        let to = n
            .to_account_id
            .ok_or_else(|| AppError::BadRequest("transfer needs a destination account".into()))?;
        if to == n.account_id {
            return Err(AppError::BadRequest(
                "source and destination must differ".into(),
            ));
        }
        if n.category_id.is_some() {
            return Err(AppError::BadRequest(
                "transfers cannot have a category".into(),
            ));
        }
        let to_currency =
            account_currency(conn, user_id, to, n.recurring_rule_id.is_some()).await?;
        if to_currency != currency {
            return Err(AppError::BadRequest(
                "Transfers between accounts in different currencies aren't supported yet. Record it as an expense on one account and income on the other".into(),
            ));
        }
        let pair = Uuid::new_v4();
        let mut primary = Uuid::nil();
        for (acct, dir) in [(n.account_id, "out"), (to, "in")] {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO transactions (user_id, account_id, kind, amount_minor, currency, occurred_on, payee, note,
                    transfer_pair_id, transfer_dir, recurring_rule_id, idempotency_key)
                 VALUES ($1,$2,'transfer',$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id",
            )
            .bind(user_id)
            .bind(acct)
            .bind(n.amount_minor)
            .bind(&currency)
            .bind(n.occurred_on)
            .bind(&payee)
            .bind(&note)
            .bind(pair)
            .bind(dir)
            .bind(n.recurring_rule_id)
            .bind(if dir == "out" { n.idempotency_key.clone() } else { None })
            .fetch_one(&mut *conn)
            .await?;
            record_history(conn, id, "create").await?;
            if dir == "out" {
                primary = id;
                set_tags(conn, user_id, id, &tags).await?;
            }
        }
        return Ok(primary);
    }

    if n.to_account_id.is_some() {
        return Err(AppError::BadRequest(
            "destination account is only for transfers".into(),
        ));
    }
    let mut category_id = n.category_id;
    if let Some(cid) = category_id {
        let checked = check_category(conn, user_id, cid, n.account_id, &n.kind).await;
        if checked.is_err() && n.recurring_rule_id.is_some() {
            // A rule set up before its account's kind of category changed still posts, uncategorized.
            category_id = None;
        } else {
            checked?;
        }
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO transactions (user_id, account_id, category_id, kind, amount_minor, currency, occurred_on, payee, note,
            recurring_rule_id, idempotency_key)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) RETURNING id",
    )
    .bind(user_id)
    .bind(n.account_id)
    .bind(category_id)
    .bind(&n.kind)
    .bind(n.amount_minor)
    .bind(&currency)
    .bind(n.occurred_on)
    .bind(&payee)
    .bind(&note)
    .bind(n.recurring_rule_id)
    .bind(&n.idempotency_key)
    .fetch_one(&mut *conn)
    .await?;
    save_splits(conn, user_id, id, n).await?;
    set_tags(conn, user_id, id, &tags).await?;
    record_history(conn, id, "create").await?;
    Ok(id)
}

#[derive(Serialize, FromRow)]
pub struct TxnRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub account_name: String,
    pub category_id: Option<Uuid>,
    pub category_name: Option<String>,
    pub kind: String,
    pub amount_minor: i64,
    pub currency: String,
    pub occurred_on: NaiveDate,
    pub payee: Option<String>,
    pub note: Option<String>,
    pub transfer_pair_id: Option<Uuid>,
    pub transfer_dir: Option<String>,
    pub counterpart_account_id: Option<Uuid>,
    pub counterpart_account_name: Option<String>,
    pub recurring_rule_id: Option<Uuid>,
    /// The repeating item it is a payment of: `subscription`, `investment` or `regular`, and its name.
    pub recurring_type: Option<String>,
    pub recurring_name: Option<String>,
    pub tags: Vec<String>,
    /// The parts of a split transaction (parallel lists; empty when it isn't split).
    pub split_category_ids: Vec<Uuid>,
    pub split_category_names: Vec<String>,
    pub split_amounts: Vec<i64>,
    /// Money credited to a credit card: `refund` (reduces spending) or `payment` (a bill payment not linked to the
    /// account it came from, counted in neither income nor spending).
    pub card_credit: Option<String>,
    /// For a transfer: the account and category of the half that is an entry of its own (from a statement, or income or
    /// spending before). Turning the transfer back into one returns to these.
    pub own_account_id: Option<Uuid>,
    pub own_category_id: Option<Uuid>,
    /// Added for a past date, with nothing to confirm it, so the account's balance leaves it out.
    pub uncounted: bool,
}

pub static TXN_SELECT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let (mine, theirs) = (own_life("t"), own_life("cp"));
    let (my_cat, their_cat) = (category_before("t"), category_before("cp"));
    format!("SELECT t.id, t.account_id, a.name AS account_name, t.category_id, c.name AS category_name,
        t.kind, t.amount_minor, t.currency, t.occurred_on, t.payee, t.note, t.transfer_pair_id, t.transfer_dir,
        cp.account_id AS counterpart_account_id, ca.name AS counterpart_account_name, t.recurring_rule_id,
        CASE WHEN t.recurring_rule_id IS NULL THEN NULL WHEN EXISTS (SELECT 1 FROM subscriptions s WHERE s.rule_id = t.recurring_rule_id) THEN 'subscription'
             WHEN EXISTS (SELECT 1 FROM investment_plans ip WHERE ip.rule_id = t.recurring_rule_id) THEN 'investment'
             WHEN EXISTS (SELECT 1 FROM loans ln WHERE ln.rule_id = t.recurring_rule_id) THEN 'loan' ELSE 'regular' END AS recurring_type,
        COALESCE((SELECT s.service_name FROM subscriptions s WHERE s.rule_id = t.recurring_rule_id LIMIT 1),
                 (SELECT ip.name FROM investment_plans ip WHERE ip.rule_id = t.recurring_rule_id LIMIT 1),
                 (SELECT r.payee FROM recurring_rules r WHERE r.id = t.recurring_rule_id)) AS recurring_name,
        COALESCE((SELECT array_agg(g.name ORDER BY g.name) FROM transaction_tags tt JOIN tags g ON g.id = tt.tag_id
                  WHERE tt.transaction_id = t.id), '{{}}') AS tags,
        COALESCE((SELECT array_agg(s.category_id ORDER BY s.amount_minor DESC, s.id) FROM transaction_splits s WHERE s.transaction_id = t.id), '{{}}') AS split_category_ids,
        COALESCE((SELECT array_agg(sc.name ORDER BY s.amount_minor DESC, s.id) FROM transaction_splits s JOIN categories sc ON sc.id = s.category_id WHERE s.transaction_id = t.id), '{{}}') AS split_category_names,
        COALESCE((SELECT array_agg(s.amount_minor ORDER BY s.amount_minor DESC, s.id) FROM transaction_splits s WHERE s.transaction_id = t.id), '{{}}') AS split_amounts,
        (SELECT f.card_credit FROM txn_flow f WHERE f.id = t.id) AS card_credit,
        CASE WHEN t.kind <> 'transfer' THEN NULL WHEN {mine} THEN t.account_id WHEN {theirs} THEN cp.account_id END AS own_account_id,
        CASE WHEN t.kind <> 'transfer' THEN NULL WHEN {mine} THEN {my_cat} WHEN {theirs} THEN {their_cat} END AS own_category_id,
        COALESCE(t.uncounted, FALSE) AS uncounted
     FROM transactions t
     JOIN accounts a ON a.id = t.account_id
     LEFT JOIN categories c ON c.id = t.category_id
     LEFT JOIN transactions cp ON cp.transfer_pair_id = t.transfer_pair_id AND cp.id <> t.id AND cp.deleted_at IS NULL
     LEFT JOIN accounts ca ON ca.id = cp.account_id")
});

#[derive(Deserialize, Default)]
pub struct ListQuery {
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    account_id: Option<Uuid>,
    /// Category ids with commas between them. "none" stands for income and spending without one.
    category_id: Option<String>,
    kind: Option<String>,
    tag: Option<String>,
    /// The payments of one repeating item.
    rule_id: Option<Uuid>,
    /// Only entries the balance leaves out, or only those it includes.
    uncounted: Option<bool>,
    min_amount: Option<i64>,
    max_amount: Option<i64>,
    /// The same limits as people write them ("649.50"): in the account's currency when one is chosen, otherwise by what
    /// each entry is worth in the base currency.
    amount_from: Option<String>,
    amount_to: Option<String>,
    q: Option<String>,
    /// `newest` (default), `oldest`, `largest` or `smallest`.
    sort: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(Serialize)]
struct ListResp {
    items: Vec<TxnRow>,
    next_cursor: Option<String>,
}

/// Income and spending without a category, as reports count it: transfers and card bill payments need none, and a split
/// has one for each part.
const NO_CATEGORY: &str =
    "SELECT f.id FROM txn_cat f WHERE f.kind IN ('income','expense') AND f.category_id IS NULL AND f.deleted_at IS NULL";

async fn uncategorized(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    let count: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM transactions t WHERE t.user_id = $1 AND t.id IN ({NO_CATEGORY} AND f.user_id = $1)"
    ))
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(serde_json::json!({ "count": count })))
}

/// The categories a list is limited to: their ids, and whether entries without one are among them.
fn wanted_categories(q: &ListQuery) -> AppResult<Option<(Vec<Uuid>, bool)>> {
    let Some(text) = q.category_id.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let (mut ids, mut none) = (Vec::new(), false);
    for part in text.split(',') {
        if part == "none" {
            none = true;
        } else {
            ids.push(
                part.parse()
                    .map_err(|_| AppError::BadRequest("that category isn't valid".into()))?,
            );
        }
    }
    Ok(Some((ids, none)))
}

/// Limits `f` (a row of txn_cat, so each part of a split counts by itself) to those categories and their sub-categories.
fn push_categories(qb: &mut QueryBuilder<'_, Postgres>, (ids, none): &(Vec<Uuid>, bool)) {
    qb.push("(f.category_id = ANY(")
        .push_bind(ids.clone())
        .push(") OR f.category_id IN (SELECT id FROM categories WHERE parent_id = ANY(")
        .push_bind(ids.clone())
        .push("))");
    if *none {
        qb.push(" OR (f.category_id IS NULL AND f.kind IN ('income','expense'))");
    }
    qb.push(")");
}

/// An amount as people write it, checked so the database can read it.
fn plain_amount(s: &str) -> AppResult<String> {
    let s = s.trim();
    let digits = s.chars().filter(char::is_ascii_digit).count();
    let dots = s.chars().filter(|c| *c == '.').count();
    if digits == 0 || digits > 18 || dots > 1 || digits + dots != s.chars().count() {
        return Err(AppError::BadRequest(
            "amounts to filter by must be plain numbers, for example 649.50".into(),
        ));
    }
    Ok(s.to_string())
}

/// The WHERE clause for everything `q` asks for, over `transactions t`. The list, its totals and its export share it, so
/// they always describe the same entries. `each_half` keeps both sides of a transfer when no account is chosen.
pub(crate) fn push_filter(
    qb: &mut QueryBuilder<'_, Postgres>,
    user_id: Uuid,
    q: &ListQuery,
    each_half: bool,
) -> AppResult<()> {
    qb.push(" WHERE t.user_id = ")
        .push_bind(user_id)
        .push(" AND t.deleted_at IS NULL");
    if let Some(a) = q.account_id {
        qb.push(" AND t.account_id = ").push_bind(a);
    } else if !each_half {
        // Without an account filter show each transfer once (the outgoing leg).
        qb.push(" AND (t.transfer_dir IS NULL OR t.transfer_dir = 'out')");
    }
    if let Some(d) = q.from {
        qb.push(" AND t.occurred_on >= ").push_bind(d);
    }
    if let Some(d) = q.to {
        qb.push(" AND t.occurred_on <= ").push_bind(d);
    }
    if let Some(c) = wanted_categories(q)? {
        qb.push(
            " AND t.id IN (SELECT f.id FROM txn_cat f WHERE f.deleted_at IS NULL AND f.user_id = ",
        )
        .push_bind(user_id)
        .push(" AND ");
        push_categories(qb, &c);
        qb.push(")");
    }
    if let Some(k) = &q.kind {
        // The kind as reports count it, so a total and the list behind it agree: refunds on a card are part of spending.
        qb.push(" AND t.id IN (SELECT f.id FROM txn_flow f WHERE f.user_id = ")
            .push_bind(user_id)
            .push(" AND f.kind = ")
            .push_bind(k.clone())
            .push(")");
    }
    if let Some(tag) = &q.tag {
        qb.push(
            " AND EXISTS (SELECT 1 FROM transaction_tags tt JOIN tags g ON g.id = tt.tag_id WHERE tt.transaction_id = t.id AND g.name = ",
        )
        .push_bind(tag.trim().trim_start_matches('#').to_lowercase())
        .push(")");
    }
    if let Some(r) = q.rule_id {
        qb.push(" AND t.recurring_rule_id = ").push_bind(r);
    }
    if let Some(u) = q.uncounted {
        qb.push(" AND COALESCE(t.uncounted, FALSE) = ").push_bind(u);
    }
    if let Some(m) = q.min_amount {
        qb.push(" AND t.amount_minor >= ").push_bind(m);
    }
    if let Some(m) = q.max_amount {
        qb.push(" AND t.amount_minor <= ").push_bind(m);
    }
    for (limit, op) in [(&q.amount_from, ">="), (&q.amount_to, "<=")] {
        if let Some(v) = limit.as_deref().filter(|s| !s.is_empty()) {
            let (worth, currency) = if q.account_id.is_some() {
                ("t.amount_minor", "t.currency")
            } else {
                (
                    "convert_minor(t.amount_minor, t.currency, (SELECT base_currency FROM users WHERE id = t.user_id))",
                    "(SELECT base_currency FROM users WHERE id = t.user_id)",
                )
            };
            qb.push(format!(" AND {worth} {op} "))
                .push_bind(plain_amount(v)?)
                .push(format!("::numeric * power(10::numeric, (SELECT cu.minor_digits::numeric FROM currencies cu WHERE cu.code = {currency}))"));
        }
    }
    if let Some(text) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let escaped = text
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pat = format!("%{escaped}%");
        qb.push(" AND (t.payee ILIKE ")
            .push_bind(pat.clone())
            .push(" OR t.note ILIKE ")
            .push_bind(pat)
            .push(")");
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

async fn list(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<ListResp>> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let (by_amount, up) = match q.sort.as_deref().unwrap_or("newest") {
        "newest" => (false, false),
        "oldest" => (false, true),
        "largest" => (true, false),
        "smallest" => (true, true),
        _ => {
            return Err(AppError::BadRequest(
                "sort must be newest, oldest, largest or smallest".into(),
            ))
        }
    };
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(TXN_SELECT.as_str());
    push_filter(&mut qb, user.id, &q, false)?;
    let bad = || AppError::BadRequest("bad cursor".into());
    let (cmp, dir) = if up { (">", "ASC") } else { ("<", "DESC") };
    if by_amount {
        // Amounts in several currencies are compared by what they are worth. The cursor is the last entry's id.
        let base = base_currency(&state, user.id).await?;
        let worth = |qb: &mut QueryBuilder<Postgres>, t: &str| {
            qb.push(format!(
                "COALESCE(convert_minor({t}.amount_minor, {t}.currency, "
            ))
            .push_bind(base.clone())
            .push("), 0)");
        };
        if let Some(cur) = &q.cursor {
            let id: Uuid = cur.parse().map_err(|_| bad())?;
            qb.push(" AND (");
            worth(&mut qb, "t");
            qb.push(format!(", t.id) {cmp} (SELECT "));
            worth(&mut qb, "x");
            qb.push(", x.id FROM transactions x WHERE x.id = ")
                .push_bind(id)
                .push(" AND x.user_id = ")
                .push_bind(user.id)
                .push(")");
        }
        qb.push(" ORDER BY ");
        worth(&mut qb, "t");
        qb.push(format!(" {dir}, t.id {dir} LIMIT "));
    } else {
        if let Some(cur) = &q.cursor {
            let (d, id) = cur.split_once('|').ok_or_else(bad)?;
            let d: NaiveDate = d.parse().map_err(|_| bad())?;
            let id: Uuid = id.parse().map_err(|_| bad())?;
            qb.push(format!(" AND (t.occurred_on, t.id) {cmp} ("))
                .push_bind(d)
                .push(", ")
                .push_bind(id)
                .push(")");
        }
        qb.push(format!(" ORDER BY t.occurred_on {dir}, t.id {dir} LIMIT "));
    }
    qb.push_bind(limit + 1);
    let mut rows: Vec<TxnRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let next_cursor = if rows.len() as i64 > limit {
        rows.truncate(limit as usize);
        rows.last().map(|r| {
            if by_amount {
                r.id.to_string()
            } else {
                format!("{}|{}", r.occurred_on, r.id)
            }
        })
    } else {
        None
    };
    Ok(Json(ListResp {
        items: rows,
        next_cursor,
    }))
}

#[derive(Serialize, FromRow)]
struct Totals {
    count: i64,
    /// The currency of the account or repeating item the list is about, otherwise the base currency, as in reports.
    currency: String,
    income_minor: i64,
    /// Refunds on cards are taken off, as in every report.
    expense_minor: i64,
    moved_in_minor: i64,
    moved_out_minor: i64,
    /// Entries left out of the sums because no exchange rate is stored for their currency.
    unconverted: i64,
}

/// What the whole filtered list adds up to, not only the rows loaded so far. With a category filter, only the parts of a
/// split that belong to it count, so the sum is the one the report showed.
async fn totals(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<Totals>> {
    let base = base_currency(&state, user.id).await?;
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "WITH x AS (SELECT t.id, f.kind, f.amount_minor, f.currency, COALESCE(t.transfer_dir, 'in') AS dir
         FROM transactions t JOIN txn_cat f ON f.id = t.id",
    );
    push_filter(&mut qb, user.id, &q, false)?;
    if let Some(c) = wanted_categories(&q)? {
        qb.push(" AND ");
        push_categories(&mut qb, &c);
    }
    let one = q.account_id.is_some() || q.rule_id.is_some();
    qb.push("), c AS (SELECT CASE WHEN count(DISTINCT currency) = 1 AND ")
        .push_bind(one)
        .push(" THEN min(currency) ELSE ")
        .push_bind(base)
        .push(
            " END AS cur FROM x),
         y AS (SELECT x.*, convert_minor(x.amount_minor, x.currency, c.cur) AS worth FROM x, c)
         SELECT count(DISTINCT id) AS count, (SELECT cur FROM c) AS currency,
            COALESCE(sum(worth) FILTER (WHERE kind = 'income'), 0)::bigint AS income_minor,
            COALESCE(sum(worth) FILTER (WHERE kind = 'expense'), 0)::bigint AS expense_minor,
            COALESCE(sum(worth) FILTER (WHERE kind = 'transfer' AND dir = 'in'), 0)::bigint AS moved_in_minor,
            COALESCE(sum(worth) FILTER (WHERE kind = 'transfer' AND dir = 'out'), 0)::bigint AS moved_out_minor,
            count(DISTINCT id) FILTER (WHERE worth IS NULL) AS unconverted
         FROM y",
        );
    Ok(Json(qb.build_query_as().fetch_one(&state.db).await?))
}

async fn get_one(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<TxnRow>> {
    let mut conn = state.db.acquire().await?;
    Ok(Json(fetch_one(&mut conn, user.id, id).await?))
}

async fn fetch_one(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> AppResult<TxnRow> {
    let sql = format!(
        "{} WHERE t.id = $1 AND t.user_id = $2 AND t.deleted_at IS NULL",
        *TXN_SELECT
    );
    Ok(sqlx::query_as::<_, TxnRow>(&sql)
        .bind(id)
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?)
}

async fn create(
    State(state): State<AppState>,
    user: AuthUser,
    headers: axum::http::HeaderMap,
    Json(mut req): Json<NewTxn>,
) -> AppResult<Json<TxnRow>> {
    req.idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 100)
        .map(str::to_string);
    let mut tx = state.db.begin().await?;
    let id = create_txn(&mut tx, user.id, &req).await?;
    let row = fetch_one(&mut tx, user.id, id).await?;
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(row))
}

async fn update(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<NewTxn>,
) -> AppResult<Json<TxnRow>> {
    validate_common(&req)?;
    let payee = clean(&req.payee, 200)?;
    let note = clean(&req.note, 1000)?;
    let tags = normalize_tags(&req.tags)?;
    let mut tx = state.db.begin().await?;

    let cur: (String, Option<Uuid>, Uuid) = sqlx::query_as(
        "SELECT kind, transfer_pair_id, account_id FROM transactions
         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    let (cur_kind, pair, cur_account) = cur;
    let currency = account_currency(&mut tx, user.id, req.account_id, true).await?;

    // A plain entry becomes a transfer: it keeps its place on its own account as one half, and gets the other half.
    if cur_kind != "transfer" && req.kind == "transfer" {
        let to = transfer_to(&mut tx, user.id, &req, &currency).await?;
        let money_in = cur_account == to || (cur_account != req.account_id && cur_kind == "income");
        let (mine, my_dir, theirs, their_dir) = if money_in {
            (to, "in", req.account_id, "out")
        } else {
            (req.account_id, "out", to, "in")
        };
        let pair = Uuid::new_v4();
        keep_before(&mut tx, id).await?;
        sqlx::query(
            "UPDATE transactions SET account_id = $3, category_id = NULL, kind = 'transfer', amount_minor = $4, currency = $5,
                occurred_on = $6, payee = $7, note = $8, transfer_pair_id = $9, transfer_dir = $10, updated_at = now()
             WHERE id = $1 AND user_id = $2",
        )
        .bind(id)
        .bind(user.id)
        .bind(mine)
        .bind(req.amount_minor)
        .bind(&currency)
        .bind(req.occurred_on)
        .bind(&payee)
        .bind(&note)
        .bind(pair)
        .bind(my_dir)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM transaction_splits WHERE transaction_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        record_history(&mut tx, id, "update").await?;
        let other = add_half(
            &mut tx,
            (user.id, pair),
            (theirs, their_dir),
            &req,
            &currency,
        )
        .await?;
        set_tags(&mut tx, user.id, id, &tags).await?;
        // The list shows the outgoing half, so answer with that one.
        let row = fetch_one(&mut tx, user.id, if money_in { other } else { id }).await?;
        tx.commit().await?;
        crate::alerts::budget_alerts(&state, user.id).await;
        return Ok(Json(row));
    }

    // A transfer becomes a plain entry. The half that is an entry of its own is the one that turns; a half that only
    // mirrored it goes, and one that is on another account's statement stays there as what it was.
    if cur_kind == "transfer" && req.kind != "transfer" {
        if req.to_account_id.is_some() {
            return Err(AppError::BadRequest(
                "destination account is only for transfers".into(),
            ));
        }
        if let Some(cid) = req.category_id {
            check_category(&mut tx, user.id, cid, req.account_id, &req.kind).await?;
        }
        let halves: Vec<(Uuid, bool)> = sqlx::query_as(&format!(
            "SELECT t.id, {} FROM transactions t WHERE t.transfer_pair_id = $1 AND t.user_id = $2 AND t.deleted_at IS NULL FOR UPDATE",
            own_life("t")
        ))
        .bind(pair)
        .bind(user.id)
        .fetch_all(&mut *tx)
        .await?;
        let mine_own = halves.iter().any(|(h, own)| *h == id && *own);
        let other = halves.iter().find(|(h, _)| *h != id).copied();
        let target = match other {
            Some((o, true)) if !mine_own => o,
            _ => id,
        };
        for (h, own) in halves.into_iter().filter(|(h, _)| *h != target) {
            if own {
                restore_half(&mut tx, h).await?;
                continue;
            }
            for table in ["receipts", "recurring_occurrences"] {
                sqlx::query(&format!(
                    "UPDATE {table} SET transaction_id = $2 WHERE transaction_id = $1"
                ))
                .bind(h)
                .bind(target)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "UPDATE transactions SET deleted_at = now(), updated_at = now() WHERE id = $1",
            )
            .bind(h)
            .execute(&mut *tx)
            .await?;
            record_history(&mut tx, h, "delete").await?;
        }
        let id = target;
        sqlx::query(
            "UPDATE transactions SET account_id = $3, category_id = $4, kind = $5, amount_minor = $6, currency = $7,
                occurred_on = $8, payee = $9, note = $10, transfer_pair_id = NULL, transfer_dir = NULL, updated_at = now()
             WHERE id = $1 AND user_id = $2",
        )
        .bind(id)
        .bind(user.id)
        .bind(req.account_id)
        .bind(req.category_id)
        .bind(&req.kind)
        .bind(req.amount_minor)
        .bind(&currency)
        .bind(req.occurred_on)
        .bind(&payee)
        .bind(&note)
        .execute(&mut *tx)
        .await?;
        save_splits(&mut tx, user.id, id, &req).await?;
        record_history(&mut tx, id, "update").await?;
        set_tags(&mut tx, user.id, id, &tags).await?;
        let row = fetch_one(&mut tx, user.id, id).await?;
        tx.commit().await?;
        crate::alerts::budget_alerts(&state, user.id).await;
        return Ok(Json(row));
    }

    if cur_kind == "transfer" {
        // Either half can be edited: `account_id` is always where the money left and `to_account_id` where it arrived.
        let to = transfer_to(&mut tx, user.id, &req, &currency).await?;
        // The two accounts trade places: the money went the other way. Each half stays on its account.
        sqlx::query(
            "UPDATE transactions SET transfer_dir = CASE transfer_dir WHEN 'in' THEN 'out' ELSE 'in' END
             WHERE transfer_pair_id = $1 AND deleted_at IS NULL AND 2 = (SELECT count(*) FROM transactions h
                WHERE h.transfer_pair_id = $1 AND h.deleted_at IS NULL
                  AND h.account_id = CASE h.transfer_dir WHEN 'out' THEN $3 ELSE $2 END)",
        )
        .bind(pair)
        .bind(req.account_id)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        for (acct, d) in [(req.account_id, "out"), (to, "in")] {
            // The other half moves to another account. If it is on its own account's statement it stays there, as what
            // it was. Either way the new account may already have the entry that belongs to this transfer.
            let moved: Option<(Uuid, bool)> = sqlx::query_as(&format!(
                "SELECT t.id, {} FROM transactions t WHERE t.transfer_pair_id = $1 AND t.transfer_dir = $2 AND t.id <> $3
                    AND t.account_id <> $4 AND t.deleted_at IS NULL",
                own_life("t")
            ))
            .bind(pair)
            .bind(d)
            .bind(id)
            .bind(acct)
            .fetch_optional(&mut *tx)
            .await?;
            if let (Some((h, own)), Some(pair)) = (moved, pair) {
                if own {
                    restore_half(&mut tx, h).await?;
                } else {
                    sqlx::query("UPDATE transactions SET deleted_at = now(), updated_at = now() WHERE id = $1")
                        .bind(h)
                        .execute(&mut *tx)
                        .await?;
                    record_history(&mut tx, h, "delete").await?;
                }
                add_half(&mut tx, (user.id, pair), (acct, d), &req, &currency).await?;
                continue;
            }
            let leg: Uuid = sqlx::query_scalar(
                "UPDATE transactions SET account_id = $3, amount_minor = $4, currency = $5, occurred_on = $6,
                    payee = $7, note = $8, updated_at = now()
                 WHERE transfer_pair_id = $1 AND transfer_dir = $2 AND user_id = $9 AND deleted_at IS NULL RETURNING id",
            )
            .bind(pair)
            .bind(d)
            .bind(acct)
            .bind(req.amount_minor)
            .bind(&currency)
            .bind(req.occurred_on)
            .bind(&payee)
            .bind(&note)
            .bind(user.id)
            .fetch_one(&mut *tx)
            .await?;
            record_history(&mut tx, leg, "update").await?;
        }
    } else {
        if req.to_account_id.is_some() {
            return Err(AppError::BadRequest(
                "destination account is only for transfers".into(),
            ));
        }
        if let Some(cid) = req.category_id {
            check_category(&mut tx, user.id, cid, req.account_id, &req.kind).await?;
        }
        sqlx::query(
            "UPDATE transactions SET account_id = $3, category_id = $4, kind = $5, amount_minor = $6, currency = $7,
                occurred_on = $8, payee = $9, note = $10, updated_at = now()
             WHERE id = $1 AND user_id = $2",
        )
        .bind(id)
        .bind(user.id)
        .bind(req.account_id)
        .bind(req.category_id)
        .bind(&req.kind)
        .bind(req.amount_minor)
        .bind(&currency)
        .bind(req.occurred_on)
        .bind(&payee)
        .bind(&note)
        .execute(&mut *tx)
        .await?;
        save_splits(&mut tx, user.id, id, &req).await?;
        record_history(&mut tx, id, "update").await?;
    }
    set_tags(&mut tx, user.id, id, &tags).await?;
    let row = fetch_one(&mut tx, user.id, id).await?;
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(row))
}

/// Deletes one entry. Returns the account whose own statement keeps the other half of the transfer, if one does.
async fn delete_one(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> AppResult<Option<String>> {
    let pair: Option<Uuid> = sqlx::query_scalar(
        "SELECT transfer_pair_id FROM transactions WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    // The other half of a transfer goes too, unless it is an entry of its own: money that is on another account's
    // statement is still there when this entry goes.
    let kept: Option<(Uuid, String)> = sqlx::query_as(&format!(
        "SELECT t.id, a.name FROM transactions t JOIN accounts a ON a.id = t.account_id
         WHERE t.transfer_pair_id = $1 AND t.id <> $2 AND t.deleted_at IS NULL AND {}",
        own_life("t")
    ))
    .bind(pair)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((k, _)) = &kept {
        // Bringing this entry back joins the two again, so the history has to say which one it was.
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM transaction_history WHERE transaction_id = $1 AND snapshot->>'transfer_pair_id' = $2::text)",
        )
        .bind(k)
        .bind(pair)
        .fetch_one(&mut *conn)
        .await?;
        if !known {
            record_history(conn, *k, "update").await?;
        }
        restore_half(conn, *k).await?;
    }
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE transactions SET deleted_at = now(), updated_at = now()
         WHERE user_id = $1 AND deleted_at IS NULL AND (id = $2 OR ($3::uuid IS NOT NULL AND transfer_pair_id = $3))
         RETURNING id",
    )
    .bind(user_id)
    .bind(id)
    .bind(pair)
    .fetch_all(&mut *conn)
    .await?;
    for tid in &ids {
        record_history(conn, *tid, "delete").await?;
    }
    // Keep the recurring occurrence consistent if this was posted by a rule.
    sqlx::query("UPDATE recurring_occurrences SET status = 'skipped', transaction_id = NULL WHERE transaction_id = ANY($1)")
        .bind(&ids)
        .execute(&mut *conn)
        .await?;
    Ok(kept.map(|k| k.1))
}

async fn delete(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let kept = delete_one(&mut tx, user.id, id).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true, "kept_on": kept })))
}

/// Takes back a deletion: the entry returns as it was, with the other half of its transfer if that went with it.
async fn restore_one(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> AppResult<()> {
    let gone: Option<(Option<Uuid>, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT t.transfer_pair_id, t.deleted_at FROM transactions t
         WHERE t.id = $1 AND t.user_id = $2 AND t.deleted_at IS NOT NULL
           AND (SELECT h.action FROM transaction_history h WHERE h.transaction_id = t.id ORDER BY h.id DESC LIMIT 1) = 'delete'
         FOR UPDATE",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    let (pair, when) = gone.ok_or(AppError::NotFound)?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE transactions SET deleted_at = NULL, updated_at = now()
         WHERE user_id = $1 AND (id = $2 OR ($3::uuid IS NOT NULL AND transfer_pair_id = $3 AND deleted_at = $4))
         RETURNING id",
    )
    .bind(user_id)
    .bind(id)
    .bind(pair)
    .bind(when)
    .fetch_all(&mut *conn)
    .await?;
    if pair.is_some() && ids.len() != 2 {
        // Its other half stayed as an entry of its own. It becomes the other half again if it is still the same money.
        let other: Option<Uuid> = sqlx::query_scalar(
            "UPDATE transactions o SET kind = 'transfer', category_id = NULL, transfer_pair_id = $3, updated_at = now(),
                transfer_dir = CASE t.transfer_dir WHEN 'in' THEN 'out' ELSE 'in' END
             FROM transactions t
             WHERE t.id = $2 AND o.user_id = $1 AND o.id <> t.id AND o.deleted_at IS NULL AND o.transfer_pair_id IS NULL
               AND o.account_id <> t.account_id AND o.amount_minor = t.amount_minor AND o.currency = t.currency
               AND o.kind = CASE t.transfer_dir WHEN 'in' THEN 'expense' ELSE 'income' END
               AND NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = o.id)
               AND EXISTS (SELECT 1 FROM transaction_history h WHERE h.transaction_id = o.id AND h.snapshot->>'transfer_pair_id' = $3::text)
             RETURNING o.id",
        )
        .bind(user_id)
        .bind(id)
        .bind(pair)
        .fetch_optional(&mut *conn)
        .await?;
        let other = other.ok_or_else(|| {
            AppError::Conflict(
                "The other side of this transfer was changed or deleted after this, so the two can't be joined again. Open the other side and change its type to Transfer, or add this entry again.".into(),
            )
        })?;
        record_history(conn, other, "update").await?;
    }
    for tid in &ids {
        record_history(conn, *tid, "update").await?;
    }
    // The payment it was for counts as made again. Its key names the due date; a changed date is matched to the nearest.
    sqlx::query(
        "UPDATE recurring_occurrences o SET status = 'posted', transaction_id = $1
         WHERE o.id = (SELECT x.id FROM recurring_occurrences x JOIN transactions t ON t.id = $1 AND t.recurring_rule_id = x.rule_id
            WHERE x.status = 'skipped' AND x.transaction_id IS NULL
              AND (t.idempotency_key = 'rec:' || x.rule_id || ':' || x.due_on OR abs(x.due_on - t.occurred_on) <= 3)
            ORDER BY t.idempotency_key = 'rec:' || x.rule_id || ':' || x.due_on DESC NULLS LAST, abs(x.due_on - t.occurred_on) LIMIT 1)",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn restore(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<TxnRow>> {
    let mut tx = state.db.begin().await?;
    restore_one(&mut tx, user.id, id).await?;
    let row = fetch_one(&mut tx, user.id, id).await?;
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(row))
}

/// The most entries that can be deleted, tagged or moved in one request.
const MANY: usize = 1000;

/// The chosen ids, each once and in order, so two requests never wait for each other's rows.
pub(crate) fn chosen(mut ids: Vec<Uuid>) -> AppResult<Vec<Uuid>> {
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() || ids.len() > MANY {
        return Err(AppError::BadRequest(format!(
            "choose between 1 and {MANY} transactions"
        )));
    }
    Ok(ids)
}

fn out_of_date() -> AppError {
    AppError::BadRequest(
        "some of these were changed or deleted since. Refresh the list and try again".into(),
    )
}

/// Locks the chosen entries, or refuses if any of them isn't there.
pub(crate) async fn lock_all(
    conn: &mut PgConnection,
    user_id: Uuid,
    ids: &[Uuid],
) -> AppResult<()> {
    let found: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM transactions WHERE user_id = $1 AND id = ANY($2) AND deleted_at IS NULL ORDER BY id FOR UPDATE",
    )
    .bind(user_id)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    if found.len() == ids.len() {
        Ok(())
    } else {
        Err(out_of_date())
    }
}

#[derive(Deserialize)]
struct Many {
    ids: Vec<Uuid>,
}

/// Deletes the chosen entries, all of them or none. `undo` lists the ones that can be brought back together.
async fn delete_many(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Many>,
) -> AppResult<Json<serde_json::Value>> {
    let ids = chosen(req.ids)?;
    let mut tx = state.db.begin().await?;
    lock_all(&mut tx, user.id, &ids).await?;
    let (mut undo, mut kept) = (Vec::new(), 0);
    for id in &ids {
        // Both halves of a transfer were chosen, and the first took this one with it.
        let gone: bool =
            sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM transactions WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if gone {
            continue;
        }
        match delete_one(&mut tx, user.id, *id).await? {
            Some(_) => kept += 1,
            None => undo.push(*id),
        }
    }
    tx.commit().await?;
    Ok(Json(
        serde_json::json!({ "deleted": ids.len(), "kept": kept, "undo": undo }),
    ))
}

async fn restore_many(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Many>,
) -> AppResult<Json<serde_json::Value>> {
    let ids = chosen(req.ids)?;
    let mut tx = state.db.begin().await?;
    for id in &ids {
        restore_one(&mut tx, user.id, *id).await?;
    }
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(serde_json::json!({ "restored": ids.len() })))
}

#[derive(Deserialize)]
struct TagMany {
    ids: Vec<Uuid>,
    tag: String,
    /// Take the tag off instead of putting it on.
    #[serde(default)]
    remove: bool,
}

/// Puts one tag on the chosen entries or takes it off. `changed` lists those it made a difference to, for undoing it.
async fn tag_many(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<TagMany>,
) -> AppResult<Json<serde_json::Value>> {
    let ids = chosen(req.ids)?;
    let tag = normalize_tags(std::slice::from_ref(&req.tag))?
        .pop()
        .ok_or_else(|| AppError::BadRequest("type a tag first".into()))?;
    let mut tx = state.db.begin().await?;
    lock_all(&mut tx, user.id, &ids).await?;
    let changed: Vec<Uuid> = if req.remove {
        sqlx::query_scalar(
            "DELETE FROM transaction_tags tt USING tags g
             WHERE g.id = tt.tag_id AND g.user_id = $1 AND g.name = $2 AND tt.transaction_id = ANY($3) RETURNING tt.transaction_id",
        )
        .bind(user.id)
        .bind(&tag)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?
    } else {
        let changed: Vec<Uuid> = sqlx::query_scalar(
            "WITH g AS (INSERT INTO tags (user_id, name) VALUES ($1,$2)
                        ON CONFLICT (user_id, name) DO UPDATE SET name = EXCLUDED.name RETURNING id)
             INSERT INTO transaction_tags (transaction_id, tag_id) SELECT t, g.id FROM unnest($3::uuid[]) t, g
             ON CONFLICT DO NOTHING RETURNING transaction_id",
        )
        .bind(user.id)
        .bind(&tag)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        let full: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT 1 FROM transaction_tags WHERE transaction_id = ANY($1)
                GROUP BY transaction_id HAVING count(*) > 10) x",
        )
        .bind(&changed)
        .fetch_one(&mut *tx)
        .await?;
        if full > 0 {
            return Err(AppError::BadRequest(format!(
                "{full} of these already have 10 tags, which is the most. Remove a tag from them first"
            )));
        }
        changed
    };
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "tag": tag, "changed": changed })))
}

#[derive(Deserialize)]
struct MoveMany {
    ids: Vec<Uuid>,
    account_id: Uuid,
}

/// Moves income and spending to another account, all of it or none. `from` says where each entry was, for undoing it.
async fn move_many(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<MoveMany>,
) -> AppResult<Json<serde_json::Value>> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        account_id: Uuid,
        kind: String,
        currency: String,
        on_card: bool,
        filed: bool,
    }
    let ids = chosen(req.ids)?;
    let mut tx = state.db.begin().await?;
    lock_all(&mut tx, user.id, &ids).await?;
    let currency = account_currency(&mut tx, user.id, req.account_id, false).await?;
    let to_card: bool =
        sqlx::query_scalar("SELECT type = 'credit_card' FROM accounts WHERE id = $1")
            .bind(req.account_id)
            .fetch_one(&mut *tx)
            .await?;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.id, t.account_id, t.kind, t.currency, a.type = 'credit_card' AS on_card, t.category_id IS NOT NULL AS filed
         FROM transactions t JOIN accounts a ON a.id = t.account_id WHERE t.id = ANY($1) ORDER BY t.id",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    if rows.iter().any(|r| r.kind == "transfer") {
        return Err(AppError::BadRequest(
            "transfers already name two accounts. Leave them out, and open each one to change its accounts".into(),
        ));
    }
    if let Some(r) = rows.iter().find(|r| r.currency != currency) {
        return Err(AppError::BadRequest(format!(
            "some of these are in {} and that account is in {currency}. Choose an account in the same currency",
            r.currency
        )));
    }
    // Money in is income on one side and a refund on the other, and they use different categories.
    if rows
        .iter()
        .any(|r| r.kind == "income" && r.filed && r.on_card != to_card)
    {
        return Err(AppError::BadRequest(
            "money in uses different categories on a credit card. Leave those entries out, and open each one to move it".into(),
        ));
    }
    let mut from: std::collections::BTreeMap<Uuid, Vec<Uuid>> = Default::default();
    for r in rows.iter().filter(|r| r.account_id != req.account_id) {
        from.entry(r.account_id).or_default().push(r.id);
    }
    let moved: Vec<Uuid> = from.values().flatten().copied().collect();
    sqlx::query("UPDATE transactions SET account_id = $2, updated_at = now() WHERE id = ANY($1)")
        .bind(&moved)
        .bind(req.account_id)
        .execute(&mut *tx)
        .await?;
    for id in &moved {
        record_history(&mut tx, *id, "update").await?;
    }
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    let from: Vec<_> = from
        .into_iter()
        .map(|(account_id, ids)| serde_json::json!({ "account_id": account_id, "ids": ids }))
        .collect();
    Ok(Json(
        serde_json::json!({ "updated": moved.len(), "from": from }),
    ))
}

#[derive(Serialize, FromRow)]
struct HistoryRow {
    action: String,
    changed_at: chrono::DateTime<chrono::Utc>,
    snapshot: serde_json::Value,
}

async fn history(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Vec<HistoryRow>>> {
    Ok(Json(
        sqlx::query_as::<_, HistoryRow>(
            "SELECT action, changed_at, snapshot FROM transaction_history
             WHERE transaction_id = $1 AND user_id = $2 ORDER BY id",
        )
        .bind(id)
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

/// `t` and `src` take the same kind of category: refunds on a card and income elsewhere are stored alike but filed apart.
const SAME_SIDE: &str = "(t.kind <> 'income' OR (SELECT x.type = 'credit_card' FROM accounts x WHERE x.id = t.account_id) \
     = (SELECT x.type = 'credit_card' FROM accounts x WHERE x.id = src.account_id))";

/// The same payee, ignoring case and extra spaces.
const PAYEE_KEY: &str = "lower(regexp_replace(btrim(t.payee), '\\s+', ' ', 'g'))";

#[derive(Serialize)]
struct Similar {
    payee: Option<String>,
    count: i64,
}

/// Other entries to the same payee that still have no category, so the screen can offer to categorize them together.
async fn similar(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Similar>> {
    let sql = format!(
        "SELECT src.payee, count(t.id) FROM transactions src
         LEFT JOIN transactions t ON t.user_id = src.user_id AND t.id <> src.id AND t.deleted_at IS NULL
            AND t.kind = src.kind AND {SAME_SIDE} AND t.category_id IS NULL AND btrim(coalesce(t.payee, '')) <> ''
            AND {PAYEE_KEY} = lower(regexp_replace(btrim(src.payee), '\\s+', ' ', 'g'))
         WHERE src.id = $1 AND src.user_id = $2 AND src.deleted_at IS NULL AND src.kind <> 'transfer'
         GROUP BY src.payee"
    );
    let row: Option<(Option<String>, i64)> = sqlx::query_as(&sql)
        .bind(id)
        .bind(user.id)
        .fetch_optional(&state.db)
        .await?;
    let (payee, count) = row.unwrap_or((None, 0));
    Ok(Json(Similar { payee, count }))
}

#[derive(Deserialize)]
struct ApplyCategory {
    category_id: Uuid,
}

/// Gives the chosen category to every uncategorized entry with the same payee and kind as this one.
async fn apply_category(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<ApplyCategory>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let (kind, account_id): (String, Uuid) = sqlx::query_as(
        "SELECT kind, account_id FROM transactions WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL AND kind <> 'transfer'",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    check_category(&mut tx, user.id, req.category_id, account_id, &kind).await?;
    let sql = format!(
        "UPDATE transactions t SET category_id = $3, updated_at = now()
         FROM transactions src
         WHERE src.id = $1 AND src.user_id = $2 AND t.user_id = src.user_id AND t.id <> src.id AND t.deleted_at IS NULL
           AND t.kind = src.kind AND {SAME_SIDE} AND t.category_id IS NULL AND btrim(coalesce(t.payee, '')) <> ''
           AND {PAYEE_KEY} = lower(regexp_replace(btrim(src.payee), '\\s+', ' ', 'g'))
         RETURNING t.id"
    );
    let ids: Vec<Uuid> = sqlx::query_scalar(&sql)
        .bind(id)
        .bind(user.id)
        .bind(req.category_id)
        .fetch_all(&mut *tx)
        .await?;
    for t in &ids {
        record_history(&mut tx, *t, "update").await?;
    }
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(serde_json::json!({ "updated": ids.len() })))
}

#[derive(Deserialize)]
struct Categorize {
    ids: Vec<Uuid>,
    /// Null takes the category away again.
    category_id: Option<Uuid>,
}

/// Gives the chosen entries one category, all of them or none.
async fn categorize(
    State(state): State<AppState>,
    user: AuthUser,
    Json(mut req): Json<Categorize>,
) -> AppResult<Json<serde_json::Value>> {
    req.ids.sort_unstable();
    req.ids.dedup();
    if req.ids.is_empty() || req.ids.len() > 5000 {
        return Err(AppError::BadRequest(
            "choose between 1 and 5000 transactions".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    // Whether each takes an income category. A refund on a card goes under the spending it undoes.
    let found: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT t.id, t.kind = 'income' AND a.type <> 'credit_card' AND NOT EXISTS (SELECT 1 FROM categories c WHERE c.id = t.category_id AND c.kind = 'expense')
         FROM transactions t JOIN accounts a ON a.id = t.account_id
         WHERE t.user_id = $1 AND t.id = ANY($2) AND t.deleted_at IS NULL AND t.kind <> 'transfer'
           AND NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id)
         ORDER BY t.id FOR UPDATE OF t",
    )
    .bind(user.id)
    .bind(&req.ids)
    .fetch_all(&mut *tx)
    .await?;
    if found.len() != req.ids.len() {
        return Err(AppError::BadRequest(
            "some of these were changed or deleted, or are transfers or splits. Refresh the list and try again".into(),
        ));
    }
    if let Some(c) = req.category_id {
        let kind: String =
            sqlx::query_scalar("SELECT kind FROM categories WHERE id = $1 AND user_id = $2")
                .bind(c)
                .bind(user.id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| AppError::BadRequest("that category isn't there any more".into()))?;
        if found
            .iter()
            .any(|(_, income)| *income != (kind == "income"))
        {
            return Err(AppError::BadRequest(
                "income and expenses use different categories. Choose only one type at a time"
                    .into(),
            ));
        }
    }
    sqlx::query("UPDATE transactions SET category_id = $2, updated_at = now() WHERE id = ANY($1)")
        .bind(&req.ids)
        .bind(req.category_id)
        .execute(&mut *tx)
        .await?;
    for id in &req.ids {
        record_history(&mut tx, *id, "update").await?;
    }
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(serde_json::json!({ "updated": req.ids.len() })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/transactions/uncategorized", get(uncategorized))
        .route("/transactions/categorize", post(categorize))
        .route("/transactions/totals", get(totals))
        .route("/transactions/delete", post(delete_many))
        .route("/transactions/restore", post(restore_many))
        .route("/transactions/tag", post(tag_many))
        .route("/transactions/move", post(move_many))
        .route("/transactions", get(list).post(create))
        .route(
            "/transactions/{id}",
            get(get_one).put(update).delete(delete),
        )
        .route("/transactions/{id}/restore", post(restore))
        .route("/transactions/{id}/history", get(history))
        .route("/transactions/{id}/similar", get(similar))
        .route("/transactions/{id}/apply-category", post(apply_category))
}
