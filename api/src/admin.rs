//! Instance settings (sign-up and local-login switches), the user's own data export, account deletion and
//! the transactions CSV export.

use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
    Json, Router,
};
use axum_extra::extract::cookie::CookieJar;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::accounts::SIGNED_AMOUNT;
use crate::{
    auth::{self, AuthUser},
    error::{AppError, AppResult},
    AppState,
};

pub async fn setting_bool(state: &AppState, key: &str, default: bool) -> bool {
    sqlx::query_scalar::<_, String>("SELECT value FROM app_settings WHERE key = $1")
        .bind(key)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .map(|v| v == "true")
        .unwrap_or(default)
}

pub async fn signup_enabled(state: &AppState) -> bool {
    setting_bool(state, "signup_enabled", true).await
}

pub async fn local_login_enabled(state: &AppState) -> bool {
    setting_bool(state, "local_login_enabled", true).await
}

#[derive(Serialize)]
struct PublicConfig {
    signup_enabled: bool,
    local_login_enabled: bool,
    /// Whether the server can send email (shows the "Forgot password?" link).
    email_enabled: bool,
}

async fn public_config(State(state): State<AppState>) -> Json<PublicConfig> {
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&state.db)
        .await
        .unwrap_or(1);
    Json(PublicConfig {
        // A fresh install must always be able to create its first (admin) account.
        signup_enabled: users == 0 || signup_enabled(&state).await,
        local_login_enabled: local_login_enabled(&state).await,
        email_enabled: state.config.mail.is_some(),
    })
}

pub(crate) async fn require_admin(state: &AppState, user: &AuthUser) -> AppResult<()> {
    let admin: bool = sqlx::query_scalar("SELECT is_admin FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    if admin {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "Only an administrator can do that.".into(),
        ))
    }
}

#[derive(Serialize)]
struct AdminSettings {
    signup_enabled: bool,
    local_login_enabled: bool,
    providers_configured: usize,
    email_enabled: bool,
    /// Each provider with the exact redirect URL to register at the provider's console.
    providers: Vec<ProviderRow>,
}

#[derive(Serialize)]
struct ProviderRow {
    id: String,
    name: String,
    kind: String,
    redirect_uri: String,
}

