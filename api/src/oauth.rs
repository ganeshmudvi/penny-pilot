//! Federated login: generic OpenID Connect (Google, Microsoft Entra, Keycloak, Authelia, ...) and GitHub OAuth2.
//!
//! Authorization Code flow with PKCE (S256), `state` bound to the browser by a short-lived cookie, and `nonce`
//! plus signature/issuer/audience/expiry validation of the ID token. Identities are matched on
//! (issuer, subject); an existing account is only auto-linked when the provider asserts a verified email.

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Redirect,
    routing::{delete, get},
    Json, Router,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    auth::{self, AuthUser},
    error::{AppError, AppResult},
    AppState,
};

const STATE_COOKIE: &str = "oas";
const STATE_MINUTES: i32 = 10;

#[derive(Clone, Debug, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    /// "oidc" (generic), "google", "microsoft" or "github".
    pub kind: String,
    pub name: Option<String>,
    /// Issuer URL for kind "oidc".
    pub issuer: Option<String>,
    pub client_id: String,
    pub client_secret: String,
    /// Entra tenant ("common" by default).
    pub tenant: Option<String>,
    /// GitHub endpoint overrides (GitHub Enterprise, tests).
    pub auth_url: Option<String>,
    pub token_url: Option<String>,
    pub api_url: Option<String>,
}

impl ProviderConfig {
    pub(crate) fn display_name(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| match self.kind.as_str() {
                "google" => "Google".into(),
                "microsoft" => "Microsoft".into(),
                "github" => "GitHub".into(),
                _ => self.id.clone(),
            })
    }

    fn issuer_url(&self) -> AppResult<String> {
        Ok(match self.kind.as_str() {
            "google" => "https://accounts.google.com".to_string(),
            "microsoft" => format!(
                "https://login.microsoftonline.com/{}/v2.0",
                self.tenant.as_deref().unwrap_or("common")
            ),
            "oidc" => self
                .issuer
                .clone()
                .ok_or_else(|| AppError::Internal("oidc provider without issuer".into()))?,
            other => return Err(AppError::Internal(format!("{other} has no issuer"))),
        })
    }
}

fn env_nonempty(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Simple per-provider variables: GOOGLE_CLIENT_ID / GOOGLE_CLIENT_SECRET, the same for GITHUB_ and
/// MICROSOFT_ (plus optional MICROSOFT_TENANT), and OIDC_ISSUER / OIDC_CLIENT_ID / OIDC_CLIENT_SECRET
/// (plus optional OIDC_NAME). A provider is switched on when both its ID and secret are set; leaving
/// both blank switches it off.
fn providers_from_env() -> Vec<ProviderConfig> {
    let mut out = vec![];
    for (kind, prefix) in [
        ("google", "GOOGLE"),
        ("github", "GITHUB"),
        ("microsoft", "MICROSOFT"),
        ("oidc", "OIDC"),
    ] {
        let id = env_nonempty(&format!("{prefix}_CLIENT_ID"));
        let secret = env_nonempty(&format!("{prefix}_CLIENT_SECRET"));
        let (client_id, client_secret) = match (id, secret) {
            (None, None) => continue,
            (Some(a), Some(b)) => (a, b),
            _ => panic!("{prefix}_CLIENT_ID and {prefix}_CLIENT_SECRET must both be set (or both left blank)"),
        };
        out.push(ProviderConfig {
            id: kind.to_string(),
            kind: kind.to_string(),
            name: env_nonempty(&format!("{prefix}_NAME")),
            issuer: env_nonempty(&format!("{prefix}_ISSUER")),
            client_id,
            client_secret,
            tenant: env_nonempty(&format!("{prefix}_TENANT")),
            auth_url: None,
            token_url: None,
            api_url: None,
        });
    }
    out
}

/// Providers from simple variables plus the optional AUTH_PROVIDERS JSON array (for several OIDC
/// servers or custom ids). The JSON wins when both define the same id. Bad configuration stops the
/// server at startup.
pub fn load_providers() -> Vec<ProviderConfig> {
    let mut providers: Vec<ProviderConfig> = match env_nonempty("AUTH_PROVIDERS") {
        Some(raw) => serde_json::from_str(&raw)
            .expect("AUTH_PROVIDERS must be a JSON array of provider objects"),
        None => vec![],
    };
    for p in providers_from_env() {
        if !providers.iter().any(|q| q.id == p.id) {
            providers.push(p);
        }
    }
    for p in &providers {
        assert!(
            !p.id.is_empty()
                && p.id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'),
            "AUTH_PROVIDERS: id must be lowercase letters, digits, - or _ (got {:?})",
            p.id
        );
        assert!(
            ["oidc", "google", "microsoft", "github"].contains(&p.kind.as_str()),
            "AUTH_PROVIDERS: unknown kind {:?}",
            p.kind
        );
        assert!(
            !p.client_id.trim().is_empty() && !p.client_secret.trim().is_empty(),
            "AUTH_PROVIDERS: provider {} needs a client_id and client_secret",
            p.id
        );
        assert!(
            p.kind != "oidc" || p.issuer.is_some(),
            "AUTH_PROVIDERS: provider {} needs an issuer",
            p.id
        );
    }
    providers
}

fn provider<'a>(state: &'a AppState, id: &str) -> Option<&'a ProviderConfig> {
    state.config.providers.iter().find(|p| p.id == id)
}

