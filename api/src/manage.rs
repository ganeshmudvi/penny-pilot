//! What the app remembers for people and used to keep to itself: tags, the category rules learned from imports, and
//! deleted transactions.

use axum::{
    extract::{Path, Query, State},
    routing::{get, patch},
    Json, Router,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    txns::normalize_tags,
    AppState,
};

// ---------- Tags ----------

#[derive(Serialize, FromRow)]
struct Tag {
    id: Uuid,
    name: String,
    /// How many transactions carry it.
    count: i64,
}

async fn tags(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Tag>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT g.id, g.name, (SELECT count(*) FROM transaction_tags tt JOIN transactions t ON t.id = tt.transaction_id
                AND t.deleted_at IS NULL WHERE tt.tag_id = g.id) AS count FROM tags g WHERE g.user_id = $1 ORDER BY g.name",
        )
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

#[derive(Deserialize)]
struct Rename {
    name: String,
}

/// Renames a tag. With the name of another one, the two become one.
async fn rename_tag(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<Rename>,
) -> AppResult<Json<serde_json::Value>> {
    let name = normalize_tags(&[req.name])?
        .pop()
        .ok_or_else(|| AppError::BadRequest("type a name for the tag".into()))?;
    let mut tx = state.db.begin().await?;
    sqlx::query_scalar::<_, Uuid>("SELECT id FROM tags WHERE id = $1 AND user_id = $2 FOR UPDATE")
        .bind(id)
        .bind(user.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    let other: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM tags WHERE user_id = $1 AND name = $2 AND id <> $3 FOR UPDATE",
    )
    .bind(user.id)
    .bind(&name)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(other) = other {
        sqlx::query(
            "INSERT INTO transaction_tags (transaction_id, tag_id) SELECT transaction_id, $2 FROM transaction_tags WHERE tag_id = $1
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(other)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM tags WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query("UPDATE tags SET name = $2 WHERE id = $1")
            .bind(id)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(
        serde_json::json!({ "name": name, "merged": other.is_some() }),
    ))
}

async fn delete_tag(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let n = sqlx::query("DELETE FROM tags WHERE id = $1 AND user_id = $2")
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

// ---------- Category rules ----------

#[derive(Serialize, FromRow)]
struct CategoryRule {
    id: Uuid,
    /// Found anywhere in a statement's text, in any case.
    pattern: String,
    category_id: Uuid,
    category_name: String,
    kind: String,
}

const RULES: &str = "SELECT r.id, r.pattern, r.category_id, c.name AS category_name, c.kind
     FROM category_rules r JOIN categories c ON c.id = r.category_id";

async fn rules(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<CategoryRule>>> {
    Ok(Json(
        sqlx::query_as(&format!("{RULES} WHERE r.user_id = $1 ORDER BY r.pattern"))
            .bind(user.id)
            .fetch_all(&state.db)
            .await?,
    ))
}

#[derive(Deserialize)]
struct RuleIn {
    pattern: String,
    category_id: Uuid,
}

async fn save_rule(
    state: &AppState,
    user: Uuid,
    id: Option<Uuid>,
    req: RuleIn,
) -> AppResult<Json<CategoryRule>> {
    let pattern = req
        .pattern
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if !(3..=200).contains(&pattern.chars().count()) {
        return Err(AppError::BadRequest(
            "type 3 to 200 letters that the bank prints for this payee, for example swiggy".into(),
        ));
    }
    let mine: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND user_id = $2)",
    )
    .bind(req.category_id)
    .bind(user)
    .fetch_one(&state.db)
    .await?;
    if !mine {
        return Err(AppError::BadRequest("choose a category".into()));
    }
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM category_rules WHERE user_id = $1 AND pattern = $2 AND id IS DISTINCT FROM $3)",
    )
    .bind(user)
    .bind(&pattern)
    .bind(id)
    .fetch_one(&state.db)
    .await?;
    if taken {
        return Err(AppError::Conflict(format!(
            "There is already a rule for “{pattern}”. Change that one instead."
        )));
    }
    let saved: Option<Uuid> = match id {
        Some(id) => {
            sqlx::query_scalar("UPDATE category_rules SET pattern = $3, category_id = $4 WHERE id = $1 AND user_id = $2 RETURNING id")
                .bind(id)
                .bind(user)
                .bind(&pattern)
                .bind(req.category_id)
                .fetch_optional(&state.db)
                .await?
        }
        None => {
            sqlx::query_scalar("INSERT INTO category_rules (user_id, pattern, category_id) VALUES ($1,$2,$3) RETURNING id")
                .bind(user)
                .bind(&pattern)
                .bind(req.category_id)
                .fetch_optional(&state.db)
                .await?
        }
    };
    Ok(Json(
        sqlx::query_as(&format!("{RULES} WHERE r.id = $1"))
            .bind(saved.ok_or(AppError::NotFound)?)
            .fetch_one(&state.db)
            .await?,
    ))
}