async fn get_settings(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<AdminSettings>> {
    require_admin(&state, &user).await?;
    Ok(Json(AdminSettings {
        signup_enabled: signup_enabled(&state).await,
        local_login_enabled: local_login_enabled(&state).await,
        providers_configured: state.config.providers.len(),
        email_enabled: state.config.mail.is_some(),
        providers: state
            .config
            .providers
            .iter()
            .map(|p| ProviderRow {
                id: p.id.clone(),
                name: p.display_name(),
                kind: p.kind.clone(),
                redirect_uri: crate::oauth::redirect_uri(&state, p),
            })
            .collect(),
    }))
}

#[derive(Deserialize)]
struct SettingsPatch {
    signup_enabled: Option<bool>,
    local_login_enabled: Option<bool>,
}

async fn put_setting(state: &AppState, key: &str, v: bool) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO app_settings (key, value) VALUES ($1,$2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
    )
    .bind(key)
    .bind(if v { "true" } else { "false" })
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn patch_settings(
    State(state): State<AppState>,
    user: AuthUser,
    Json(p): Json<SettingsPatch>,
) -> AppResult<Json<AdminSettings>> {
    require_admin(&state, &user).await?;
    if p.local_login_enabled == Some(false) && state.config.providers.is_empty() {
        return Err(AppError::BadRequest(
            "No sign-in provider is configured, so turning off password sign-in would lock everyone out. Set up a provider first."
                .into(),
        ));
    }
    if let Some(v) = p.signup_enabled {
        put_setting(&state, "signup_enabled", v).await?;
    }
    if let Some(v) = p.local_login_enabled {
        put_setting(&state, "local_login_enabled", v).await?;
    }
    get_settings(State(state), user).await
}

// ---------- Export and deletion ----------

async fn export_data(State(state): State<AppState>, user: AuthUser) -> AppResult<Response> {
    let doc: serde_json::Value = sqlx::query_scalar(&format!(
        "SELECT jsonb_build_object(
            'exported_at', now(),
            'profile', (SELECT jsonb_build_object('id', u.id, 'email', u.email, 'display_name', u.display_name,
                'is_admin', u.is_admin, 'email_verified', u.email_verified, 'base_currency', u.base_currency,
                'locale', u.locale, 'timezone', u.timezone, 'date_format', u.date_format,
                'first_day_of_week', u.first_day_of_week, 'email_notifications', u.email_notifications,
                'two_factor_enabled', u.totp_enabled, 'created_at', u.created_at) FROM users u WHERE u.id = $1),
            'accounts', COALESCE((SELECT jsonb_agg(to_jsonb(a) || jsonb_build_object('balance_minor', a.opening_balance_minor
                + COALESCE((SELECT sum({SIGNED_AMOUNT}) FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0))) FROM accounts a WHERE a.user_id = $1), '[]'),
            'categories', COALESCE((SELECT jsonb_agg(to_jsonb(c)) FROM categories c WHERE c.user_id = $1), '[]'),
            'transactions', COALESCE((SELECT jsonb_agg(to_jsonb(t) || jsonb_build_object('tags',
                COALESCE((SELECT jsonb_agg(g.name) FROM transaction_tags tt JOIN tags g ON g.id = tt.tag_id WHERE tt.transaction_id = t.id), '[]'),
                'splits', COALESCE((SELECT jsonb_agg(jsonb_build_object('category_id', sp.category_id, 'amount_minor', sp.amount_minor)
                    ORDER BY sp.amount_minor DESC, sp.id) FROM transaction_splits sp WHERE sp.transaction_id = t.id), '[]')))
                FROM transactions t WHERE t.user_id = $1 AND t.deleted_at IS NULL), '[]'),
            'imports', COALESCE((SELECT jsonb_agg(to_jsonb(ib) ORDER BY ib.created_at) FROM import_batches ib WHERE ib.user_id = $1 AND ib.status <> 'staged'), '[]'),
            'category_rules', COALESCE((SELECT jsonb_agg(to_jsonb(cr)) FROM category_rules cr WHERE cr.user_id = $1), '[]'),
            'investment_plans', COALESCE((SELECT jsonb_agg(to_jsonb(ip)) FROM investment_plans ip WHERE ip.user_id = $1), '[]'),
            'loans', COALESCE((SELECT jsonb_agg(to_jsonb(ln)) FROM loans ln WHERE ln.user_id = $1), '[]'),
            'envelopes', COALESCE((SELECT jsonb_agg(to_jsonb(en)) FROM envelopes en WHERE en.user_id = $1), '[]'),
            'saved_reports', COALESCE((SELECT jsonb_agg(to_jsonb(sr)) FROM saved_reports sr WHERE sr.user_id = $1), '[]'),
            'budgets', COALESCE((SELECT jsonb_agg(to_jsonb(b)) FROM budgets b WHERE b.user_id = $1), '[]'),
            'recurring_rules', COALESCE((SELECT jsonb_agg(to_jsonb(r)) FROM recurring_rules r WHERE r.user_id = $1), '[]'),
            'subscriptions', COALESCE((SELECT jsonb_agg(to_jsonb(s)) FROM subscriptions s WHERE s.user_id = $1), '[]'),
            'goals', COALESCE((SELECT jsonb_agg(to_jsonb(g) || jsonb_build_object('contributions',
                COALESCE((SELECT jsonb_agg(to_jsonb(gc)) FROM goal_contributions gc WHERE gc.goal_id = g.id), '[]')))
                FROM goals g WHERE g.user_id = $1), '[]'),
            'holdings', COALESCE((SELECT jsonb_agg(to_jsonb(h) || jsonb_build_object('values',
                COALESCE((SELECT jsonb_agg(to_jsonb(hv)) FROM holding_values hv WHERE hv.holding_id = h.id), '[]')))
                FROM holdings h WHERE h.user_id = $1), '[]'),
            'linked_sign_ins', COALESCE((SELECT jsonb_agg(jsonb_build_object('provider', i.provider, 'email', i.email, 'linked_at', i.created_at))
                FROM auth_identities i WHERE i.user_id = $1), '[]')
         )"
    ))
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    let body = serde_json::to_vec_pretty(&doc).map_err(|e| AppError::Internal(e.to_string()))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"penny-pilot-export.json\"".to_string(),
            ),
        ],
        body,
    )
        .into_response())
}

#[derive(Deserialize)]
struct DeleteReq {
    password: Option<String>,
    /// Must be the word DELETE.
    confirm: String,
}