pub(crate) fn redirect_uri(state: &AppState, p: &ProviderConfig) -> String {
    format!(
        "{}/api/v1/auth/oauth/{}/callback",
        state.config.public_url.trim_end_matches('/'),
        p.id
    )
}

fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

fn web(state: &AppState, path: &str) -> String {
    format!("{}{}", state.config.public_url.trim_end_matches('/'), path)
}

/// Browser-facing failure: send the user back to the page they came from with a short error code.
fn fail(state: &AppState, linking: bool, code: &str) -> Redirect {
    let page = if linking { "/settings" } else { "/login" };
    let key = if linking { "link_error" } else { "error" };
    Redirect::to(&web(state, &format!("{page}?{key}={code}")))
}

// ---- public provider list ----

#[derive(Serialize)]
struct ProviderInfo {
    id: String,
    name: String,
    kind: String,
}

async fn list_providers(State(state): State<AppState>) -> Json<Vec<ProviderInfo>> {
    Json(
        state
            .config
            .providers
            .iter()
            .map(|p| ProviderInfo {
                id: p.id.clone(),
                name: p.display_name(),
                kind: p.kind.clone(),
            })
            .collect(),
    )
}

// ---- discovery ----

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
}

async fn discover(state: &AppState, p: &ProviderConfig) -> AppResult<Discovery> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        p.issuer_url()?.trim_end_matches('/')
    );
    state
        .http
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| AppError::Internal(format!("oidc discovery failed: {e:?}")))?
        .json::<Discovery>()
        .await
        .map_err(|e| AppError::Internal(format!("oidc discovery parse failed: {e}")))
}

fn github_urls(p: &ProviderConfig) -> (String, String, String) {
    (
        p.auth_url
            .clone()
            .unwrap_or_else(|| "https://github.com/login/oauth/authorize".into()),
        p.token_url
            .clone()
            .unwrap_or_else(|| "https://github.com/login/oauth/access_token".into()),
        p.api_url
            .clone()
            .unwrap_or_else(|| "https://api.github.com".into()),
    )
}

// ---- step 1: send the browser to the provider ----

#[derive(Deserialize)]
struct StartQuery {
    link: Option<String>,
}

