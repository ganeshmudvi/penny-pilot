//! Payments this app added for past dates that nothing confirms.
//!
//! A SIP, an FD or a bill that began long ago has payments from before the account's first entry. The opening balance is
//! what the account held at that point, so that money is already gone from it, and taking it off again would be wrong.
//! The same goes for a payment that the bank's own statement for those days doesn't show. Such a payment is still
//! recorded (what was put in, what was spent), but it is left out of the account's balance until a statement or the user
//! says otherwise.

use axum::{
    extract::{Path, State},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    accounts::SIGNED_AMOUNT,
    auth::AuthUser,
    balances,
    error::{AppError, AppResult},
    AppState,
};

/// Whether entry `{t}` was made from a schedule and is on no statement.
fn made_here(t: &str) -> String {
    format!(
        "((COALESCE({t}.idempotency_key LIKE 'rec:%', FALSE) OR EXISTS (SELECT 1 FROM transactions mo
              WHERE mo.transfer_pair_id = {t}.transfer_pair_id AND mo.id <> {t}.id AND mo.idempotency_key LIKE 'rec:%'))
          AND NOT EXISTS (SELECT 1 FROM import_rows mr JOIN import_batches mb ON mb.id = mr.batch_id AND mb.status = 'committed'
              WHERE mr.matched_txn_id = {t}.id OR mr.linked_txn_id = {t}.id))"
    )
}

/// Whether nothing confirms entry `t`: it was made from a schedule, for a day before its account's history begins or one
/// that the account's statements cover without showing it. The last days of a statement don't count as covered, since the
/// bank may book a payment a little late. An investment account only holds what was put in, and a loan what was
/// paid off, so there every entry counts.
fn unseen() -> String {
    let (this, first) = (made_here("t"), made_here("f"));
    format!(
        "({this} AND EXISTS (SELECT 1 FROM accounts ua JOIN users uu ON uu.id = ua.user_id
            WHERE ua.id = t.account_id AND ua.type NOT IN ('investment', 'loan') AND (
                t.occurred_on < LEAST((ua.created_at AT TIME ZONE uu.timezone)::date,
                    (SELECT min(f.occurred_on) FROM transactions f
                     WHERE f.account_id = ua.id AND f.deleted_at IS NULL AND f.uncounted IS NOT TRUE AND NOT {first}))
                OR EXISTS (SELECT 1 FROM import_batches cb WHERE cb.account_id = ua.id AND cb.status = 'committed'
                    AND t.occurred_on BETWEEN (SELECT min(cr.occurred_on) FROM import_rows cr WHERE cr.batch_id = cb.id)
                        AND (SELECT max(cr.occurred_on) - 3 FROM import_rows cr WHERE cr.batch_id = cb.id)))))"
    )
}

/// Decides for an entry just made from a schedule, or moved by a correction of it, whether its account's balance
/// includes it. Each half of a transfer goes by its own account. What the user decided stays.
pub(crate) async fn judge(conn: &mut PgConnection, txn: Uuid) -> AppResult<()> {
    sqlx::query(&format!(
        "UPDATE transactions t SET uncounted = NULLIF({}, FALSE)
         WHERE t.uncounted IS DISTINCT FROM FALSE AND t.deleted_at IS NULL
           AND (t.id = $1 OR t.transfer_pair_id = (SELECT transfer_pair_id FROM transactions WHERE id = $1))",
        unseen()
    ))
    .bind(txn)
    .execute(conn)
    .await?;
    Ok(())
}

/// SQL: whether committing statement row `r` adds its amount to the balance: it is new, or it is the first proof of a
/// payment that was left out until now.
pub(crate) const ROW_ADDS: &str = "(NOT r.skip OR EXISTS (SELECT 1 FROM transactions rt
    JOIN import_batches rb ON rb.id = r.batch_id AND rb.account_id = rt.account_id
    WHERE rt.id = r.matched_txn_id AND rt.uncounted AND rt.deleted_at IS NULL))";

/// Counts the payments a statement being committed shows.
pub(crate) async fn confirm(conn: &mut PgConnection, batch: Uuid) -> AppResult<()> {
    sqlx::query(&format!(
        "UPDATE import_rows r SET confirmed = TRUE WHERE r.batch_id = $1 AND r.skip AND {ROW_ADDS}"
    ))
    .bind(batch)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE transactions t SET uncounted = NULL, updated_at = now()
         FROM import_rows r WHERE r.batch_id = $1 AND r.confirmed AND t.id = r.matched_txn_id",
    )
    .bind(batch)
    .execute(conn)
    .await?;
    Ok(())
}

