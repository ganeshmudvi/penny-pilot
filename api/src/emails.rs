//! Email verification and emailed reminders (a short digest of new in-app notifications).

use std::collections::BTreeMap;

use axum::{extract::State, routing::post, Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    auth::{self, AuthUser},
    error::{AppError, AppResult},
    AppState,
};

const VALID_HOURS: i32 = 48;

/// Mails a verification link. Quietly does nothing when email isn't configured or the address is already verified.
pub(crate) async fn send_verification(state: &AppState, user_id: Uuid) -> AppResult<()> {
    let Some(mail) = state.config.mail.clone() else {
        return Ok(());
    };
    let row: Option<(String, String, bool)> =
        sqlx::query_as("SELECT email, display_name, email_verified FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    let Some((email, name, verified)) = row else {
        return Ok(());
    };
    if verified {
        return Ok(());
    }
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM email_verifications WHERE user_id = $1 AND created_at > now() - interval '1 hour'",
    )
    .bind(user_id)
    .fetch_one(&state.db)
    .await?;
    if recent >= 3 {
        return Err(AppError::TooManyRequests);
    }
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
    tokio::spawn(async move {
        if let Err(e) = mail
            .send(&email, "Confirm your Penny Pilot email", body)
            .await
        {
            tracing::error!("verification email failed: {e}");
        }
    });
    Ok(())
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

/// One email per person listing their new reminders and alerts. Only verified addresses that haven't opted out.
pub async fn send_pending_digests(state: &AppState) -> AppResult<()> {
    let Some(mail) = state.config.mail.clone() else {
        return Ok(());
    };
    // Claim first (mark emailed in the same statement that reads them), so an overlapping run can't send a duplicate.
    let mut rows: Vec<(Uuid, Uuid, String, String, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "UPDATE notifications n SET emailed_at = now() FROM users u
         WHERE u.id = n.user_id AND n.emailed_at IS NULL AND u.email_verified AND u.email_notifications
           AND u.disabled_at IS NULL AND n.created_at > now() - interval '2 days'
         RETURNING n.id, n.user_id, u.email, u.display_name, n.message, n.created_at",
    )
    .fetch_all(&state.db)
    .await?;
    rows.sort_by_key(|r| (r.1, r.5));
    let rows = rows.into_iter().map(|(a, b, c, d, e, _)| (a, b, c, d, e));
    let mut by_user: BTreeMap<Uuid, (String, String, Vec<Uuid>, Vec<String>)> = BTreeMap::new();
    for (id, uid, email, name, msg) in rows {
        let e = by_user.entry(uid).or_insert((email, name, vec![], vec![]));
        e.2.push(id);
        e.3.push(msg);
    }
    let base = state.config.public_url.trim_end_matches('/').to_string();
    for (email, name, ids, msgs) in by_user.into_values() {
        let list = msgs
            .iter()
            .map(|m| format!("  • {m}"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = format!(
            "Hi {name},\n\n{list}\n\nOpen Penny Pilot: {base}\n\nYou can turn these emails off in Settings.\n"
        );
        let subject = if msgs.len() == 1 {
            msgs[0].clone()
        } else {
            format!("{} updates from Penny Pilot", msgs.len())
        };
        match mail
            .send(&email, &subject.chars().take(120).collect::<String>(), body)
            .await
        {
            Ok(()) => {}
            Err(e) => {
                tracing::error!("reminder email failed: {e}");
                // Give them back so the next run tries again (they age out after two days).
                sqlx::query("UPDATE notifications SET emailed_at = NULL WHERE id = ANY($1)")
                    .bind(&ids)
                    .execute(&state.db)
                    .await?;
            }
        }
    }
    Ok(())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/verify-email", post(verify))
        .route("/me/verify-email", post(resend))
}