async fn start(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<StartQuery>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Result<(CookieJar, Redirect), Redirect> {
    let linking = q.link.as_deref() == Some("1");
    let Some(p) = provider(&state, &id) else {
        return Err(fail(&state, linking, "unknown_provider"));
    };
    let link_user = if linking {
        match auth::user_from_jar(&state, &headers, &jar).await {
            Ok(Some(u)) => Some(u),
            _ => return Err(fail(&state, false, "signin_required")),
        }
    } else {
        None
    };

    let st = random_b64(32);
    let nonce = random_b64(24);
    let verifier = random_b64(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    let (auth_endpoint, scope) = if p.kind == "github" {
        (github_urls(p).0, "read:user user:email")
    } else {
        match discover(&state, p).await {
            Ok(d) => (d.authorization_endpoint, "openid email profile"),
            Err(e) => {
                tracing::error!("oidc discovery for {}: {e:?}", p.id);
                return Err(fail(&state, linking, "provider_unreachable"));
            }
        }
    };
    let mut params = vec![
        ("response_type", "code".to_string()),
        ("client_id", p.client_id.clone()),
        ("redirect_uri", redirect_uri(&state, p)),
        ("scope", scope.to_string()),
        ("state", st.clone()),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256".to_string()),
    ];
    if p.kind != "github" {
        params.push(("nonce", nonce.clone()));
    }
    let Ok(url) = reqwest::Url::parse_with_params(&auth_endpoint, &params) else {
        return Err(fail(&state, linking, "provider_misconfigured"));
    };

    let saved = sqlx::query(
        "INSERT INTO oauth_states (state_hash, provider, code_verifier, nonce, link_user_id, expires_at)
         VALUES ($1,$2,$3,$4,$5, now() + make_interval(mins => $6))",
    )
    .bind(auth::hash_token(&st))
    .bind(&p.id)
    .bind(&verifier)
    .bind(&nonce)
    .bind(link_user)
    .bind(STATE_MINUTES)
    .execute(&state.db)
    .await;
    if saved.is_err() {
        return Err(fail(&state, linking, "server_error"));
    }
    // Opportunistic cleanup of abandoned attempts.
    let _ = sqlx::query("DELETE FROM oauth_states WHERE expires_at < now()")
        .execute(&state.db)
        .await;

    let cookie = Cookie::build((STATE_COOKIE, st))
        .http_only(true)
        .secure(auth::secure_cookie(&state, &headers))
        .same_site(SameSite::Lax)
        .path("/api/v1/auth/oauth")
        .max_age(time::Duration::minutes(STATE_MINUTES as i64))
        .build();
    Ok((jar.add(cookie), Redirect::to(url.as_str())))
}

// ---- step 2: the provider sends the browser back ----

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

struct ExternalIdentity {
    issuer: String,
    subject: String,
    email: Option<String>,
    email_verified: bool,
    name: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
    access_token: Option<String>,
}

async fn callback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<CallbackQuery>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Result<(CookieJar, Redirect), Redirect> {
    let Some(p) = provider(&state, &id) else {
        return Err(fail(&state, false, "unknown_provider"));
    };
    let clear = |j: CookieJar| {
        j.remove(
            Cookie::build(STATE_COOKIE)
                .path("/api/v1/auth/oauth")
                .build(),
        )
    };

    // The state row tells us whether this was a link attempt, which decides where errors go.
    let (Some(st), Some(code)) = (q.state.clone(), q.code.clone()) else {
        let code = if q.error.is_some() {
            "provider_denied"
        } else {
            "bad_callback"
        };
        return Err(fail(&state, false, code));
    };
    // Single use, and must belong to this provider and still be valid.
    let row: Option<(String, String, Option<Uuid>)> = sqlx::query_as(
        "DELETE FROM oauth_states WHERE state_hash = $1 AND provider = $2 AND expires_at > now()
         RETURNING code_verifier, nonce, link_user_id",
    )
    .bind(auth::hash_token(&st))
    .bind(&p.id)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| fail(&state, false, "server_error"))?;
    let Some((verifier, nonce, link_user)) = row else {
        return Err(fail(&state, false, "state_expired"));
    };
    let linking = link_user.is_some();

    // Login-CSRF defence: the browser finishing the flow must be the one that started it.
    if jar.get(STATE_COOKIE).map(|c| c.value()) != Some(st.as_str()) {
        return Err(fail(&state, linking, "state_mismatch"));
    }
    if q.error.is_some() {
        return Err(fail(&state, linking, "provider_denied"));
    }

    let ext = match fetch_identity(&state, p, &code, &verifier, &nonce).await {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!("oauth {} sign-in failed: {e}", p.id);
            return Err(fail(&state, linking, "provider_rejected"));
        }
    };

    let outcome = resolve(&state, p, ext, link_user, &headers).await;
    match outcome {
        Ok(Resolved::Linked) => Ok((
            clear(jar),
            Redirect::to(&web(&state, &format!("/settings?linked={}", p.id))),
        )),
        Ok(Resolved::SignedIn(user_id)) => {
            let jar = auth::start_session(&state, clear(jar), user_id, &headers)
                .await
                .map_err(|_| fail(&state, false, "server_error"))?;
            Ok((jar, Redirect::to(&web(&state, "/"))))
        }
        Err(code) => Err(fail(&state, linking, code)),
    }
}

