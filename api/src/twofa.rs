//! Optional TOTP two-factor sign-in (AUTH-12) for accounts that have a password.
//! Accounts that sign in only through a provider rely on that provider's own protection.

use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use uuid::Uuid;

use crate::{
    auth::{self, AuthUser},
    error::{AppError, AppResult},
    jobs::{self, JobResult},
    AppState,
};

const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0);
    for &b in data {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((buf >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let (mut buf, mut bits) = (0u32, 0);
    let mut out = vec![];
    for c in s.bytes().filter(|c| *c != b' ' && *c != b'=') {
        let v = ALPHABET.iter().position(|a| *a == c.to_ascii_uppercase())? as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            out.push((buf >> (bits - 8)) as u8);
            bits -= 8;
        }
    }
    Some(out)
}

fn hotp(secret: &[u8], counter: u64) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("hmac accepts any key length");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let o = (h[19] & 0xf) as usize;
    let n = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]);
    n % 1_000_000
}

fn now_step() -> i64 {
    chrono::Utc::now().timestamp() / 30
}

/// The step a code is valid for (within one step either side of now), if any.
fn matching_step(secret: &[u8], code: &str, now: i64) -> Option<i64> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: u32 = code.parse().ok()?;
    (now - 1..=now + 1).find(|s| hotp(secret, *s as u64) == n)
}

fn new_recovery_code() -> String {
    let mut b = [0u8; 5];
    rand::rngs::OsRng.fill_bytes(&mut b);
    let h = hex::encode(b);
    format!("{}-{}", &h[..5], &h[5..])
}

