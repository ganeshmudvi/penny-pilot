//! Administration (SET-2): users, system health and the audit trail. Every route here is administrators only.

use std::sync::OnceLock;
use std::time::Instant;

use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, patch, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    admin::require_admin,
    auth::{self, AuthUser},
    error::{AppError, AppResult},
    AppState,
};

static STARTED: OnceLock<Instant> = OnceLock::new();

fn temp_password() -> String {
    // No look-alike characters (0/O, 1/l/I) so it can be read out or typed from a message.
    const CH: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut b = [0u8; 14];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter()
        .map(|x| CH[*x as usize % CH.len()] as char)
        .collect()
}

async fn actor_email(state: &AppState, user: &AuthUser) -> AppResult<String> {
    Ok(sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?)
}

async fn audit(
    state: &AppState,
    actor: &str,
    target: Uuid,
    target_email: &str,
    action: &str,
    headers: &HeaderMap,
) {
    auth::log_event(
        state,
        Some(target),
        target_email,
        &format!("admin:{action} by {actor}"),
        headers,
    )
    .await;
}

// ---------- Overview ----------

#[derive(Serialize)]
struct Overview {
    users_total: i64,
    users_active_30d: i64,
    users_new_7d: i64,
    admins: i64,
    disabled: i64,
    accounts: i64,
    transactions: i64,
    db_ok: bool,
    db_size_bytes: i64,
    uptime_seconds: u64,
    version: &'static str,
    email_enabled: bool,
    providers: Vec<String>,
    failed_logins_24h: i64,
    /// Work waiting for longer than it should, and given up on in the last day.
    jobs_late: i64,
    jobs_failed_24h: i64,
    /// None where backups don't run.
    last_backup: Option<BackupRun>,
    last_good_backup_at: Option<DateTime<Utc>>,
    last_fx_update: Option<String>,
}

#[derive(Serialize, FromRow)]
struct BackupRun {
    finished_at: DateTime<Utc>,
    ok: bool,
    size_bytes: Option<i64>,
    detail: Option<String>,
}