async fn fetch_identity(
    state: &AppState,
    p: &ProviderConfig,
    code: &str,
    verifier: &str,
    nonce: &str,
) -> AppResult<ExternalIdentity> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", &redirect_uri(state, p)),
        ("client_id", &p.client_id),
        ("client_secret", &p.client_secret),
        ("code_verifier", verifier),
    ];
    if p.kind == "github" {
        let (_, token_url, api) = github_urls(p);
        let tok: TokenResponse = state
            .http
            .post(token_url)
            .header("Accept", "application/json")
            .form(&form)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| AppError::BadRequest(format!("token exchange failed: {e}")))?
            .json()
            .await
            .map_err(|e| AppError::BadRequest(format!("token response: {e}")))?;
        let access = tok
            .access_token
            .ok_or_else(|| AppError::BadRequest("no access token".into()))?;
        return github_identity(state, p, &api, &access).await;
    }

    let disc = discover(state, p).await?;
    let tok: TokenResponse = state
        .http
        .post(&disc.token_endpoint)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| AppError::BadRequest(format!("token exchange failed: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::BadRequest(format!("token response: {e}")))?;
    let id_token = tok
        .id_token
        .ok_or_else(|| AppError::BadRequest("no id_token".into()))?;
    verify_id_token(state, p, &disc, &id_token, nonce).await
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    iss: String,
    nonce: Option<String>,
    email: Option<String>,
    email_verified: Option<serde_json::Value>,
    name: Option<String>,
    preferred_username: Option<String>,
    tid: Option<String>,
}

const ALLOWED_ALGS: &[Algorithm] = &[
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::ES256,
    Algorithm::ES384,
];

async fn verify_id_token(
    state: &AppState,
    p: &ProviderConfig,
    disc: &Discovery,
    token: &str,
    nonce: &str,
) -> AppResult<ExternalIdentity> {
    let header =
        decode_header(token).map_err(|e| AppError::BadRequest(format!("id_token header: {e}")))?;
    if !ALLOWED_ALGS.contains(&header.alg) {
        return Err(AppError::BadRequest(
            "unsupported id_token algorithm".into(),
        ));
    }
    let jwks: JwkSet = state
        .http
        .get(&disc.jwks_uri)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| AppError::BadRequest(format!("jwks fetch: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::BadRequest(format!("jwks parse: {e}")))?;
    let jwk = match &header.kid {
        Some(kid) => jwks.find(kid),
        None if jwks.keys.len() == 1 => jwks.keys.first(),
        None => None,
    }
    .ok_or_else(|| AppError::BadRequest("signing key not found".into()))?;
    let key = DecodingKey::from_jwk(jwk).map_err(|e| AppError::BadRequest(format!("jwk: {e}")))?;

    // Entra publishes a templated issuer ("https://login.microsoftonline.com/{tenantid}/v2.0").
    let mut expected_iss = disc.issuer.clone();
    if expected_iss.contains("{tenantid}") {
        let tid = unverified_claim(token, "tid")
            .ok_or_else(|| AppError::BadRequest("missing tenant id".into()))?;
        expected_iss = expected_iss.replace("{tenantid}", &tid);
    }
    let mut v = Validation::new(header.alg);
    v.set_audience(&[p.client_id.as_str()]);
    v.set_issuer(&[expected_iss.as_str()]);
    v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    let claims = decode::<Claims>(token, &key, &v)
        .map_err(|e| AppError::BadRequest(format!("id_token invalid: {e}")))?
        .claims;
    if claims.nonce.as_deref() != Some(nonce) {
        return Err(AppError::BadRequest("nonce mismatch".into()));
    }
    let _ = &claims.tid;
    let verified = match &claims.email_verified {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s == "true",
        _ => false,
    };
    Ok(ExternalIdentity {
        issuer: claims.iss,
        subject: claims.sub,
        email: claims.email.map(|e| e.trim().to_lowercase()),
        // Only a claim the provider makes explicitly counts (Entra, for one, does not make it).
        email_verified: verified,
        name: claims.name.or(claims.preferred_username),
    })
}

fn unverified_claim(token: &str, claim: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    v.get(claim)?.as_str().map(str::to_string)
}

#[derive(Deserialize)]
struct GithubUser {
    id: i64,
    login: String,
    name: Option<String>,
}

#[derive(Deserialize)]
struct GithubEmail {
    email: String,
    primary: bool,
    verified: bool,
}

async fn github_identity(
    state: &AppState,
    p: &ProviderConfig,
    api: &str,
    access: &str,
) -> AppResult<ExternalIdentity> {
    let get = |path: &str| {
        state
            .http
            .get(format!("{}{}", api.trim_end_matches('/'), path))
            .bearer_auth(access)
            .header("User-Agent", "penny-pilot")
            .header("Accept", "application/vnd.github+json")
    };
    let user: GithubUser = get("/user")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| AppError::BadRequest(format!("github user: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::BadRequest(format!("github user parse: {e}")))?;
    let emails: Vec<GithubEmail> = get("/user/emails")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| AppError::BadRequest(format!("github emails: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::BadRequest(format!("github emails parse: {e}")))?;
    // Prefer the primary verified address, then any verified one.
    let picked = emails
        .iter()
        .find(|e| e.primary && e.verified)
        .or_else(|| emails.iter().find(|e| e.verified))
        .or_else(|| emails.iter().find(|e| e.primary));
    let issuer = p
        .auth_url
        .as_deref()
        .and_then(|u| reqwest::Url::parse(u).ok())
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "https://github.com".into());
    Ok(ExternalIdentity {
        issuer,
        subject: user.id.to_string(),
        email: picked.map(|e| e.email.trim().to_lowercase()).or_else(|| {
            Some(format!(
                "{}+{}@users.noreply.github.com",
                user.id, user.login
            ))
        }),
        // GitHub's own noreply address (used when no email is shared) can only belong to this GitHub user.
        email_verified: picked.is_none_or(|e| e.verified),
        name: user.name.or(Some(user.login)),
    })
}

enum Resolved {
    Linked,
    SignedIn(Uuid),
}

/// Maps an external identity to a local user: existing identity, explicit link, safe auto-link by verified
/// email, or a brand-new account. Errors are short codes shown on the login/settings page.
async fn resolve(
    state: &AppState,
    p: &ProviderConfig,
    ext: ExternalIdentity,
    link_user: Option<Uuid>,
    headers: &HeaderMap,
) -> Result<Resolved, &'static str> {
    let db_err = |_| "server_error";
    let existing: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, user_id FROM auth_identities WHERE issuer = $1 AND subject = $2",
    )
    .bind(&ext.issuer)
    .bind(&ext.subject)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err)?;

    if let Some(me) = link_user {
        return match existing {
            Some((_, owner)) if owner == me => Ok(Resolved::Linked),
            Some(_) => Err("identity_in_use"),
            None => {
                // An unverified address could belong to someone who pre-registered it, so linking waits for verification.
                let verified: bool =
                    sqlx::query_scalar("SELECT email_verified FROM users WHERE id = $1")
                        .bind(me)
                        .fetch_one(&state.db)
                        .await
                        .map_err(db_err)?;
                if !verified {
                    return Err("verify_email_first");
                }
                insert_identity(state, me, p, &ext).await.map_err(db_err)?;
                auth::log_event(
                    state,
                    Some(me),
                    ext.email.as_deref().unwrap_or(""),
                    "oauth_link",
                    headers,
                )
                .await;
                Ok(Resolved::Linked)
            }
        };
    }

    if let Some((identity_id, user_id)) = existing {
        sqlx::query("UPDATE auth_identities SET last_login_at = now() WHERE id = $1")
            .bind(identity_id)
            .execute(&state.db)
            .await
            .map_err(db_err)?;
        auth::log_event(
            state,
            Some(user_id),
            ext.email.as_deref().unwrap_or(""),
            "oauth_login",
            headers,
        )
        .await;
        return Ok(Resolved::SignedIn(user_id));
    }

    let email = ext.email.clone().ok_or("email_required")?;
    let by_email: Option<Uuid> = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&state.db)
        .await
        .map_err(db_err)?;
    if let Some(user_id) = by_email {
        // AUTH-7: only a provider-verified email may attach to an existing account on its own.
        if !ext.email_verified {
            return Err("link_required");
        }
        // Local accounts are never email-verified here, so someone could have registered this address first
        // and still hold its password. Only accounts without a password (created through a provider) merge
        // automatically; everyone else signs in and links from Settings.
        let has_password: bool =
            sqlx::query_scalar("SELECT password_hash IS NOT NULL FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_one(&state.db)
                .await
                .map_err(db_err)?;
        if has_password {
            return Err("link_required");
        }
        insert_identity(state, user_id, p, &ext)
            .await
            .map_err(db_err)?;
        auth::log_event(state, Some(user_id), &email, "oauth_autolink", headers).await;
        return Ok(Resolved::SignedIn(user_id));
    }

    // New account. An address the provider hasn't verified could belong to someone else: don't create it.
    if !ext.email_verified {
        return Err("email_unverified");
    }
    let any_users: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&state.db)
        .await
        .map_err(db_err)?;
    if any_users && !crate::admin::signup_enabled(state).await {
        return Err("signup_disabled");
    }
    // New account. The first user on a fresh install becomes the admin.
    let mut tx = state.db.begin().await.map_err(db_err)?;
    sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
    let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM users")
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
    let name = ext
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| email.split('@').next().unwrap_or("User").to_string());
    let user_id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, display_name, password_hash, is_admin, email_verified)
         VALUES ($1,$2,NULL,$3,$4) RETURNING id",
    )
    .bind(&email)
    .bind(name.chars().take(100).collect::<String>())
    .bind(count == 0)
    .bind(ext.email_verified)
    .fetch_one(&mut *tx)
    .await
    .map_err(db_err)?;
    auth::seed_categories(&mut tx, user_id)
        .await
        .map_err(|_| "server_error")?;
    sqlx::query(
        "INSERT INTO auth_identities (user_id, provider, issuer, subject, email, email_verified, last_login_at)
         VALUES ($1,$2,$3,$4,$5,$6, now())",
    )
    .bind(user_id)
    .bind(&p.id)
    .bind(&ext.issuer)
    .bind(&ext.subject)
    .bind(&email)
    .bind(ext.email_verified)
    .execute(&mut *tx)
    .await
    .map_err(db_err)?;
    tx.commit().await.map_err(db_err)?;
    auth::log_event(state, Some(user_id), &email, "oauth_register", headers).await;
    Ok(Resolved::SignedIn(user_id))
}