/// True when the code is a valid authenticator code (not yet used) or an unused recovery code.
/// Consumes whichever it matched.
pub(crate) async fn check_code(state: &AppState, user_id: Uuid, code: &str) -> AppResult<bool> {
    let row: (Option<String>, i64) =
        sqlx::query_as("SELECT totp_secret, totp_last_step FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.db)
            .await?;
    if let Some(secret) = row.0.as_deref().and_then(base32_decode) {
        if let Some(step) = matching_step(&secret, code, now_step()) {
            // A code works once: the step must be newer than the last accepted one.
            let ok = sqlx::query(
                "UPDATE users SET totp_last_step = $2 WHERE id = $1 AND totp_last_step < $2",
            )
            .bind(user_id)
            .bind(step)
            .execute(&state.db)
            .await?
            .rows_affected()
                == 1;
            return Ok(ok);
        }
    }
    let norm = code.trim().to_lowercase();
    let used = sqlx::query(
        "UPDATE recovery_codes SET used_at = now() WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL",
    )
    .bind(user_id)
    .bind(auth::hash_token(&norm))
    .execute(&state.db)
    .await?
    .rows_affected()
        == 1;
    Ok(used)
}

#[derive(Serialize)]
struct Setup {
    secret: String,
    otpauth_uri: String,
}

async fn require_password_account(state: &AppState, user: &AuthUser) -> AppResult<(String, bool)> {
    let (email, has_pw, enabled): (String, bool, bool) = sqlx::query_as(
        "SELECT email, password_hash IS NOT NULL, totp_enabled FROM users WHERE id = $1",
    )
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    if !has_pw {
        return Err(AppError::BadRequest(
            "two-factor is for accounts with a password. Your sign-in provider protects this account".into(),
        ));
    }
    Ok((email, enabled))
}

/// Two-factor can only be enrolled on a confirmed address, so nobody can pre-register someone else's email and arm a secret on it.
async fn require_verified(state: &AppState, user: &AuthUser) -> AppResult<()> {
    let verified: bool = sqlx::query_scalar("SELECT email_verified FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    if !verified {
        return Err(AppError::BadRequest(
            "Please verify your email address before turning on two-factor. Use the confirmation link we sent you, or request a new one from Settings".into(),
        ));
    }
    Ok(())
}

async fn setup(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Setup>> {
    require_verified(&state, &user).await?;
    let (email, enabled) = require_password_account(&state, &user).await?;
    if enabled {
        return Err(AppError::Conflict(
            "two-factor is already on. Turn it off first to set it up again".into(),
        ));
    }
    let mut raw = [0u8; 20];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let secret = base32_encode(&raw);
    sqlx::query("UPDATE users SET totp_secret = $2, totp_last_step = 0 WHERE id = $1")
        .bind(user.id)
        .bind(&secret)
        .execute(&state.db)
        .await?;
    let uri = format!(
        "otpauth://totp/Penny%20Pilot:{}?secret={secret}&issuer=Penny%20Pilot&algorithm=SHA1&digits=6&period=30",
        email.replace('@', "%40").replace('+', "%2B")
    );
    Ok(Json(Setup {
        secret,
        otpauth_uri: uri,
    }))
}

#[derive(Deserialize)]
struct CodeReq {
    code: String,
}

#[derive(Serialize)]
struct Enabled {
    recovery_codes: Vec<String>,
}

async fn enable(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<CodeReq>,
) -> AppResult<Json<Enabled>> {
    require_verified(&state, &user).await?;
    let (email, enabled) = require_password_account(&state, &user).await?;
    if enabled {
        return Err(AppError::Conflict("two-factor is already on".into()));
    }
    let secret: Option<String> = sqlx::query_scalar("SELECT totp_secret FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    let secret = secret
        .as_deref()
        .and_then(base32_decode)
        .ok_or_else(|| AppError::BadRequest("start setup first".into()))?;
    let Some(step) = matching_step(&secret, &req.code, now_step()) else {
        return Err(AppError::BadRequest(
            "that code doesn't match. Check the clock on your phone and try the next code".into(),
        ));
    };
    let codes: Vec<String> = (0..10).map(|_| new_recovery_code()).collect();
    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE users SET totp_enabled = TRUE, totp_last_step = $2 WHERE id = $1")
        .bind(user.id)
        .bind(step)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    for c in &codes {
        sqlx::query("INSERT INTO recovery_codes (user_id, code_hash) VALUES ($1,$2)")
            .bind(user.id)
            .bind(auth::hash_token(c))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    auth::log_event(&state, Some(user.id), &email, "2fa_enabled", &headers).await;
    Ok(Json(Enabled {
        recovery_codes: codes,
    }))
}

#[derive(Deserialize)]
struct DisableReq {
    password: String,
}

const LINK_HOURS: i32 = 1;

/// Asks for a one-hour link that switches two-factor off to be mailed. Needs the password, never a code, so a lost phone
/// isn't a lockout.
async fn send_disable_link(state: &AppState, user_id: Uuid) -> AppResult<()> {
    if state.config.mail.is_none() {
        return Err(AppError::BadRequest(
            "This server can't send email yet, so it can't send the link. Ask your administrator to reset two-factor for you.".into(),
        ));
    }
    if jobs::asked_lately(&state.db, "2fa email", user_id).await? >= 3 {
        return Err(AppError::TooManyRequests);
    }
    jobs::add(&state.db, "2fa email", user_id, None).await?;
    Ok(())
}

/// The job: makes a link and mails it.
pub(crate) async fn mail_disable_link(state: &AppState, user_id: Uuid) -> JobResult {
    let Some(mail) = state.config.mail.clone() else {
        return Ok(());
    };
    let user: Option<(String, String)> =
        sqlx::query_as("SELECT email, display_name FROM users WHERE id = $1 AND totp_enabled")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    let Some((email, name)) = user else {
        return Ok(());
    };
    let token = auth::new_token();
    sqlx::query("INSERT INTO two_factor_disables (token_hash, user_id, expires_at) VALUES ($1,$2, now() + make_interval(hours => $3))")
        .bind(auth::hash_token(&token))
        .bind(user_id)
        .bind(LINK_HOURS)
        .execute(&state.db)
        .await?;
    let link = format!(
        "{}/disable-2fa?token={token}",
        state.config.public_url.trim_end_matches('/')
    );
    let body = format!(
        "Hi {name},\n\nSomeone who knows your password asked to turn off two-factor sign-in on your Penny Pilot account. If that was you, open this link:\n{link}\n\nIt works once, for {LINK_HOURS} hour. If it wasn't you, ignore this email, nothing changes, and consider changing your password.\n"
    );
    mail.send_later(&email, "Turn off two-factor on Penny Pilot", body)
        .await
}

async fn disable(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<DisableReq>,
) -> AppResult<Json<serde_json::Value>> {
    let (email, enabled) = require_password_account(&state, &user).await?;
    if !enabled {
        return Err(AppError::BadRequest("two-factor isn't on".into()));
    }
    let hash: String = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    if !auth::check_password_guarded(&state, &headers, user.id, req.password, hash).await? {
        auth::log_event(
            &state,
            Some(user.id),
            &email,
            "2fa_disable_failed",
            &headers,
        )
        .await;
        return Err(AppError::BadRequest("that password isn't right".into()));
    }
    send_disable_link(&state, user.id).await?;
    auth::log_event(&state, Some(user.id), &email, "2fa_disable_link", &headers).await;
    Ok(Json(serde_json::json!({ "sent": true })))
}

#[derive(Deserialize)]
struct LostReq {
    email: String,
    password: String,
}

/// Signed-out version for someone who lost their authenticator: password in, link out. Same answer whatever happens.
async fn lost(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LostReq>,
) -> AppResult<Json<serde_json::Value>> {
    let email = req.email.trim().to_lowercase();
    let row: Option<(Uuid, Option<String>, bool)> = sqlx::query_as(
        "SELECT id, password_hash, totp_enabled FROM users WHERE email = $1 AND disabled_at IS NULL",
    )
    .bind(&email)
    .fetch_optional(&state.db)
    .await?;
    if let Some((id, Some(hash), true)) = row {
        // Wrong passwords feed the same lockout as sign-in. Every outcome (wrong password, locked, no mail
        // server, hourly cap) answers identically, so this can't be used to probe the account.
        match auth::check_password_guarded(&state, &headers, id, req.password, hash).await {
            Ok(true) => {
                if send_disable_link(&state, id).await.is_ok() {
                    auth::log_event(&state, Some(id), &email, "2fa_disable_link", &headers).await;
                }
            }
            Ok(false) => {
                auth::log_event(&state, Some(id), &email, "2fa_lost_failed", &headers).await;
            }
            Err(_) => {}
        }
    } else {
        // Burn comparable time so unknown addresses look the same.
        let _ = auth::verify_password(req.password, (*state.dummy_hash).clone()).await;
    }
    Ok(Json(serde_json::json!({ "sent": true })))
}

#[derive(Deserialize)]
struct ConfirmReq {
    token: String,
}

async fn confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ConfirmReq>,
) -> AppResult<Json<serde_json::Value>> {
    let uid: Option<Uuid> = sqlx::query_scalar(
        "DELETE FROM two_factor_disables WHERE token_hash = $1 AND expires_at > now() RETURNING user_id",
    )
    .bind(auth::hash_token(req.token.trim()))
    .fetch_optional(&state.db)
    .await?;
    let Some(uid) = uid else {
        return Err(AppError::BadRequest(
            "This link has expired or was already used. Ask for a new one from the sign-in screen."
                .into(),
        ));
    };
    reset(&state, uid).await?;
    sqlx::query("DELETE FROM two_factor_disables WHERE user_id = $1")
        .bind(uid)
        .execute(&state.db)
        .await?;
    let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(&state.db)
        .await?;
    auth::log_event(&state, Some(uid), &email, "2fa_disabled", &headers).await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Switches two-factor off and forgets its secret and recovery codes (also used by administrators).
pub(crate) async fn reset(state: &AppState, user_id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE users SET totp_enabled = FALSE, totp_secret = NULL, totp_last_step = 0 WHERE id = $1")
        .bind(user_id)
        .execute(&state.db)
        .await?;
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = $1")
        .bind(user_id)
        .execute(&state.db)
        .await?;
    Ok(())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/me/2fa/setup", post(setup))
        .route("/me/2fa/enable", post(enable))
        .route("/me/2fa/disable", post(disable))
        .route("/auth/2fa/lost", post(lost))
        .route("/auth/2fa/disable-confirm", post(confirm))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_vectors() {
        // RFC 4226 appendix D, secret "12345678901234567890".
        let secret = b"12345678901234567890";
        assert_eq!(hotp(secret, 0), 755224);
        assert_eq!(hotp(secret, 1), 287082);
        assert_eq!(hotp(secret, 9), 520489);
    }

    #[test]
    fn base32_round_trips() {
        let raw = [
            1u8, 2, 3, 250, 251, 252, 0, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 255, 128, 64,
        ];
        assert_eq!(base32_decode(&base32_encode(&raw)).unwrap(), raw);
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
    }

    #[test]
    fn code_window_is_one_step_either_side() {
        let secret = b"12345678901234567890";
        let code = format!("{:06}", hotp(secret, 100));
        assert_eq!(matching_step(secret, &code, 100), Some(100));
        assert_eq!(matching_step(secret, &code, 101), Some(100));
        assert_eq!(matching_step(secret, &code, 103), None);
        assert_eq!(matching_step(secret, "12345", 100), None);
    }
}