/// Takes that back for an import being undone, unless another statement shows the payment too.
pub(crate) async fn unconfirm(conn: &mut PgConnection, batch: Uuid) -> AppResult<()> {
    let also = "SELECT o.id FROM import_rows o JOIN import_batches ob ON ob.id = o.batch_id AND ob.status = 'committed'
                WHERE o.matched_txn_id = r.matched_txn_id AND o.batch_id <> $1 ORDER BY ob.committed_at LIMIT 1";
    // The other one is now what it rests on.
    sqlx::query(&format!(
        "UPDATE import_rows SET confirmed = TRUE WHERE id IN (
            SELECT ({also}) FROM import_rows r WHERE r.batch_id = $1 AND r.confirmed)"
    ))
    .bind(batch)
    .execute(&mut *conn)
    .await?;
    sqlx::query(&format!(
        "UPDATE transactions t SET uncounted = TRUE, updated_at = now() FROM import_rows r
         WHERE r.batch_id = $1 AND r.confirmed AND t.id = r.matched_txn_id AND t.uncounted IS NULL AND NOT EXISTS ({also})"
    ))
    .bind(batch)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE import_rows SET confirmed = FALSE WHERE batch_id = $1 AND confirmed")
        .bind(batch)
        .execute(conn)
        .await?;
    Ok(())
}

/// Sets whether the balance includes these entries and gives the ones this made a difference to. A card's opening
/// balance is worked out again from its last bill.
async fn set(conn: &mut PgConnection, ids: &[Uuid], count: bool) -> AppResult<Vec<Uuid>> {
    let changed: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE transactions SET uncounted = NOT $2, updated_at = now()
         WHERE id = ANY($1) AND COALESCE(uncounted, FALSE) = $2 RETURNING id, account_id",
    )
    .bind(ids)
    .bind(count)
    .fetch_all(&mut *conn)
    .await?;
    let accounts: std::collections::BTreeSet<Uuid> = changed.iter().map(|c| c.1).collect();
    for a in accounts {
        balances::settle(conn, a).await?;
    }
    Ok(changed.into_iter().map(|c| c.0).collect())
}

#[derive(Deserialize)]
struct CountMany {
    ids: Vec<Uuid>,
    count: bool,
}

/// Includes the chosen entries in their accounts' balances, or leaves them out.
async fn count_many(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CountMany>,
) -> AppResult<Json<serde_json::Value>> {
    let ids = crate::txns::chosen(req.ids)?;
    let mut tx = state.db.begin().await?;
    crate::txns::lock_all(&mut tx, user.id, &ids).await?;
    if !req.count {
        let sure: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM transactions t JOIN accounts a ON a.id = t.account_id
             WHERE t.id = ANY($1) AND (a.type IN ('investment', 'loan')
                OR EXISTS (SELECT 1 FROM import_batches b WHERE b.id = t.import_batch_id AND b.account_id = t.account_id AND b.status = 'committed')
                OR EXISTS (SELECT 1 FROM import_rows r JOIN import_batches b ON b.id = r.batch_id AND b.status = 'committed'
                           WHERE (r.matched_txn_id = t.id AND b.account_id = t.account_id) OR r.linked_txn_id = t.id))",
        )
        .bind(&ids)
        .fetch_one(&mut *tx)
        .await?;
        if sure > 0 {
            return Err(AppError::BadRequest(format!(
                "{sure} of these {} on a statement you imported or in an investment account, so the balance has to include {}. Select only entries that were added without a statement",
                if sure == 1 { "is" } else { "are" },
                if sure == 1 { "it" } else { "them" },
            )));
        }
    }
    let changed = set(&mut tx, &ids, req.count).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "changed": changed })))
}

/// An account whose balance includes payments that nothing confirms.
#[derive(Serialize, FromRow)]
struct Doubtful {
    account_id: Uuid,
    name: String,
    currency: String,
    count: i64,
    /// What they do to the balance: below zero when they lower it.
    effect_minor: i64,
    balance_minor: i64,
    balance_without_minor: i64,
}

/// Counted before this app told them apart, or missing from a statement that arrived later.
fn doubtful() -> String {
    format!(
        "t.uncounted IS NULL AND t.deleted_at IS NULL AND t.user_id = $1 AND {}",
        unseen()
    )
}

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Doubtful>>> {
    let found = sqlx::query_as(&format!(
        "WITH d AS (SELECT t.account_id, count(*) AS n, sum({SIGNED_AMOUNT})::bigint AS effect FROM transactions t WHERE {} GROUP BY t.account_id),
              b AS (SELECT a.id, a.name, a.currency, d.n, d.effect,
                        a.opening_balance_minor + COALESCE((SELECT sum({SIGNED_AMOUNT}) FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0)::bigint AS held
                    FROM d JOIN accounts a ON a.id = d.account_id WHERE NOT a.archived)
         SELECT id AS account_id, name, currency, n AS count, effect AS effect_minor, held AS balance_minor, held - effect AS balance_without_minor
         FROM b ORDER BY name, id",
        doubtful()
    ))
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(found))
}

#[derive(Deserialize)]
struct Answer {
    /// False leaves them out of the balance; true keeps the balance and stops asking.
    count: bool,
}

/// The user's answer for all of an account's payments that nothing confirms.
async fn answer(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<Answer>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM accounts WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM transactions t WHERE t.account_id = $2 AND {}",
        doubtful()
    ))
    .bind(user.id)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let changed = if req.count {
        sqlx::query("UPDATE transactions SET uncounted = FALSE WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        vec![]
    } else {
        set(&mut tx, &ids, false).await?
    };
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "changed": changed })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/transactions/count", post(count_many))
        .route("/accounts/unconfirmed", get(list))
        .route("/accounts/{id}/unconfirmed", post(answer))
}