async fn delete_account(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    jar: CookieJar,
    Json(req): Json<DeleteReq>,
) -> AppResult<(CookieJar, StatusCode)> {
    if req.confirm != "DELETE" {
        return Err(AppError::BadRequest(
            "Type DELETE to confirm. This permanently removes your account and everything in it."
                .into(),
        ));
    }
    let (hash, is_admin): (Option<String>, bool) =
        sqlx::query_as("SELECT password_hash, is_admin FROM users WHERE id = $1")
            .bind(user.id)
            .fetch_one(&state.db)
            .await?;
    if let Some(h) = hash {
        let ok = match req.password {
            Some(p) => auth::check_password_guarded(&state, &headers, user.id, p, h).await?,
            None => false,
        };
        if !ok {
            return Err(AppError::BadRequest(
                "That password isn't right, so the account was not deleted.".into(),
            ));
        }
    }
    if is_admin {
        let others: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE id <> $1")
            .bind(user.id)
            .fetch_one(&state.db)
            .await?;
        let admins: i64 =
            sqlx::query_scalar("SELECT count(*) FROM users WHERE is_admin AND id <> $1")
                .bind(user.id)
                .fetch_one(&state.db)
                .await?;
        if others > 0 && admins == 0 {
            return Err(AppError::BadRequest(
                "You're the only administrator and other people use this server. Make someone else an admin first, or remove the other accounts.".into(),
            ));
        }
    }
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(user.id)
        .execute(&state.db)
        .await?;
    Ok((
        auth::forget_session(&state, &headers, jar),
        StatusCode::NO_CONTENT,
    ))
}

// ---------- Transactions CSV ----------

#[derive(Deserialize)]
struct CsvQuery {
    /// One row for each transfer, like the list on screen, rather than one for each account it touches.
    #[serde(default)]
    as_listed: bool,
}

/// Cells starting with = + - @ are executed as formulas by spreadsheets; neutralise them.
fn csv_cell(s: &str) -> String {
    let mut v = s.replace(['\r', '\n'], " ");
    if v.starts_with(['=', '+', '-', '@', '\t']) {
        v.insert(0, '\'');
    }
    if v.contains([',', '"']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v
    }
}

async fn export_csv(
    State(state): State<AppState>,
    user: AuthUser,
    Query(shape): Query<CsvQuery>,
    Query(q): Query<crate::txns::ListQuery>,
) -> AppResult<Response> {
    #[derive(sqlx::FromRow)]
    struct CsvRow {
        occurred_on: NaiveDate,
        kind: String,
        account: String,
        category: Option<String>,
        payee: Option<String>,
        note: Option<String>,
        tags: Vec<String>,
        amount: String,
        currency: String,
    }
    let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT t.occurred_on, t.kind, a.name AS account, c.name AS category, t.payee, t.note,
                COALESCE((SELECT array_agg(g.name ORDER BY g.name) FROM transaction_tags tt JOIN tags g ON g.id = tt.tag_id WHERE tt.transaction_id = t.id), '{}') AS tags,
                to_char((CASE t.kind WHEN 'income' THEN t.amount_minor WHEN 'expense' THEN -t.amount_minor
                                     ELSE CASE t.transfer_dir WHEN 'in' THEN t.amount_minor ELSE -t.amount_minor END END)::numeric
                        / power(10, cu.minor_digits), 'FM999999999999990.' || repeat('0', cu.minor_digits::int)) AS amount,
                t.currency
         FROM transactions t JOIN accounts a ON a.id = t.account_id JOIN currencies cu ON cu.code = t.currency
         LEFT JOIN categories c ON c.id = t.category_id",
    );
    crate::txns::push_filter(&mut qb, user.id, &q, !shape.as_listed)?;
    qb.push(" ORDER BY t.occurred_on, t.created_at");
    let rows: Vec<CsvRow> = qb.build_query_as().fetch_all(&state.db).await?;
    let mut out = String::from("Date,Type,Account,Category,Payee,Note,Tags,Amount,Currency\r\n");
    for r in rows {
        let amount = r.amount.trim_end_matches('.').to_string();
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{}\r\n",
            r.occurred_on,
            r.kind,
            csv_cell(&r.account),
            csv_cell(r.category.as_deref().unwrap_or("")),
            csv_cell(r.payee.as_deref().unwrap_or("")),
            csv_cell(r.note.as_deref().unwrap_or("")),
            csv_cell(&r.tags.join(" ")),
            amount,
            r.currency
        ));
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"transactions.csv\"".to_string(),
            ),
        ],
        out,
    )
        .into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/config", get(public_config))
        .route("/admin/settings", get(get_settings).patch(patch_settings))
        .route("/me/export", get(export_data))
        .route("/me/account", delete(delete_account))
        .route("/transactions/export.csv", get(export_csv))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cells_are_safe() {
        assert_eq!(csv_cell("=1+1"), "'=1+1");
        assert_eq!(csv_cell("@cmd"), "'@cmd");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_cell("line\nbreak"), "line break");
        assert_eq!(csv_cell("plain"), "plain");
    }
}