async fn overview(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Overview>> {
    require_admin(&state, &user).await?;
    let c = |q: &'static str| {
        let db = state.db.clone();
        async move { sqlx::query_scalar::<_, i64>(q).fetch_one(&db).await }
    };
    let last_fx: Option<String> = sqlx::query_scalar("SELECT max(as_of)::text FROM exchange_rates")
        .fetch_one(&state.db)
        .await
        .unwrap_or(None);
    Ok(Json(Overview {
        users_total: c("SELECT count(*) FROM users").await?,
        users_active_30d: c("SELECT count(DISTINCT user_id) FROM auth_events WHERE event = 'login' AND created_at > now() - interval '30 days'").await?,
        users_new_7d: c("SELECT count(*) FROM users WHERE created_at > now() - interval '7 days'").await?,
        admins: c("SELECT count(*) FROM users WHERE is_admin").await?,
        disabled: c("SELECT count(*) FROM users WHERE disabled_at IS NOT NULL").await?,
        accounts: c("SELECT count(*) FROM accounts").await?,
        transactions: c("SELECT count(*) FROM transactions WHERE deleted_at IS NULL").await?,
        db_ok: c("SELECT 1::bigint").await.is_ok(),
        db_size_bytes: c("SELECT pg_database_size(current_database())").await.unwrap_or(0),
        uptime_seconds: STARTED.get().map_or(0, |s| s.elapsed().as_secs()),
        version: env!("CARGO_PKG_VERSION"),
        email_enabled: state.config.mail.is_some(),
        providers: state.config.providers.iter().map(|p| p.display_name()).collect(),
        failed_logins_24h: c("SELECT count(*) FROM auth_events WHERE event IN ('login_failed','login_2fa_failed') AND created_at > now() - interval '24 hours'").await?,
        jobs_late: c("SELECT count(*) FROM jobs WHERE finished_at IS NULL AND (attempts > 1 OR run_at < now() - interval '5 minutes')").await?,
        jobs_failed_24h: c("SELECT count(*) FROM jobs WHERE failed AND finished_at > now() - interval '24 hours'").await?,
        last_backup: sqlx::query_as(
            "SELECT finished_at, ok, size_bytes, detail FROM backup_runs ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&state.db)
        .await?,
        last_good_backup_at: sqlx::query_scalar(
            "SELECT max(finished_at) FROM backup_runs WHERE ok",
        )
        .fetch_one(&state.db)
        .await?,
        last_fx_update: last_fx,
    }))
}

// ---------- Users ----------

#[derive(Serialize, FromRow)]
struct UserRow {
    id: Uuid,
    email: String,
    display_name: String,
    is_admin: bool,
    disabled: bool,
    email_verified: bool,
    totp_enabled: bool,
    has_password: bool,
    must_change_password: bool,
    created_at: DateTime<Utc>,
    last_login_at: Option<DateTime<Utc>>,
    providers: Vec<String>,
    transactions: i64,
}

const USER_SELECT: &str = "SELECT u.id, u.email, u.display_name, u.is_admin, (u.disabled_at IS NOT NULL) AS disabled,
        u.email_verified, u.totp_enabled, (u.password_hash IS NOT NULL) AS has_password, u.must_change_password, u.created_at,
        (SELECT max(e.created_at) FROM auth_events e WHERE e.user_id = u.id AND e.event = 'login') AS last_login_at,
        COALESCE((SELECT array_agg(DISTINCT i.provider) FROM auth_identities i WHERE i.user_id = u.id), '{}') AS providers,
        (SELECT count(*) FROM transactions t WHERE t.user_id = u.id AND t.deleted_at IS NULL) AS transactions
     FROM users u";

#[derive(Deserialize)]
struct ListQuery {
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Serialize)]
struct UserList {
    total: i64,
    items: Vec<UserRow>,
}

async fn list_users(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<UserList>> {
    require_admin(&state, &user).await?;
    let pat = q.q.as_deref().map(|s| {
        format!(
            "%{}%",
            s.trim()
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        )
    });
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users u WHERE $1::text IS NULL OR u.email ILIKE $1 OR u.display_name ILIKE $1",
    )
    .bind(&pat)
    .fetch_one(&state.db)
    .await?;
    let items = sqlx::query_as::<_, UserRow>(&format!(
        "{USER_SELECT} WHERE $1::text IS NULL OR u.email ILIKE $1 OR u.display_name ILIKE $1
         ORDER BY u.created_at DESC, u.id LIMIT $2 OFFSET $3"
    ))
    .bind(&pat)
    .bind(q.limit.unwrap_or(50).clamp(1, 200))
    .bind(q.offset.unwrap_or(0).max(0))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(UserList { total, items }))
}

async fn one(state: &AppState, id: Uuid) -> AppResult<UserRow> {
    sqlx::query_as::<_, UserRow>(&format!("{USER_SELECT} WHERE u.id = $1"))
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or(AppError::NotFound)
}

#[derive(Deserialize)]
struct CreateUser {
    email: String,
    display_name: String,
    is_admin: Option<bool>,
}

#[derive(Serialize)]
struct Created {
    user: UserRow,
    /// Shown once. The person must choose their own at first sign-in.
    temporary_password: String,
}

