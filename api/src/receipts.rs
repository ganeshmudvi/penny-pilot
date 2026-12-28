//! TXN-8: receipt attachments. Files are checked by their first bytes (never the client's claim),
//! served back with a locked-down type so an uploaded file can't run as a page.

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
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

const MAX_BYTES: usize = 6 * 1024 * 1024;
const MAX_PER_TXN: i64 = 8;

fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else if b.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else {
        None
    }
}

#[derive(Serialize, FromRow)]
struct Receipt {
    id: Uuid,
    filename: String,
    content_type: String,
    size_bytes: i32,
}

async fn owns_txn(s: &AppState, uid: Uuid, id: Uuid) -> AppResult<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM transactions WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL)",
    )
    .bind(id)
    .bind(uid)
    .fetch_one(&s.db)
    .await?;
    if ok {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

async fn list(
    State(s): State<AppState>,
    user: AuthUser,
    Path(txn): Path<Uuid>,
) -> AppResult<Json<Vec<Receipt>>> {
    owns_txn(&s, user.id, txn).await?;
    Ok(Json(
        sqlx::query_as("SELECT id, filename, content_type, size_bytes FROM receipts WHERE transaction_id = $1 AND user_id = $2 ORDER BY created_at")
            .bind(txn)
            .bind(user.id)
            .fetch_all(&s.db)
            .await?,
    ))
}

#[derive(Deserialize)]
struct UploadQ {
    name: Option<String>,
}

async fn upload(
    State(s): State<AppState>,
    user: AuthUser,
    Path(txn): Path<Uuid>,
    Query(q): Query<UploadQ>,
    body: Bytes,
) -> AppResult<(StatusCode, Json<Receipt>)> {
    owns_txn(&s, user.id, txn).await?;
    if body.is_empty() {
        return Err(AppError::BadRequest(
            "That file is empty. Pick the photo or PDF again.".into(),
        ));
    }
    let Some(ctype) = sniff(&body) else {
        return Err(AppError::BadRequest(
            "Receipts can be JPEG, PNG or WebP photos, or PDFs. That file looks like something else.".into(),
        ));
    };
    let (body, ctype) = crate::photo::shrink(body, ctype).await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM receipts WHERE transaction_id = $1")
        .bind(txn)
        .fetch_one(&s.db)
        .await?;
    if n >= MAX_PER_TXN {
        return Err(AppError::BadRequest(format!(
            "A transaction can hold {MAX_PER_TXN} receipts. Remove one to add another."
        )));
    }
    let used: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(size_bytes), 0)::bigint FROM receipts WHERE user_id = $1",
    )
    .bind(user.id)
    .fetch_one(&s.db)
    .await?;
    if used + body.len() as i64 > s.config.receipt_quota_bytes {
        return Err(AppError::BadRequest(format!(
            "You've reached your receipt storage limit ({} MB). Remove some older receipts to make room.",
            s.config.receipt_quota_bytes / (1024 * 1024)
        )));
    }
    let name: String = q
        .name
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control() && !"/\\\"".contains(*c))
        .take(100)
        .collect();
    let name = if name.trim().is_empty() {
        "receipt".to_string()
    } else {
        name.trim().to_string()
    };
    let name = match name.rsplit_once('.') {
        Some((stem, ext))
            if ctype == "image/webp" && ["jpg", "jpeg", "png"].contains(&&*ext.to_lowercase()) =>
        {
            format!("{stem}.webp")
        }
        _ => name,
    };
    // Where the bytes go is decided here, by RECEIPTS_STORAGE; each row remembers its own home.
    let (storage, key, data): (&str, Option<String>, Option<&[u8]>) = match &s.config.s3 {
        Some(s3) => {
            let key = format!("{}/{}", user.id, Uuid::new_v4());
            s3.put(&s.http, &key, body.to_vec()).await.map_err(|e| {
                tracing::error!("receipt upload to storage failed: {e}");
                AppError::BadRequest(
                    "The receipt store isn't answering right now. Try again in a moment.".into(),
                )
            })?;
            ("s3", Some(key), None)
        }
        None => ("db", None, Some(body.as_ref())),
    };
    let row = sqlx::query_as(
        "INSERT INTO receipts (user_id, transaction_id, filename, content_type, size_bytes, data, storage, object_key) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
         RETURNING id, filename, content_type, size_bytes",
    )
    .bind(user.id)
    .bind(txn)
    .bind(name)
    .bind(ctype)
    .bind(body.len() as i32)
    .bind(data)
    .bind(storage)
    .bind(&key)
    .fetch_one(&s.db)
    .await?;
    Ok((StatusCode::CREATED, Json(row)))
}

async fn fetch(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    #[allow(clippy::type_complexity)]
    let row: Option<(String, String, Option<Vec<u8>>, Option<String>)> = sqlx::query_as(
        "SELECT filename, content_type, data, object_key FROM receipts WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&s.db)
    .await?;
    let (name, ctype, data, key) = row.ok_or(AppError::NotFound)?;
    let data = match (data, key) {
        (Some(d), _) => d,
        (None, Some(k)) => {
            let s3 = s.config.s3.as_ref().ok_or_else(|| {
                AppError::BadRequest(
                    "This receipt lives in object storage, which this server isn't configured to use right now.".into(),
                )
            })?;
            s3.get(&s.http, &k).await.map_err(|e| {
                tracing::error!("receipt fetch failed: {e}");
                AppError::BadRequest(
                    "The receipt store isn't answering right now. Try again in a moment.".into(),
                )
            })?
        }
        _ => return Err(AppError::NotFound),
    };
    let mut h = HeaderMap::new();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&ctype)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; sandbox",
        ),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!(
        "inline; filename=\"{}\"",
        name.replace(|c: char| !c.is_ascii() || c == '"', "_")
    )) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok((h, data).into_response())
}

async fn remove(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query("DELETE FROM receipts WHERE id = $1 AND user_id = $2")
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

/// Removes bucket objects whose receipt rows were deleted (a trigger queues them in `receipt_garbage`).
pub async fn sweep(s: &AppState) -> AppResult<()> {
    let Some(s3) = &s.config.s3 else {
        return Ok(());
    };
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT object_key FROM receipt_garbage ORDER BY queued_at LIMIT 200")
            .fetch_all(&s.db)
            .await?;
    for k in keys {
        match s3.delete(&s.http, &k).await {
            Ok(()) => {
                sqlx::query("DELETE FROM receipt_garbage WHERE object_key = $1")
                    .bind(&k)
                    .execute(&s.db)
                    .await?;
            }
            Err(e) => tracing::error!("receipt object cleanup failed: {e}"),
        }
    }
    Ok(())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/transactions/{id}/receipts",
            get(list)
                .post(upload)
                .layer(DefaultBodyLimit::max(MAX_BYTES + 1024)),
        )
        .route("/receipts/{id}", get(fetch).merge(delete(remove)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_real_types_only() {
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff(b"%PDF-1.7"), Some("application/pdf"));
        assert_eq!(sniff(b"<html><script>"), None);
        assert_eq!(sniff(b"<svg xmlns"), None);
    }
}
