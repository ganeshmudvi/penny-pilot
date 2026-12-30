//! GOAL-4: envelope-style budgeting. Move income into envelopes; spending in an envelope's category draws it down.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    AppState,
};

const MAX_MINOR: i64 = 100_000_000_000_000;

#[derive(Serialize, FromRow)]
struct Envelope {
    id: Uuid,
    name: String,
    category_id: Option<Uuid>,
    category_name: Option<String>,
    archived: bool,
    /// Spending counts from this day on.
    since: chrono::NaiveDate,
    /// Net money moved in (base currency).
    allocated_minor: i64,
    /// Spending in the linked category since the envelope was created (base currency).
    spent_minor: i64,
    remaining_minor: i64,
}

#[derive(Serialize)]
struct Overview {
    currency: String,
    /// Income received this month that no envelope has claimed yet.
    to_assign_minor: i64,
    income_this_month_minor: i64,
    assigned_this_month_minor: i64,
    envelopes: Vec<Envelope>,
}

async fn fetch(s: &AppState, uid: Uuid, id: Option<Uuid>) -> AppResult<Vec<Envelope>> {
    Ok(sqlx::query_as(
        "SELECT * FROM (
           SELECT e.id, e.name, e.category_id, c.name AS category_name, e.archived, e.created_at::date AS since,
             COALESCE((SELECT SUM(m.amount_minor) FROM envelope_moves m WHERE m.envelope_id = e.id), 0)::bigint AS allocated_minor,
             COALESCE((SELECT SUM(convert_minor(t.amount_minor, t.currency, u.base_currency)) FROM txn_cat t
                WHERE e.category_id IS NOT NULL AND t.user_id = e.user_id AND t.kind = 'expense' AND t.deleted_at IS NULL
                  AND t.occurred_on >= e.created_at::date
                  AND (t.category_id = e.category_id OR t.category_id IN (SELECT id FROM categories WHERE parent_id = e.category_id))), 0)::bigint AS spent_minor,
             0::bigint AS remaining_minor, e.created_at
           FROM envelopes e JOIN users u ON u.id = e.user_id LEFT JOIN categories c ON c.id = e.category_id
           WHERE e.user_id = $1 AND ($2::uuid IS NULL OR e.id = $2)) x
         ORDER BY archived, created_at",
    )
    .bind(uid)
    .bind(id)
    .fetch_all(&s.db)
    .await?
    .into_iter()
    .map(|mut e: Envelope| {
        e.remaining_minor = e.allocated_minor - e.spent_minor;
        e
    })
    .collect())
}

async fn overview(State(s): State<AppState>, user: AuthUser) -> AppResult<Json<Overview>> {
    let base: String = sqlx::query_scalar("SELECT base_currency FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&s.db)
        .await?;
    let income: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(convert_minor(amount_minor, currency, $2)), 0)::bigint FROM txn_flow
         WHERE user_id = $1 AND kind = 'income' AND deleted_at IS NULL
           AND occurred_on >= date_trunc('month', (SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1))::date AND occurred_on <= (SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1)",
    )
    .bind(user.id)
    .bind(&base)
    .fetch_one(&s.db)
    .await?;
    let assigned: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(m.amount_minor), 0)::bigint FROM envelope_moves m JOIN envelopes e ON e.id = m.envelope_id
         WHERE e.user_id = $1 AND m.made_on >= date_trunc('month', (SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1))::date",
    )
    .bind(user.id)
    .fetch_one(&s.db)
    .await?;
    Ok(Json(Overview {
        currency: base,
        to_assign_minor: income - assigned,
        income_this_month_minor: income,
        assigned_this_month_minor: assigned,
        envelopes: fetch(&s, user.id, None).await?,
    }))
}

fn clean_name(raw: &str) -> AppResult<String> {
    let n = raw.trim();
    if n.is_empty() || n.chars().count() > 60 {
        return Err(AppError::BadRequest(
            "Give the envelope a short name, up to 60 characters.".into(),
        ));
    }
    Ok(n.to_string())
}

async fn check_category(s: &AppState, uid: Uuid, cat: Option<Uuid>) -> AppResult<()> {
    if let Some(c) = cat {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM categories WHERE id = $1 AND user_id = $2)",
        )
        .bind(c)
        .bind(uid)
        .fetch_one(&s.db)
        .await?;
        if !ok {
            return Err(AppError::BadRequest("That category wasn't found.".into()));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct NewEnvelope {
    name: String,
    category_id: Option<Uuid>,
}

async fn create(
    State(s): State<AppState>,
    user: AuthUser,
    Json(b): Json<NewEnvelope>,
) -> AppResult<(StatusCode, Json<Envelope>)> {
    let name = clean_name(&b.name)?;
    check_category(&s, user.id, b.category_id).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM envelopes WHERE user_id = $1")
        .bind(user.id)
        .fetch_one(&s.db)
        .await?;
    if count >= 100 {
        return Err(AppError::BadRequest(
            "That's a lot of envelopes. Archive a few before adding more.".into(),
        ));
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO envelopes (user_id, name, category_id) VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(user.id)
    .bind(name)
    .bind(b.category_id)
    .fetch_one(&s.db)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(fetch(&s, user.id, Some(id)).await?.remove(0)),
    ))
}

