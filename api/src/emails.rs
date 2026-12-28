//! Email verification and emailed reminders (a short digest of new in-app notifications).

use axum::{extract::State, routing::post, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    auth::{self, AuthUser},
    error::{AppError, AppResult},
    jobs::{self, JobResult},
    AppState,
};

const VALID_HOURS: i32 = 48;

/// Asks for a verification link to be mailed. Quietly does nothing when email isn't configured or the address is already
/// verified.
pub(crate) async fn send_verification(state: &AppState, user_id: Uuid) -> AppResult<()> {
    if state.config.mail.is_none() {
        return Ok(());
    }
    let verified: Option<bool> =
        sqlx::query_scalar("SELECT email_verified FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    if verified != Some(false) {
        return Ok(());
    }
    if jobs::asked_lately(&state.db, "verify email", user_id).await? >= 3 {
        return Err(AppError::TooManyRequests);
    }
    jobs::add(&state.db, "verify email", user_id, None).await?;
    Ok(())
}

/// The job: makes a link and mails it.
pub(crate) async fn mail_verification(state: &AppState, user_id: Uuid) -> JobResult {
    let Some(mail) = state.config.mail.clone() else {
        return Ok(());
    };
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT email, display_name FROM users WHERE id = $1 AND NOT email_verified",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;
    let Some((email, name)) = row else {
        return Ok(());
    };
    let token = auth::new_token();
    sqlx::query(
        "INSERT INTO email_verifications (token_hash, user_id, email, expires_at) VALUES ($1,$2,$3, now() + make_interval(hours => $4))",
    )
    .bind(auth::hash_token(&token))
    .bind(user_id)
    .bind(&email)
    .bind(VALID_HOURS)
    .execute(&state.db)
    .await?;
    let link = format!(
        "{}/verify-email?token={token}",
        state.config.public_url.trim_end_matches('/')
    );
    let body = format!(
        "Hi {name},\n\nConfirm this is your email address so Penny Pilot can send you reminders and password resets:\n{link}\n\nThe link works for {VALID_HOURS} hours. If you didn't create an account, ignore this email.\n"
    );
    mail.send_later(&email, "Confirm your Penny Pilot email", body)
        .await
}

#[derive(Deserialize)]
struct VerifyReq {
    token: String,
}

async fn verify(
    State(state): State<AppState>,
    Json(req): Json<VerifyReq>,
) -> AppResult<Json<serde_json::Value>> {
    // Only counts if the address is still the one the link was sent to.
    let mut tx = state.db.begin().await?;
    let done: Option<Uuid> = sqlx::query_scalar(
        "WITH t AS (
           UPDATE email_verifications v SET used_at = now()
           FROM users u
           WHERE v.token_hash = $1 AND v.used_at IS NULL AND v.expires_at > now()
             AND u.id = v.user_id AND u.email = v.email
           RETURNING v.user_id)
         UPDATE users SET email_verified = TRUE WHERE id IN (SELECT user_id FROM t) AND NOT email_verified RETURNING id",
    )
    .bind(auth::hash_token(req.token.trim()))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(uid) = done else {
        return Err(AppError::BadRequest(
            "this confirmation link has expired or was already used. Request a new one from Settings".into(),
        ));
    };
    // Confirming an address that was open until now: forget anything an earlier holder could have attached.
    auth::wipe_unverified_footholds(&mut tx, uid).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn resend(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    if state.config.mail.is_none() {
        return Err(AppError::BadRequest(
            "email isn't set up on this server".into(),
        ));
    }
    send_verification(&state, user.id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// What someone hasn't been emailed about yet. Only verified addresses that haven't opted out.
const UNSENT: &str = "FROM notifications n JOIN users u ON u.id = n.user_id
     WHERE n.emailed_at IS NULL AND u.email_verified AND u.email_notifications AND u.disabled_at IS NULL
       AND n.created_at > now() - interval '2 days'";

/// Adds a job for everyone with new reminders and alerts.
pub async fn plan_digests(state: &AppState) -> AppResult<()> {
    if state.config.mail.is_none() {
        return Ok(());
    }
    sqlx::query(&format!(
        "INSERT INTO jobs (kind, user_id, dedupe_key)
         SELECT DISTINCT 'digest', n.user_id, 'digest:' || n.user_id {UNSENT}
         ON CONFLICT (dedupe_key) WHERE finished_at IS NULL DO NOTHING"
    ))
    .execute(&state.db)
    .await?;
    Ok(())
}

/// The job: one email listing a person's new reminders and alerts.
pub async fn mail_digest(state: &AppState, user_id: Uuid) -> JobResult {
    let Some(mail) = state.config.mail.clone() else {
        return Ok(());
    };
    let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(&format!(
        "SELECT n.id, n.message, u.email, u.display_name {UNSENT} AND n.user_id = $1 ORDER BY n.created_at"
    ))
    .bind(user_id)
    .fetch_all(&state.db)
    .await?;
    let Some((_, first, email, name)) = rows.first() else {
        return Ok(());
    };
    let list = rows
        .iter()
        .map(|r| format!("  • {}", r.1))
        .collect::<Vec<_>>()
        .join("\n");
    let base = state.config.public_url.trim_end_matches('/');
    let body = format!(
        "Hi {name},\n\n{list}\n\nOpen Penny Pilot: {base}\n\nYou can turn these emails off in Settings.\n"
    );
    let subject = if rows.len() == 1 {
        first.clone()
    } else {
        format!("{} updates from Penny Pilot", rows.len())
    };
    mail.send_later(email, &subject.chars().take(120).collect::<String>(), body)
        .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    sqlx::query("UPDATE notifications SET emailed_at = now() WHERE id = ANY($1)")
        .bind(ids)
        .execute(&state.db)
        .await?;
    Ok(())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/verify-email", post(verify))
        .route("/me/verify-email", post(resend))
}