async fn create_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<RuleIn>,
) -> AppResult<Json<CategoryRule>> {
    save_rule(&state, user.id, None, req).await
}

async fn update_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<RuleIn>,
) -> AppResult<Json<CategoryRule>> {
    save_rule(&state, user.id, Some(id), req).await
}

async fn delete_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let n = sqlx::query("DELETE FROM category_rules WHERE id = $1 AND user_id = $2")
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

// ---------- Deleted transactions ----------

#[derive(Deserialize)]
struct DeletedQuery {
    #[serde(default)]
    offset: i64,
}

#[derive(Serialize, FromRow)]
struct Deleted {
    id: Uuid,
    kind: String,
    transfer_dir: Option<String>,
    amount_minor: i64,
    currency: String,
    occurred_on: NaiveDate,
    payee: Option<String>,
    account_name: String,
    category_name: Option<String>,
    deleted_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct DeletedPage {
    items: Vec<Deleted>,
    more: bool,
}

const PAGE: usize = 50;

/// What the user deleted, newest first. A transfer is there once. Entries that went with an undone import or a changed
/// plan aren't: those come back by doing it again.
async fn deleted(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<DeletedQuery>,
) -> AppResult<Json<DeletedPage>> {
    let mut items: Vec<Deleted> = sqlx::query_as(
        "SELECT t.id, t.kind, t.transfer_dir, t.amount_minor, t.currency, t.occurred_on, t.payee, a.name AS account_name,
                c.name AS category_name, t.deleted_at
         FROM transactions t JOIN accounts a ON a.id = t.account_id LEFT JOIN categories c ON c.id = t.category_id
         WHERE t.user_id = $1 AND t.deleted_at IS NOT NULL
           AND (SELECT h.action FROM transaction_history h WHERE h.transaction_id = t.id ORDER BY h.id DESC LIMIT 1) = 'delete'
           AND NOT EXISTS (SELECT 1 FROM transactions o WHERE o.transfer_pair_id = t.transfer_pair_id AND o.id <> t.id
                AND o.deleted_at = t.deleted_at AND t.transfer_dir = 'in')
         ORDER BY t.deleted_at DESC, t.id LIMIT $2 OFFSET $3",
    )
    .bind(user.id)
    .bind(PAGE as i64 + 1)
    .bind(q.offset.max(0))
    .fetch_all(&state.db)
    .await?;
    let more = items.len() > PAGE;
    items.truncate(PAGE);
    Ok(Json(DeletedPage { items, more }))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/tags/usage", get(tags))
        .route("/tags/{id}", patch(rename_tag).delete(delete_tag))
        .route("/category-rules", get(rules).post(create_rule))
        .route(
            "/category-rules/{id}",
            patch(update_rule).delete(delete_rule),
        )
        .route("/transactions/deleted", get(deleted))
}