async fn create_user(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(req): Json<CreateUser>,
) -> AppResult<Json<Created>> {
    require_admin(&state, &user).await?;
    let email = req.email.trim().to_lowercase();
    if !auth::valid_email(&email) {
        return Err(AppError::BadRequest(
            "that doesn't look like an email address".into(),
        ));
    }
    let name = req.display_name.trim().to_string();
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::BadRequest(
            "display name must be 1 to 100 characters".into(),
        ));
    }
    let pw = temp_password();
    let hash = auth::hash_password(pw.clone()).await?;
    let mut tx = state.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, display_name, password_hash, is_admin, must_change_password) VALUES ($1,$2,$3,$4,TRUE) RETURNING id",
    )
    .bind(&email)
    .bind(&name)
    .bind(hash)
    .bind(req.is_admin.unwrap_or(false))
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match AppError::from(e) {
        AppError::Conflict(_) => AppError::Conflict("someone with this email already has an account".into()),
        other => other,
    })?;
    auth::seed_categories(&mut tx, id).await?;
    tx.commit().await?;
    let actor = actor_email(&state, &user).await?;
    audit(&state, &actor, id, &email, "created", &headers).await;
    Ok(Json(Created {
        user: one(&state, id).await?,
        temporary_password: pw,
    }))
}

#[derive(Deserialize)]
struct PatchUser {
    is_admin: Option<bool>,
    disabled: Option<bool>,
}

/// Refuses anything that would leave the server with no active administrator.
async fn ensure_another_admin(state: &AppState, target: Uuid) -> AppResult<()> {
    let others: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE is_admin AND disabled_at IS NULL AND id <> $1",
    )
    .bind(target)
    .fetch_one(&state.db)
    .await?;
    if others == 0 {
        return Err(AppError::BadRequest(
            "that would leave nobody in charge. Make someone else an administrator first".into(),
        ));
    }
    Ok(())
}

async fn patch_user(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(req): Json<PatchUser>,
) -> AppResult<Json<UserRow>> {
    require_admin(&state, &user).await?;
    let target = one(&state, id).await?;
    let actor = actor_email(&state, &user).await?;
    if id == user.id && (req.disabled == Some(true) || req.is_admin == Some(false)) {
        return Err(AppError::BadRequest(
            "you can't disable or demote yourself here. Ask another administrator".into(),
        ));
    }
    if target.is_admin && (req.disabled == Some(true) || req.is_admin == Some(false)) {
        ensure_another_admin(&state, id).await?;
    }
    if let Some(a) = req.is_admin {
        sqlx::query("UPDATE users SET is_admin = $2 WHERE id = $1")
            .bind(id)
            .bind(a)
            .execute(&state.db)
            .await?;
        audit(
            &state,
            &actor,
            id,
            &target.email,
            if a { "made_admin" } else { "removed_admin" },
            &headers,
        )
        .await;
    }
    if let Some(d) = req.disabled {
        sqlx::query("UPDATE users SET disabled_at = CASE WHEN $2 THEN COALESCE(disabled_at, now()) ELSE NULL END WHERE id = $1")
            .bind(id)
            .bind(d)
            .execute(&state.db)
            .await?;
        if d {
            sqlx::query(
                "UPDATE sessions SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
            )
            .bind(id)
            .execute(&state.db)
            .await?;
            crate::tokens::revoke_all(&state, id).await?;
        }
        audit(
            &state,
            &actor,
            id,
            &target.email,
            if d { "disabled" } else { "enabled" },
            &headers,
        )
        .await;
    }
    Ok(Json(one(&state, id).await?))
}

#[derive(Serialize)]
struct TempPw {
    temporary_password: String,
}