async fn insert_identity(
    state: &AppState,
    user_id: Uuid,
    p: &ProviderConfig,
    ext: &ExternalIdentity,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO auth_identities (user_id, provider, issuer, subject, email, email_verified, last_login_at)
         VALUES ($1,$2,$3,$4,$5,$6, now())",
    )
    .bind(user_id)
    .bind(&p.id)
    .bind(&ext.issuer)
    .bind(&ext.subject)
    .bind(&ext.email)
    .bind(ext.email_verified)
    .execute(&state.db)
    .await
    .map(|_| ())
}

// ---- linked identities (signed-in user) ----

#[derive(Serialize, sqlx::FromRow)]
struct IdentityRow {
    id: Uuid,
    provider: String,
    email: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
struct IdentityOut {
    id: Uuid,
    provider: String,
    provider_name: String,
    email: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
}

async fn list_identities(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<IdentityOut>>> {
    let rows: Vec<IdentityRow> = sqlx::query_as(
        "SELECT id, provider, email, created_at FROM auth_identities WHERE user_id = $1 ORDER BY created_at",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| IdentityOut {
                provider_name: provider(&state, &r.provider)
                    .map(|p| p.display_name())
                    .unwrap_or_else(|| r.provider.clone()),
                id: r.id,
                provider: r.provider,
                email: r.email,
                created_at: r.created_at,
            })
            .collect(),
    ))
}

async fn unlink_identity(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    // AUTH-8: keep at least one way to sign in.
    let mut tx = state.db.begin().await?;
    let (has_password, identities): (bool, i64) = sqlx::query_as(
        "SELECT (SELECT password_hash IS NOT NULL FROM users WHERE id = $1 FOR UPDATE),
                (SELECT count(*) FROM auth_identities WHERE user_id = $1)",
    )
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if !has_password && identities <= 1 {
        return Err(AppError::BadRequest(
            "this is your only way to sign in: set a password first, then unlink it".into(),
        ));
    }
    let n = sqlx::query("DELETE FROM auth_identities WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/providers", get(list_providers))
        .route("/auth/oauth/{id}/start", get(start))
        .route("/auth/oauth/{id}/callback", get(callback))
        .route("/me/identities", get(list_identities))
        .route("/me/identities/{id}", delete(unlink_identity))
}