#[derive(Deserialize)]
struct UpdateEnvelope {
    name: Option<String>,
    /// Omit to keep, null for none.
    #[serde(default, deserialize_with = "crate::recurring::double_opt")]
    category_id: Option<Option<Uuid>>,
    archived: Option<bool>,
}

async fn update(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<UpdateEnvelope>,
) -> AppResult<Json<Envelope>> {
    let name = b.name.as_deref().map(clean_name).transpose()?;
    check_category(&s, user.id, b.category_id.flatten()).await?;
    let n = sqlx::query(
        "UPDATE envelopes SET name = COALESCE($3, name), archived = COALESCE($4, archived),
            category_id = CASE WHEN $5 THEN $6 ELSE category_id END WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .bind(name)
    .bind(b.archived)
    .bind(b.category_id.is_some())
    .bind(b.category_id.flatten())
    .execute(&s.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(fetch(&s, user.id, Some(id)).await?.remove(0)))
}

async fn remove(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query("DELETE FROM envelopes WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Allocate {
    /// Negative takes money back out of the envelope.
    amount_minor: i64,
    made_on: Option<NaiveDate>,
    note: Option<String>,
}

fn check_date(d: Option<NaiveDate>) -> AppResult<()> {
    if d.is_some_and(|d| d > Utc::now().date_naive() + chrono::Duration::days(1)) {
        return Err(AppError::BadRequest(
            "The date can't be in the future.".into(),
        ));
    }
    Ok(())
}

async fn allocate(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<Allocate>,
) -> AppResult<Json<Envelope>> {
    if b.amount_minor == 0 || b.amount_minor.abs() > MAX_MINOR {
        return Err(AppError::BadRequest(
            "Enter a non-zero amount to move.".into(),
        ));
    }
    check_date(b.made_on)?;
    let (today, _) = crate::insights::today_for(&s, user.id).await?;
    // Lock the envelope so two simultaneous moves can't both pass the balance check.
    let mut tx = s.db.begin().await?;
    let locked: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM envelopes WHERE id = $1 AND user_id = $2 FOR UPDATE")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&mut *tx)
            .await?;
    if locked.is_none() {
        return Err(AppError::NotFound);
    }
    let cur = fetch(&s, user.id, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    if cur.archived {
        return Err(AppError::BadRequest(
            "Restore this envelope before moving money into it.".into(),
        ));
    }
    if b.amount_minor < 0 && cur.remaining_minor + b.amount_minor < 0 {
        return Err(AppError::BadRequest(
            "You can only take back what's still unspent in the envelope.".into(),
        ));
    }
    let note = b
        .note
        .map(|n| n.trim().chars().take(200).collect::<String>())
        .filter(|n| !n.is_empty());
    sqlx::query("INSERT INTO envelope_moves (envelope_id, amount_minor, made_on, note) VALUES ($1,$2,$3,$4)")
        .bind(id).bind(b.amount_minor).bind(b.made_on.unwrap_or(today)).bind(note)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(fetch(&s, user.id, Some(id)).await?.remove(0)))
}

#[derive(Deserialize)]
struct Transfer {
    from: Uuid,
    to: Uuid,
    amount_minor: i64,
}

async fn transfer(
    State(s): State<AppState>,
    user: AuthUser,
    Json(b): Json<Transfer>,
) -> AppResult<Json<Overview>> {
    if b.from == b.to || b.amount_minor <= 0 || b.amount_minor > MAX_MINOR {
        return Err(AppError::BadRequest(
            "Pick two different envelopes and an amount above zero.".into(),
        ));
    }
    let (today, _) = crate::insights::today_for(&s, user.id).await?;
    // Lock both envelopes in a fixed (id) order so concurrent moves can't deadlock or overdraw.
    let mut tx = s.db.begin().await?;
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM envelopes WHERE id = ANY($1) AND user_id = $2 ORDER BY id FOR UPDATE",
    )
    .bind(vec![b.from, b.to])
    .bind(user.id)
    .fetch_all(&mut *tx)
    .await?;
    if locked.len() != 2 {
        return Err(AppError::NotFound);
    }
    let from = fetch(&s, user.id, Some(b.from))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    let to = fetch(&s, user.id, Some(b.to))
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    if from.archived || to.archived {
        return Err(AppError::BadRequest(
            "Archived envelopes can't take part in a move.".into(),
        ));
    }
    if from.remaining_minor < b.amount_minor {
        return Err(AppError::BadRequest(
            "That's more than the source envelope has left.".into(),
        ));
    }
    for (id, amt) in [(b.from, -b.amount_minor), (b.to, b.amount_minor)] {
        sqlx::query("INSERT INTO envelope_moves (envelope_id, amount_minor, made_on, note) VALUES ($1,$2,$3,'Moved between envelopes')")
            .bind(id).bind(amt).bind(today).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    overview(State(s), user).await
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/envelopes", get(overview).post(create))
        .route("/envelopes/transfer", post(transfer))
        .route(
            "/envelopes/{id}",
            axum::routing::patch(update).delete(remove),
        )
        .route("/envelopes/{id}/allocate", post(allocate))
}
