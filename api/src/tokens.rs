//! Access and refresh tokens for mobile and API clients (AUTH-13).
//! Browsers keep using the HttpOnly cookie; these never touch provider tokens. Access tokens last 15 minutes.
//! Refresh tokens last 60 days and rotate on every use: presenting an old one again revokes the whole device.

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::{self, Auth, AuthUser, LoginReq, Profile},
    error::{AppError, AppResult},
    AppState,
};

const ACCESS_MINUTES: i32 = 15;
const REFRESH_DAYS: i32 = 60;

#[derive(Serialize)]
struct Pair {
    token_type: &'static str,
    access_token: String,
    refresh_token: String,
    /// Seconds until the access token expires.
    expires_in: i32,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TokenResp {
    Tokens { tokens: Pair, user: Box<Profile> },
    Challenge { two_factor_required: bool },
}

async fn issue(
    state: &AppState,
    user_id: Uuid,
    family: Uuid,
    device: Option<&str>,
) -> AppResult<Pair> {
    let access = auth::new_token();
    let refresh = auth::new_token();
    for (kind, tok, secs) in [
        ("access", &access, ACCESS_MINUTES * 60),
        ("refresh", &refresh, REFRESH_DAYS * 86400),
    ] {
        sqlx::query(
            "INSERT INTO api_tokens (user_id, family_id, kind, token_hash, device_name, expires_at)
             VALUES ($1,$2,$3,$4,$5, now() + make_interval(secs => $6::int))",
        )
        .bind(user_id)
        .bind(family)
        .bind(kind)
        .bind(auth::hash_token(tok))
        .bind(device)
        .bind(secs)
        .execute(&state.db)
        .await?;
    }
    Ok(Pair {
        token_type: "Bearer",
        access_token: access,
        refresh_token: refresh,
        expires_in: ACCESS_MINUTES * 60,
    })
}

#[derive(Deserialize)]
struct TokenReq {
    email: String,
    password: String,
    code: Option<String>,
    /// Shown in the list of signed-in devices, e.g. "Pixel 8".
    device_name: Option<String>,
}

async fn token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TokenReq>,
) -> AppResult<Json<TokenResp>> {
    let device = req
        .device_name
        .as_deref()
        .map(|d| d.trim().chars().take(80).collect::<String>())
        .filter(|d| !d.is_empty());
    let login = LoginReq {
        email: req.email,
        password: req.password,
        code: req.code,
    };
    match auth::authenticate(&state, &headers, login).await? {
        Auth::Challenge => Ok(Json(TokenResp::Challenge {
            two_factor_required: true,
        })),
        Auth::User(id) => {
            auth::ensure_enabled(&state, id).await?;
            let tokens = issue(&state, id, Uuid::new_v4(), device.as_deref()).await?;
            let user = Box::new(auth::load_profile(&state, id).await?);
            Ok(Json(TokenResp::Tokens { tokens, user }))
        }
    }
}

#[derive(Deserialize)]
struct RefreshReq {
    refresh_token: String,
}

async fn refresh(
    State(state): State<AppState>,
    Json(req): Json<RefreshReq>,
) -> AppResult<Json<Pair>> {
    let hash = auth::hash_token(req.refresh_token.trim());
    let mut tx = state.db.begin().await?;
    let row: Option<(Uuid, Uuid, Option<String>, bool, bool)> = sqlx::query_as(
        "SELECT user_id, family_id, device_name, revoked_at IS NOT NULL, expires_at < now()
         FROM api_tokens WHERE token_hash = $1 AND kind = 'refresh' FOR UPDATE",
    )
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((user_id, family, device, revoked, expired)) = row else {
        return Err(AppError::Unauthorized);
    };
    if revoked {
        // An old refresh token came back: someone may have copied it. Sign that device out entirely.
        sqlx::query(
            "UPDATE api_tokens SET revoked_at = COALESCE(revoked_at, now()) WHERE family_id = $1",
        )
        .bind(family)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Err(AppError::Unauthorized);
    }
    if expired {
        return Err(AppError::Unauthorized);
    }
    sqlx::query("UPDATE api_tokens SET revoked_at = now() WHERE token_hash = $1")
        .bind(&hash)
        .execute(&mut *tx)
        .await?;
    // Old access tokens of this device stop working with the rotation.
    sqlx::query("UPDATE api_tokens SET revoked_at = now() WHERE family_id = $1 AND kind = 'access' AND revoked_at IS NULL")
        .bind(family)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    auth::ensure_enabled(&state, user_id).await?;
    Ok(Json(
        issue(&state, user_id, family, device.as_deref()).await?,
    ))
}