async fn reset_password(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> AppResult<Json<TempPw>> {
    require_admin(&state, &user).await?;
    let target = one(&state, id).await?;
    if id == user.id {
        return Err(AppError::BadRequest(
            "change your own password in Settings".into(),
        ));
    }
    let pw = temp_password();
    let hash = auth::hash_password(pw.clone()).await?;
    sqlx::query("UPDATE users SET password_hash = $2, must_change_password = TRUE, failed_logins = 0, locked_until = NULL WHERE id = $1")
        .bind(id)
        .bind(hash)
        .execute(&state.db)
        .await?;
    sqlx::query("DELETE FROM known_devices WHERE user_id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    sqlx::query("UPDATE sessions SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL")
        .bind(id)
        .execute(&state.db)
        .await?;
    crate::tokens::revoke_all(&state, id).await?;
    let actor = actor_email(&state, &user).await?;
    audit(
        &state,
        &actor,
        id,
        &target.email,
        "reset_password",
        &headers,
    )
    .await;
    Ok(Json(TempPw {
        temporary_password: pw,
    }))
}

async fn reset_two_factor(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> AppResult<Json<UserRow>> {
    require_admin(&state, &user).await?;
    let target = one(&state, id).await?;
    crate::twofa::reset(&state, id).await?;
    let actor = actor_email(&state, &user).await?;
    audit(&state, &actor, id, &target.email, "reset_2fa", &headers).await;
    Ok(Json(one(&state, id).await?))
}

async fn revoke_sessions(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    require_admin(&state, &user).await?;
    let target = one(&state, id).await?;
    let n = sqlx::query(
        "UPDATE sessions SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(id)
    .execute(&state.db)
    .await?
    .rows_affected();
    crate::tokens::revoke_all(&state, id).await?;
    let actor = actor_email(&state, &user).await?;
    audit(
        &state,
        &actor,
        id,
        &target.email,
        "signed_out_everywhere",
        &headers,
    )
    .await;
    Ok(Json(serde_json::json!({ "revoked": n })))
}

#[derive(Deserialize)]
struct DeleteUser {
    confirm_email: String,
}

async fn delete_user(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(req): Json<DeleteUser>,
) -> AppResult<Json<serde_json::Value>> {
    require_admin(&state, &user).await?;
    let target = one(&state, id).await?;
    if id == user.id {
        return Err(AppError::BadRequest(
            "delete your own account from Settings instead".into(),
        ));
    }
    if req.confirm_email.trim().to_lowercase() != target.email {
        return Err(AppError::BadRequest(
            "type the person's email exactly to confirm".into(),
        ));
    }
    if target.is_admin {
        ensure_another_admin(&state, id).await?;
    }
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await?;
    let actor = actor_email(&state, &user).await?;
    auth::log_event(
        &state,
        None,
        &target.email,
        &format!("admin:deleted_user by {actor}"),
        &headers,
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------- Audit trail ----------

#[derive(Serialize, FromRow)]
struct AuditRow {
    id: i64,
    email: Option<String>,
    event: String,
    ip: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct AuditQuery {
    kind: Option<String>,
    limit: Option<i64>,
    before: Option<i64>,
}

async fn audit_log(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<AuditQuery>,
) -> AppResult<Json<Vec<AuditRow>>> {
    require_admin(&state, &user).await?;
    // kind: "admin" (administrator actions), "failed" (failures), or everything.
    let filter = match q.kind.as_deref() {
        Some("admin") => "event LIKE 'admin:%'",
        Some("failed") => "event LIKE '%failed%' OR event = 'login_locked'",
        _ => "TRUE",
    };
    let rows = sqlx::query_as::<_, AuditRow>(&format!(
        "SELECT id, email, event, ip, created_at FROM auth_events
         WHERE ({filter}) AND ($1::bigint IS NULL OR id < $1) ORDER BY id DESC LIMIT $2"
    ))
    .bind(q.before)
    .bind(q.limit.unwrap_or(50).clamp(1, 200))
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows))
}

pub fn routes() -> Router<AppState> {
    STARTED.get_or_init(Instant::now);
    Router::new()
        .route("/admin/overview", get(overview))
        .route("/admin/latency", get(crate::latency::report))
        .route("/admin/users", get(list_users).post(create_user))
        .route("/admin/users/{id}", patch(patch_user).delete(delete_user))
        .route("/admin/users/{id}/reset-password", post(reset_password))
        .route("/admin/users/{id}/reset-2fa", post(reset_two_factor))
        .route("/admin/users/{id}/sign-out", post(revoke_sessions))
        .route("/admin/audit", get(audit_log))
}
