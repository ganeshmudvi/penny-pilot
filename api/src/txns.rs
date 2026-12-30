use axum::{
    extract::{Path, Query, State},
    routing::{get, post, put},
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

fn normalize_tags(tags: &[String]) -> AppResult<Vec<String>> {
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
    let kind = category_kind(conn, account_id, kind).await?;
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND user_id = $2 AND kind = $3)",
    )
    .bind(category_id)
    .bind(user_id)
    .bind(kind)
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
async fn add_half(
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
}

pub static TXN_SELECT: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let (mine, theirs) = (own_life("t"), own_life("cp"));
    let (my_cat, their_cat) = (category_before("t"), category_before("cp"));
    format!("SELECT t.id, t.account_id, a.name AS account_name, t.category_id, c.name AS category_name,
        t.kind, t.amount_minor, t.currency, t.occurred_on, t.payee, t.note, t.transfer_pair_id, t.transfer_dir,
        cp.account_id AS counterpart_account_id, ca.name AS counterpart_account_name, t.recurring_rule_id,
        CASE WHEN t.recurring_rule_id IS NULL THEN NULL WHEN EXISTS (SELECT 1 FROM subscriptions s WHERE s.rule_id = t.recurring_rule_id) THEN 'subscription'
             WHEN EXISTS (SELECT 1 FROM investment_plans ip WHERE ip.rule_id = t.recurring_rule_id) THEN 'investment' ELSE 'regular' END AS recurring_type,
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
        CASE WHEN t.kind <> 'transfer' THEN NULL WHEN {mine} THEN {my_cat} WHEN {theirs} THEN {their_cat} END AS own_category_id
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
    category_id: Option<Uuid>,
    kind: Option<String>,
    tag: Option<String>,
    min_amount: Option<i64>,
    max_amount: Option<i64>,
    q: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(Serialize)]
struct ListResp {
    items: Vec<TxnRow>,
    next_cursor: Option<String>,
}

async fn list(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<ListResp>> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(TXN_SELECT.as_str());
    qb.push(" WHERE t.user_id = ")
        .push_bind(user.id)
        .push(" AND t.deleted_at IS NULL");
    if let Some(a) = q.account_id {
        qb.push(" AND t.account_id = ").push_bind(a);
    } else {
        // Without an account filter show each transfer once (the outgoing leg).
        qb.push(" AND (t.transfer_dir IS NULL OR t.transfer_dir = 'out')");
    }
    if let Some(d) = q.from {
        qb.push(" AND t.occurred_on >= ").push_bind(d);
    }
    if let Some(d) = q.to {
        qb.push(" AND t.occurred_on <= ").push_bind(d);
    }
    if let Some(c) = q.category_id {
        qb.push(" AND (t.category_id = ").push_bind(c);
        qb.push(" OR t.category_id IN (SELECT id FROM categories WHERE parent_id = ")
            .push_bind(c)
            .push(")");
        qb.push(" OR EXISTS (SELECT 1 FROM transaction_splits sp WHERE sp.transaction_id = t.id AND (sp.category_id = ")
            .push_bind(c);
        qb.push(" OR sp.category_id IN (SELECT id FROM categories WHERE parent_id = ")
            .push_bind(c)
            .push("))))");
    }
    if let Some(k) = &q.kind {
        // The kind as reports count it, so a total and the list behind it agree: refunds on a card are part of spending.
        qb.push(" AND t.id IN (SELECT f.id FROM txn_flow f WHERE f.user_id = ")
            .push_bind(user.id)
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
    if let Some(m) = q.min_amount {
        qb.push(" AND t.amount_minor >= ").push_bind(m);
    }
    if let Some(m) = q.max_amount {
        qb.push(" AND t.amount_minor <= ").push_bind(m);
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
    if let Some(cur) = &q.cursor {
        let (d, id) = cur
            .split_once('|')
            .ok_or_else(|| AppError::BadRequest("bad cursor".into()))?;
        let d: NaiveDate = d
            .parse()
            .map_err(|_| AppError::BadRequest("bad cursor".into()))?;
        let id: Uuid = id
            .parse()
            .map_err(|_| AppError::BadRequest("bad cursor".into()))?;
        qb.push(" AND (t.occurred_on, t.id) < (")
            .push_bind(d)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    qb.push(" ORDER BY t.occurred_on DESC, t.id DESC LIMIT ")
        .push_bind(limit + 1);
    let mut rows: Vec<TxnRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let next_cursor = if rows.len() as i64 > limit {
        rows.truncate(limit as usize);
        rows.last().map(|r| format!("{}|{}", r.occurred_on, r.id))
    } else {
        None
    };
    Ok(Json(ListResp {
        items: rows,
        next_cursor,
    }))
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

async fn delete(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let pair: Option<Uuid> = sqlx::query_scalar(
        "SELECT transfer_pair_id FROM transactions WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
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
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((k, _)) = &kept {
        restore_half(&mut tx, *k).await?;
    }
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE transactions SET deleted_at = now(), updated_at = now()
         WHERE user_id = $1 AND deleted_at IS NULL AND (id = $2 OR ($3::uuid IS NOT NULL AND transfer_pair_id = $3))
         RETURNING id",
    )
    .bind(user.id)
    .bind(id)
    .bind(pair)
    .fetch_all(&mut *tx)
    .await?;
    for tid in &ids {
        record_history(&mut tx, *tid, "delete").await?;
    }
    // Keep the recurring occurrence consistent if this was posted by a rule.
    sqlx::query("UPDATE recurring_occurrences SET status = 'skipped', transaction_id = NULL WHERE transaction_id = ANY($1)")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(
        serde_json::json!({ "ok": true, "kept_on": kept.map(|k| k.1) }),
    ))
}

/// Takes back a deletion: the entry returns as it was, with the other half of its transfer if that went with it.
async fn restore(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<TxnRow>> {
    let mut tx = state.db.begin().await?;
    let gone: Option<(Option<Uuid>, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT t.transfer_pair_id, t.deleted_at FROM transactions t
         WHERE t.id = $1 AND t.user_id = $2 AND t.deleted_at IS NOT NULL
           AND (SELECT h.action FROM transaction_history h WHERE h.transaction_id = t.id ORDER BY h.id DESC LIMIT 1) = 'delete'
         FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?;
    let (pair, when) = gone.ok_or(AppError::NotFound)?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE transactions SET deleted_at = NULL, updated_at = now()
         WHERE user_id = $1 AND (id = $2 OR ($3::uuid IS NOT NULL AND transfer_pair_id = $3 AND deleted_at = $4))
         RETURNING id",
    )
    .bind(user.id)
    .bind(id)
    .bind(pair)
    .bind(when)
    .fetch_all(&mut *tx)
    .await?;
    if pair.is_some() && ids.len() != 2 {
        // Its other half stayed as an entry of its own, so there is no transfer to go back to.
        return Err(AppError::Conflict(
            "The other side of that transfer is a separate entry now. Open it and change its type to Transfer to join them again.".into(),
        ));
    }
    for tid in &ids {
        record_history(&mut tx, *tid, "update").await?;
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
    .execute(&mut *tx)
    .await?;
    let row = fetch_one(&mut tx, user.id, id).await?;
    tx.commit().await?;
    crate::alerts::budget_alerts(&state, user.id).await;
    Ok(Json(row))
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

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/transactions", get(list).post(create))
        .route("/transactions/{id}", put(update).delete(delete))
        .route("/transactions/{id}/restore", post(restore))
        .route("/transactions/{id}/history", get(history))
        .route("/transactions/{id}/similar", get(similar))
        .route("/transactions/{id}/apply-category", post(apply_category))
}