async fn revoke(
    State(state): State<AppState>,
    Json(req): Json<RefreshReq>,
) -> AppResult<Json<serde_json::Value>> {
    sqlx::query(
        "UPDATE api_tokens SET revoked_at = COALESCE(revoked_at, now())
         WHERE family_id = (SELECT family_id FROM api_tokens WHERE token_hash = $1)",
    )
    .bind(auth::hash_token(req.refresh_token.trim()))
    .execute(&state.db)
    .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// The user an unexpired, unrevoked access token belongs to.
pub(crate) async fn user_from_bearer(state: &AppState, token: &str) -> AppResult<Option<Uuid>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "UPDATE api_tokens SET last_used_at = CASE WHEN last_used_at IS NULL OR last_used_at < now() - interval '1 minute' THEN now() ELSE last_used_at END
         WHERE token_hash = $1 AND kind = 'access' AND revoked_at IS NULL AND expires_at > now()
         RETURNING user_id",
    )
    .bind(auth::hash_token(token))
    .fetch_optional(&state.db)
    .await?;
    Ok(id)
}

/// Signs every device out (password changes, resets, administrator actions).
pub(crate) async fn revoke_all(state: &AppState, user_id: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE api_tokens SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .execute(&state.db)
    .await?;
    Ok(())
}

/// Housekeeping: forget tokens that expired or were revoked more than a week ago.
pub async fn purge(state: &AppState) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM api_tokens WHERE expires_at < now() - interval '7 days' OR revoked_at < now() - interval '7 days'",
    )
    .execute(&state.db)
    .await?;
    // Housekeeping for the other short-lived tables (kept a week so the hourly send caps still see recent rows).
    for q in [
        "DELETE FROM sessions WHERE expires_at < now() - interval '7 days' OR revoked_at < now() - interval '7 days'",
        "DELETE FROM known_devices WHERE last_used_at < now() - interval '365 days'",
        "DELETE FROM password_resets WHERE expires_at < now() - interval '7 days'",
        "DELETE FROM email_verifications WHERE expires_at < now() - interval '7 days'",
        "DELETE FROM two_factor_disables WHERE expires_at < now() - interval '7 days'",
        "DELETE FROM notifications WHERE read_at IS NOT NULL AND read_at < now() - interval '90 days'",
    ] {
        sqlx::query(q).execute(&state.db).await?;
    }
    Ok(())
}

#[derive(Serialize, FromRow)]
struct Device {
    id: Uuid,
    device_name: Option<String>,
    signed_in_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
}

async fn devices(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Device>>> {
    Ok(Json(
        sqlx::query_as::<_, Device>(
            "SELECT family_id AS id, max(device_name) AS device_name, min(created_at) AS signed_in_at, max(last_used_at) AS last_used_at
             FROM api_tokens WHERE user_id = $1 AND revoked_at IS NULL AND expires_at > now()
             GROUP BY family_id ORDER BY max(created_at) DESC",
        )
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

async fn sign_out_device(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let n = sqlx::query("UPDATE api_tokens SET revoked_at = now() WHERE family_id = $1 AND user_id = $2 AND revoked_at IS NULL")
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

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/token", post(token))
        .route("/auth/token/refresh", post(refresh))
        .route("/auth/token/revoke", post(revoke))
        .route("/me/devices", get(devices))
        .route("/me/devices/{id}", delete(sign_out_device))
}
