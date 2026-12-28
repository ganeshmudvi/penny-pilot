//! Password reset by email, and the administrator's "send a test email" button.

use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    admin::require_admin,
    auth::{self, AuthUser},
    error::{AppError, AppResult},
    jobs::{self, JobResult},
    AppState,
};

const VALID_MINUTES: i32 = 60;

#[derive(Deserialize)]
struct ForgotReq {
    email: String,
}

/// Always answers the same way, so it can't be used to discover which emails have accounts.
async fn forgot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ForgotReq>,
) -> AppResult<Json<serde_json::Value>> {
    let ok = Json(serde_json::json!({ "ok": true }));
    if state.config.mail.is_none() {
        return Ok(ok);
    }
    let email = req.email.trim().to_lowercase();
    let user: Option<Uuid> = sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = $1")
        .bind(&email)
        .fetch_optional(&state.db)
        .await?;
    let Some(user_id) = user else {
        return Ok(ok);
    };
    // At most three links per hour per person.
    if jobs::asked_lately(&state.db, "reset email", user_id).await? >= 3 {
        return Ok(ok);
    }
    // Sent as a job so the response time doesn't reveal whether the account exists.
    jobs::add(&state.db, "reset email", user_id, None).await?;
    auth::log_event(
        &state,
        Some(user_id),
        &email,
        "password_reset_requested",
        &headers,
    )
    .await;
    Ok(ok)
}

/// The job: makes a link and mails it.
pub(crate) async fn mail_link(state: &AppState, user_id: Uuid) -> JobResult {
    let Some(mail) = state.config.mail.clone() else {
        return Ok(());
    };
    let user: Option<(String, String)> =
        sqlx::query_as("SELECT email, display_name FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    let Some((email, name)) = user else {
        return Ok(());
    };
    let token = auth::new_token();
    sqlx::query(
        "INSERT INTO password_resets (token_hash, user_id, expires_at) VALUES ($1,$2, now() + make_interval(mins => $3))",
    )
    .bind(auth::hash_token(&token))
    .bind(user_id)
    .bind(VALID_MINUTES)
    .execute(&state.db)
    .await?;
    let link = format!(
        "{}/reset-password?token={token}",
        state.config.public_url.trim_end_matches('/')
    );
    let body = format!(
        "Hi {name},\n\nSomeone (hopefully you) asked to reset the password on your Penny Pilot account.\n\nChoose a new password here (the link works for {VALID_MINUTES} minutes, once):\n{link}\n\nIf this wasn't you, ignore this email. Your password stays as it is.\n"
    );
    mail.send_later(&email, "Reset your Penny Pilot password", body)
        .await
}

#[derive(Deserialize)]
struct ResetReq {
    token: String,
    new_password: String,
}

async fn reset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ResetReq>,
) -> AppResult<Json<serde_json::Value>> {
    if req.new_password.len() < 8 || req.new_password.len() > 256 {
        return Err(AppError::BadRequest(
            "password must be 8 to 256 characters".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "UPDATE password_resets r SET used_at = now() FROM users u
         WHERE r.token_hash = $1 AND r.used_at IS NULL AND r.expires_at > now() AND u.id = r.user_id
         RETURNING u.id, u.email",
    )
    .bind(auth::hash_token(req.token.trim()))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((user_id, email)) = row else {
        return Err(AppError::BadRequest(
            "this reset link has expired or was already used. Ask for a new one".into(),
        ));
    };
    let hash = auth::hash_password(req.new_password).await?;
    // A reset on an address that was never confirmed may be the real owner taking it back from a pre-registration:
    // drop everything the earlier holder could have planted (linked sign-ins, two-factor, tokens).
    let was_verified: bool = sqlx::query_scalar("SELECT email_verified FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    if !was_verified {
        auth::wipe_unverified_footholds(&mut tx, user_id).await?;
    }
    sqlx::query(
        "UPDATE users SET password_hash = $2, must_change_password = FALSE, failed_logins = 0, locked_until = NULL WHERE id = $1",
    )
    .bind(user_id)
    .bind(hash)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM known_devices WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE sessions SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE password_resets SET used_at = now() WHERE user_id = $1 AND used_at IS NULL",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::tokens::revoke_all(&state, user_id).await?;
    auth::log_event(&state, Some(user_id), &email, "password_reset", &headers).await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Sends a short message to the administrator's own address, to check the SMTP settings.
async fn test_email(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    require_admin(&state, &user).await?;
    let Some(mail) = state.config.mail.clone() else {
        return Err(AppError::BadRequest(
            "email isn't set up yet. Fill in the SMTP settings in api/.env and restart the API"
                .into(),
        ));
    };
    let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    mail.send(
        &email,
        "Penny Pilot test email",
        "If you can read this, email from Penny Pilot works.\n".into(),
    )
    .await
    .map_err(|e| {
        tracing::error!("test email failed: {e}");
        AppError::BadRequest(format!(
            "the mail server refused the message ({})",
            e.chars().take(160).collect::<String>()
        ))
    })?;
    Ok(Json(serde_json::json!({ "sent_to": email })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/forgot", post(forgot))
        .route("/auth/reset", post(reset))
        .route("/admin/test-email", post(test_email))
}
