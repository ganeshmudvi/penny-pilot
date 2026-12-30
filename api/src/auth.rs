use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    extract::{FromRequestParts, State},
    http::{request::Parts, HeaderMap},
    routing::{get, post},
    Json, Router,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    error::{AppError, AppResult},
    AppState,
};

/// Over HTTPS the session cookie carries the __Host- prefix: browsers then only accept it from this exact site, over HTTPS,
/// so another app on a neighbouring subdomain can't plant one of its own. Plain HTTP (development) can't use the prefix.
const COOKIE: &str = "sid";
const SECURE_COOKIE: &str = "__Host-sid";
/// Marks a browser that has signed in before. It opens nothing; see `Attempts`. Prefixed over HTTPS like the session's.
const DEVICE_COOKIE: &str = "dev";
const SECURE_DEVICE_COOKIE: &str = "__Host-dev";
/// How long a browser stays known without signing in.
const DEVICE_DAYS: i64 = 365;
/// Browsers remembered per account. Each one comes with its own few guesses, so there can't be any number of them.
const MAX_DEVICES: i64 = 20;
const SESSION_DAYS: i64 = 30;
const MAX_FAILURES: i32 = 5;
const LOCK_MINUTES: i64 = 15;

#[derive(Clone, Copy)]
pub struct AuthUser {
    pub id: Uuid,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // Already established for this request by the cache layer.
        if let Some(user) = parts.extensions.get::<AuthUser>() {
            return Ok(*user);
        }
        let bearer = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim);
        let id = if let Some(t) = bearer {
            crate::tokens::user_from_bearer(state, t).await?
        } else {
            let jar = CookieJar::from_headers(&parts.headers);
            user_from_jar(state, &parts.headers, &jar).await?
        }
        .ok_or(AppError::NoSession)?;
        // A temporary (admin-issued) password must be replaced before anything else works.
        let path = parts.uri.path();
        let allowed = ["/me", "/me/password", "/auth/logout"]
            .iter()
            .any(|p| path.strip_prefix("/api/v1").unwrap_or(path) == *p);
        if !allowed {
            let must: bool =
                sqlx::query_scalar("SELECT must_change_password FROM users WHERE id = $1")
                    .bind(id)
                    .fetch_one(&state.db)
                    .await?;
            if must {
                return Err(AppError::Forbidden(
                    "Choose a new password first. Your current one is temporary.".into(),
                ));
            }
        }
        Ok(AuthUser { id })
    }
}

/// The signed-in user for this cookie jar, if the session is valid.
pub(crate) async fn user_from_jar(
    state: &AppState,
    headers: &HeaderMap,
    jar: &CookieJar,
) -> AppResult<Option<Uuid>> {
    let Some(c) = jar.get(cookie_name(state, headers)) else {
        return Ok(None);
    };
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT user_id FROM sessions WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(hash_token(c.value()))
    .fetch_optional(&state.db)
    .await?;
    Ok(row.map(|r| r.0))
}

pub(crate) fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub(crate) fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub(crate) async fn hash_password(password: String) -> AppResult<String> {
    // At most a few Argon2 runs at once, so a burst of sign-ins can't exhaust memory or CPU.
    let _permit = crate::guard::argon_permits()
        .acquire()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| AppError::Internal(e.to_string()))
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

pub(crate) async fn verify_password(password: String, hash: String) -> bool {
    let Ok(_permit) = crate::guard::argon_permits().acquire().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || match PasswordHash::new(&hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    })
    .await
    .unwrap_or(false)
}

/// The address the edge middleware vetted (socket address, or X-Forwarded-For only when TRUST_PROXY=true).
fn client_ip(headers: &HeaderMap) -> Option<String> {
    headers
        .get(crate::guard::CLIENT_IP_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect())
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Cookies are `Secure` when configured so, or when this request arrived over HTTPS through a proxy.
pub(crate) fn secure_cookie(state: &AppState, headers: &HeaderMap) -> bool {
    state.config.cookie_secure
        || headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .next()
                    .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
            })
}

fn cookie_name(state: &AppState, headers: &HeaderMap) -> &'static str {
    if secure_cookie(state, headers) {
        SECURE_COOKIE
    } else {
        COOKIE
    }
}

fn device_cookie_name(state: &AppState, headers: &HeaderMap) -> &'static str {
    if secure_cookie(state, headers) {
        SECURE_DEVICE_COOKIE
    } else {
        DEVICE_COOKIE
    }
}

fn device_hash(state: &AppState, headers: &HeaderMap) -> Option<String> {
    CookieJar::from_headers(headers)
        .get(device_cookie_name(state, headers))
        .map(|c| hash_token(c.value()))
}

/// Remembers this browser as one that signed in to this account.
async fn remember_device(
    state: &AppState,
    jar: CookieJar,
    user_id: Uuid,
    headers: &HeaderMap,
) -> AppResult<CookieJar> {
    let name = device_cookie_name(state, headers);
    // A browser keeps the value it has, if it is one we gave out: other accounts may know it by that.
    let mut token = None;
    if let Some(c) = jar.get(name) {
        let ours: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM known_devices WHERE token_hash = $1)")
                .bind(hash_token(c.value()))
                .fetch_one(&state.db)
                .await?;
        token = ours.then(|| c.value().to_string());
    }
    let token = token.unwrap_or_else(new_token);
    sqlx::query(
        "INSERT INTO known_devices (token_hash, user_id) VALUES ($1,$2)
         ON CONFLICT (user_id, token_hash) DO UPDATE SET last_used_at = now(), failed_logins = 0, locked_until = NULL",
    )
    .bind(hash_token(&token))
    .bind(user_id)
    .execute(&state.db)
    .await?;
    sqlx::query(
        "DELETE FROM known_devices WHERE user_id = $1 AND token_hash IN
           (SELECT token_hash FROM known_devices WHERE user_id = $1 ORDER BY last_used_at DESC OFFSET $2)",
    )
    .bind(user_id)
    .bind(MAX_DEVICES)
    .execute(&state.db)
    .await?;
    let cookie = Cookie::build((name, token))
        .http_only(true)
        .secure(secure_cookie(state, headers))
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(time_days(DEVICE_DAYS))
        .build();
    Ok(jar.add(cookie))
}

/// Tells the browser to drop the session cookie. It ignores this unless the cookie is described as it was set.
pub(crate) fn forget_session(state: &AppState, headers: &HeaderMap, jar: CookieJar) -> CookieJar {
    // Left over from before the prefix, or from another way of reaching the same server.
    let jar = jar.remove(Cookie::build(COOKIE).path("/").build());
    if !secure_cookie(state, headers) {
        return jar;
    }
    jar.add(
        Cookie::build((SECURE_COOKIE, ""))
            .http_only(true)
            .secure(true)
            .same_site(SameSite::Lax)
            .path("/")
            .max_age(time::Duration::ZERO)
            .build(),
    )
}

pub(crate) async fn log_event(
    state: &AppState,
    user_id: Option<Uuid>,
    email: &str,
    event: &str,
    headers: &HeaderMap,
) {
    let _ = sqlx::query("INSERT INTO auth_events (user_id, email, event, ip) VALUES ($1,$2,$3,$4)")
        .bind(user_id)
        .bind(clip(email, 254))
        .bind(clip(event, 64))
        .bind(client_ip(headers))
        .execute(&state.db)
        .await;
}

/// Refuses accounts an administrator has turned off.
pub(crate) async fn ensure_enabled(state: &AppState, user_id: Uuid) -> AppResult<()> {
    let disabled: Option<bool> =
        sqlx::query_scalar("SELECT disabled_at IS NOT NULL FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    if disabled == Some(true) {
        return Err(AppError::Forbidden(
            "This account has been turned off by the administrator. Contact them if that's unexpected.".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn start_session(
    state: &AppState,
    jar: CookieJar,
    user_id: Uuid,
    headers: &HeaderMap,
) -> AppResult<CookieJar> {
    ensure_enabled(state, user_id).await?;
    let token = new_token();
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    sqlx::query(
        "INSERT INTO sessions (token_hash, user_id, user_agent, expires_at) VALUES ($1,$2,$3, now() + make_interval(days => $4::int))",
    )
    .bind(hash_token(&token))
    .bind(user_id)
    .bind(ua)
    .bind(SESSION_DAYS as i32)
    .execute(&state.db)
    .await?;
    let cookie = Cookie::build((cookie_name(state, headers), token))
        .http_only(true)
        .secure(secure_cookie(state, headers))
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(time_days(SESSION_DAYS))
        .build();
    remember_device(state, jar.add(cookie), user_id, headers).await
}

fn time_days(days: i64) -> time::Duration {
    time::Duration::days(days)
}

#[derive(Deserialize)]
struct RegisterReq {
    email: String,
    password: String,
    display_name: String,
}

#[derive(Serialize, FromRow)]
pub struct Profile {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    pub is_admin: bool,
    pub base_currency: String,
    pub locale: String,
    pub timezone: String,
    pub date_format: String,
    pub first_day_of_week: i16,
    pub must_change_password: bool,
    pub has_password: bool,
    pub email_verified: bool,
    pub email_notifications: bool,
    pub totp_enabled: bool,
    /// False until the person has finished first-run setup (currency, formats, timezone).
    pub onboarded: bool,
}

const PROFILE_COLS: &str =
    "id, email, display_name, is_admin, base_currency, locale, timezone, date_format, first_day_of_week, must_change_password, (password_hash IS NOT NULL) AS has_password, email_verified, email_notifications, totp_enabled, (onboarded_at IS NOT NULL) AS onboarded";

/// People already here get additions from a migration (0016 is the last one). Add a new one there and here.
const DEFAULT_EXPENSE: &[(&str, &[&str])] = &[
    (
        "Housing",
        &[
            "Rent",
            "Maintenance",
            "Society charges",
            "Repairs",
            "Furniture",
            "Appliances",
            "Property tax",
            "Rent deposit",
            "Moving costs",
        ],
    ),
    (
        "Bills",
        &[
            "Electricity",
            "Water",
            "Cooking gas",
            "Internet",
            "Mobile",
            "TV",
        ],
    ),
    (
        "Food",
        &[
            "Groceries",
            "Dining out",
            "Coffee",
            "Food delivery",
            "Snacks",
            "Fruits & vegetables",
            "Milk & dairy",
            "Bars & drinks",
        ],
    ),
    (
        "Transport",
        &[
            "Fuel",
            "Public transit",
            "Taxi",
            "Parking",
            "Tolls",
            "Vehicle service",
            "Vehicle purchase",
            "EV charging",
            "Traffic fines",
            "Vehicle rental",
        ],
    ),
    (
        "Health",
        &[
            "Doctor",
            "Pharmacy",
            "Hospital",
            "Lab tests",
            "Dentist",
            "Eye care",
            "Fitness",
            "Mental health",
        ],
    ),
    (
        "Entertainment",
        &["Streaming", "Events", "Movies", "Games", "Hobbies", "Books"],
    ),
    (
        "Salaries",
        &[
            "Maid",
            "Cook",
            "Driver",
            "Cleaner",
            "Nanny",
            "Gardener",
            "Security guard",
            "Caregiver",
            "Tutor",
        ],
    ),
    (
        "Shopping",
        &["Clothing", "Electronics", "Home goods", "Jewellery"],
    ),
    (
        "Personal care",
        &["Salon", "Cosmetics", "Laundry", "Spa", "Tobacco"],
    ),
    (
        "Education",
        &[
            "School fees",
            "College fees",
            "Courses",
            "Books & supplies",
            "Exam fees",
            "Hostel fees",
            "Coaching",
        ],
    ),
    (
        "Travel",
        &[
            "Flights",
            "Trains & buses",
            "Hotels",
            "Visa & passport",
            "Sightseeing",
        ],
    ),
    (
        "Subscriptions",
        &[
            "Software & apps",
            "Cloud storage",
            "News & magazines",
            "Memberships",
        ],
    ),
    (
        "Family",
        &[
            "Childcare",
            "Kids' activities",
            "Baby supplies",
            "Elder care",
            "Pocket money",
        ],
    ),
    ("Pets", &["Pet food", "Vet", "Pet grooming"]),
    (
        "Insurance",
        &[
            "Life insurance",
            "Health insurance",
            "Vehicle insurance",
            "Home insurance",
        ],
    ),
    (
        "Loans",
        &[
            "Home loan",
            "Car loan",
            "Personal loan",
            "Education loan",
            "EMI",
            "Loan interest",
        ],
    ),
    (
        "Taxes & fees",
        &[
            "Income tax",
            "Bank charges",
            "Card fees",
            "Late fees",
            "Interest paid",
            "Professional fees",
            "Government services",
            "GST",
            "Courier & postage",
        ],
    ),
    (
        "Gifts & donations",
        &["Gifts given", "Donations", "Festivals", "Weddings"],
    ),
    (
        "Work",
        &["Office expenses", "Business travel", "Tools & equipment"],
    ),
    ("Other", &[]),
];
const DEFAULT_INCOME: &[&str] = &[
    "Salary",
    "Business",
    "Interest",
    "Gifts",
    "Bonus",
    "Freelance",
    "Commission",
    "Rental income",
    "Dividends",
    "Capital gains",
    "Cashback & rewards",
    "Refunds",
    "Tax refund",
    "Reimbursements",
    "Pension",
    "Allowance",
    "Sale of items",
    "Insurance claim",
    "Scholarship",
    "Government benefits",
    "Prizes",
    "Other income",
];

/// Default income/expense categories for a new user.
pub(crate) async fn seed_categories(tx: &mut sqlx::PgConnection, user_id: Uuid) -> AppResult<()> {
    for (parent, children) in DEFAULT_EXPENSE {
        let pid: Uuid = sqlx::query_scalar(
            "INSERT INTO categories (user_id, name, kind) VALUES ($1,$2,'expense') RETURNING id",
        )
        .bind(user_id)
        .bind(*parent)
        .fetch_one(&mut *tx)
        .await?;
        for child in *children {
            sqlx::query("INSERT INTO categories (user_id, parent_id, name, kind) VALUES ($1,$2,$3,'expense')")
                .bind(user_id)
                .bind(pid)
                .bind(*child)
                .execute(&mut *tx)
                .await?;
        }
    }
    for name in DEFAULT_INCOME {
        sqlx::query("INSERT INTO categories (user_id, name, kind) VALUES ($1,$2,'income')")
            .bind(user_id)
            .bind(*name)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// Structural check only (no mail is sent): one @, something on both sides, a dotted domain, no spaces.
pub(crate) fn valid_email(e: &str) -> bool {
    let Some((local, domain)) = e.split_once('@') else {
        return false;
    };
    e.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !e.chars().any(|c| c.is_whitespace() || c.is_control())
}

async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    jar: CookieJar,
    Json(req): Json<RegisterReq>,
) -> AppResult<(CookieJar, Json<Profile>)> {
    let email = req.email.trim().to_lowercase();
    if !valid_email(&email) {
        return Err(AppError::BadRequest("enter a valid email".into()));
    }
    if req.password.trim().len() < 8 || req.password.len() > 256 {
        return Err(AppError::BadRequest(
            "Passwords need at least 8 characters (spaces don't count) and no more than 256."
                .into(),
        ));
    }
    let name = req.display_name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::BadRequest("display name is required".into()));
    }
    let hash = hash_password(req.password).await?;

    let mut tx = state.db.begin().await?;
    // First user becomes admin. Serialize concurrent first registrations.
    sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let (count,): (i64,) = sqlx::query_as("SELECT count(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    if count > 0 && !crate::admin::signup_enabled(&state).await {
        return Err(AppError::Forbidden(
            "Sign-ups are switched off on this server. Ask the administrator to add you.".into(),
        ));
    }
    let user_id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, display_name, password_hash, is_admin) VALUES ($1,$2,$3,$4) RETURNING id",
    )
    .bind(&email)
    .bind(name)
    .bind(hash)
    .bind(count == 0)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match AppError::from(e) {
        AppError::Conflict(_) => AppError::Conflict("an account with this email already exists".into()),
        other => other,
    })?;

    seed_categories(&mut tx, user_id).await?;
    tx.commit().await?;

    log_event(&state, Some(user_id), &email, "register", &headers).await;
    if let Err(e) = crate::emails::send_verification(&state, user_id).await {
        tracing::error!("verification email not queued: {e}");
    }
    let jar = start_session(&state, jar, user_id, &headers).await?;
    let profile = load_profile(&state, user_id).await?;
    Ok((jar, Json(profile)))
}

#[derive(Deserialize)]
pub(crate) struct LoginReq {
    pub(crate) email: String,
    pub(crate) password: String,
    /// Authenticator or recovery code, when the account has two-factor on.
    pub(crate) code: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum LoginResp {
    Profile(Box<Profile>),
    /// The password was right but a code is needed; no session has been created yet.
    Challenge {
        two_factor_required: bool,
    },
}

#[derive(FromRow)]
struct LoginRow {
    id: Uuid,
    password_hash: Option<String>,
    totp_enabled: bool,
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    jar: CookieJar,
    Json(req): Json<LoginReq>,
) -> AppResult<(CookieJar, Json<LoginResp>)> {
    match authenticate(&state, &headers, req).await? {
        Auth::Challenge => Ok((
            jar,
            Json(LoginResp::Challenge {
                two_factor_required: true,
            }),
        )),
        Auth::User(user_id) => {
            let jar = start_session(&state, jar, user_id, &headers).await?;
            let profile = load_profile(&state, user_id).await?;
            Ok((jar, Json(LoginResp::Profile(Box::new(profile)))))
        }
    }
}

/// For an account whose email was never confirmed: forgets linked sign-ins, the two-factor secret and recovery codes,
/// and signs out every session and token, so a pre-registration can't leave a back door behind.
pub(crate) async fn wipe_unverified_footholds(
    tx: &mut sqlx::PgConnection,
    user_id: Uuid,
) -> AppResult<()> {
    sqlx::query("DELETE FROM auth_identities WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM known_devices WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE users SET totp_enabled = FALSE, totp_secret = NULL, totp_last_step = 0 WHERE id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE sessions SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE api_tokens SET revoked_at = now() WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Where wrong passwords and codes for an account are counted, and whether there have been too many. A browser that has
/// signed in to the account before has a count of its own; all others share the account's. So strangers can lock each
/// other out, but not the owner.
struct Attempts {
    user_id: Uuid,
    known_device: Option<String>,
    locked: bool,
}

impl Attempts {
    async fn of(state: &AppState, user_id: Uuid, headers: &HeaderMap) -> AppResult<Self> {
        if let Some(device) = device_hash(state, headers) {
            let known: Option<bool> = sqlx::query_scalar(
                "SELECT COALESCE(locked_until > now(), FALSE) FROM known_devices WHERE user_id = $1 AND token_hash = $2",
            )
            .bind(user_id)
            .bind(&device)
            .fetch_optional(&state.db)
            .await?;
            if let Some(locked) = known {
                return Ok(Self {
                    user_id,
                    known_device: Some(device),
                    locked,
                });
            }
        }
        let locked = sqlx::query_scalar(
            "SELECT COALESCE(locked_until > now(), FALSE) FROM users WHERE id = $1",
        )
        .bind(user_id)
        .fetch_one(&state.db)
        .await?;
        Ok(Self {
            user_id,
            known_device: None,
            locked,
        })
    }

    async fn failed(&self, state: &AppState) -> AppResult<()> {
        let (table, which) = match self.known_device {
            Some(_) => ("known_devices", "user_id = $1 AND token_hash = $4"),
            None => ("users", "id = $1 AND $4::text IS NULL"),
        };
        sqlx::query(&format!(
            "UPDATE {table} SET failed_logins = failed_logins + 1,
               locked_until = CASE WHEN failed_logins + 1 >= $2 THEN now() + make_interval(mins => $3::int) ELSE locked_until END
             WHERE {which}"
        ))
        .bind(self.user_id)
        .bind(MAX_FAILURES)
        .bind(LOCK_MINUTES as i32)
        .bind(&self.known_device)
        .execute(&state.db)
        .await?;
        Ok(())
    }

    /// The owner signed in. A lock strangers have earned stays, or they'd get fresh guesses each time.
    async fn succeeded(&self, state: &AppState) -> AppResult<()> {
        sqlx::query(
            "UPDATE users SET failed_logins = 0, locked_until = NULL
             WHERE id = $1 AND (locked_until IS NULL OR locked_until <= now())",
        )
        .bind(self.user_id)
        .execute(&state.db)
        .await?;
        if self.known_device.is_some() {
            sqlx::query(
                "UPDATE known_devices SET failed_logins = 0, locked_until = NULL WHERE user_id = $1 AND token_hash = $2",
            )
            .bind(self.user_id)
            .bind(&self.known_device)
            .execute(&state.db)
            .await?;
        }
        Ok(())
    }
}

/// Checks a password for an already-identified user, honouring and feeding the same lockout as sign-in.
/// Err(TooManyRequests) while locked; Ok(false) (and a counted failure) for a wrong password.
pub(crate) async fn check_password_guarded(
    state: &AppState,
    headers: &HeaderMap,
    user_id: Uuid,
    password: String,
    hash: String,
) -> AppResult<bool> {
    let attempts = Attempts::of(state, user_id, headers).await?;
    if attempts.locked {
        return Err(AppError::TooManyRequests);
    }
    if verify_password(password, hash).await {
        Ok(true)
    } else {
        attempts.failed(state).await?;
        Ok(false)
    }
}

pub(crate) enum Auth {
    User(Uuid),
    /// Password was right; a two-factor code is needed.
    Challenge,
}

/// Checks an email, password and (when needed) two-factor code, with lockout and audit logging.
pub(crate) async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    req: LoginReq,
) -> AppResult<Auth> {
    let email = req.email.trim().to_lowercase();
    let row: Option<LoginRow> =
        sqlx::query_as("SELECT id, password_hash, totp_enabled FROM users WHERE email = $1")
            .bind(&email)
            .fetch_optional(&state.db)
            .await?;

    let Some(LoginRow {
        id: user_id,
        password_hash: hash,
        totp_enabled,
    }) = row
    else {
        // Burn comparable time so unknown emails aren't distinguishable by latency.
        let _ = verify_password(req.password, state.dummy_hash.to_string()).await;
        log_event(state, None, &email, "login_failed_unknown", headers).await;
        return Err(AppError::Unauthorized);
    };
    if !crate::admin::local_login_enabled(state).await {
        // Administrators keep password sign-in as a way back in if the identity provider is down.
        let admin: bool = sqlx::query_scalar("SELECT is_admin FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.db)
            .await?;
        if !admin {
            return Err(AppError::Forbidden(
                "Password sign-in is turned off here. Use one of the sign-in buttons instead."
                    .into(),
            ));
        }
    }
    let attempts = Attempts::of(state, user_id, headers).await?;
    if attempts.locked {
        log_event(state, Some(user_id), &email, "login_locked", headers).await;
        return Err(AppError::TooManyRequests);
    }
    let ok = match hash {
        Some(h) => verify_password(req.password, h).await,
        None => false,
    };
    if !ok {
        attempts.failed(state).await?;
        log_event(state, Some(user_id), &email, "login_failed", headers).await;
        return Err(AppError::Unauthorized);
    }
    if totp_enabled {
        let code = req.code.as_deref().unwrap_or("").trim();
        if code.is_empty() {
            return Ok(Auth::Challenge);
        }
        if !crate::twofa::check_code(state, user_id, code).await? {
            // Wrong codes count towards the same lockout as wrong passwords.
            attempts.failed(state).await?;
            log_event(state, Some(user_id), &email, "login_2fa_failed", headers).await;
            return Err(AppError::BadRequest(
                "that code didn't work. Codes change every 30 seconds, so try the latest one, or use a recovery code".into(),
            ));
        }
    }
    attempts.succeeded(state).await?;
    log_event(state, Some(user_id), &email, "login", headers).await;
    Ok(Auth::User(user_id))
}

/// Real Argon2id hash computed at startup; only used to equalize login timing.
pub async fn make_dummy_hash() -> String {
    hash_password("dummy-password-for-timing".into())
        .await
        .expect("hash dummy")
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    jar: CookieJar,
) -> AppResult<CookieJar> {
    if let Some(c) = jar.get(cookie_name(&state, &headers)) {
        sqlx::query("UPDATE sessions SET revoked_at = now() WHERE token_hash = $1")
            .bind(hash_token(c.value()))
            .execute(&state.db)
            .await?;
    }
    Ok(forget_session(&state, &headers, jar))
}

pub(crate) async fn load_profile(state: &AppState, id: Uuid) -> AppResult<Profile> {
    Ok(
        sqlx::query_as::<_, Profile>(&format!("SELECT {PROFILE_COLS} FROM users WHERE id = $1"))
            .bind(id)
            .fetch_one(&state.db)
            .await?,
    )
}

async fn me(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Profile>> {
    Ok(Json(load_profile(&state, user.id).await?))
}

#[derive(Deserialize)]
struct UpdateProfile {
    display_name: Option<String>,
    locale: Option<String>,
    timezone: Option<String>,
    date_format: Option<String>,
    first_day_of_week: Option<i16>,
    email_notifications: Option<bool>,
}

/// Browsers still report some legacy IANA names (e.g. Asia/Calcutta) that Postgres' tzdata no longer lists.
fn canonical_timezone(tz: &str) -> String {
    match tz {
        "Asia/Calcutta" => "Asia/Kolkata",
        "Asia/Katmandu" => "Asia/Kathmandu",
        "Asia/Rangoon" => "Asia/Yangon",
        "Asia/Saigon" => "Asia/Ho_Chi_Minh",
        "Asia/Dacca" => "Asia/Dhaka",
        "Europe/Kiev" => "Europe/Kyiv",
        "America/Buenos_Aires" => "America/Argentina/Buenos_Aires",
        "America/Indianapolis" => "America/Indiana/Indianapolis",
        "Atlantic/Faeroe" => "Atlantic/Faroe",
        "Pacific/Truk" => "Pacific/Chuuk",
        other => other,
    }
    .to_string()
}

async fn update_me(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<UpdateProfile>,
) -> AppResult<Json<Profile>> {
    let req = UpdateProfile {
        timezone: req.timezone.as_deref().map(canonical_timezone),
        ..req
    };
    if let Some(tz) = &req.timezone {
        let valid: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
                .bind(tz)
                .fetch_one(&state.db)
                .await?;
        if !valid {
            return Err(AppError::BadRequest("unknown timezone".into()));
        }
    }
    if req
        .display_name
        .as_deref()
        .is_some_and(|n| n.trim().is_empty() || n.len() > 100)
    {
        return Err(AppError::BadRequest(
            "display name must be 1 to 100 characters".into(),
        ));
    }
    if req.locale.as_deref().is_some_and(|l| {
        l.len() > 35
            || l.chars()
                .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    }) {
        return Err(AppError::BadRequest("that locale isn't valid".into()));
    }
    if req.first_day_of_week.is_some_and(|d| !(0..=6).contains(&d)) {
        return Err(AppError::BadRequest("first_day_of_week must be 0-6".into()));
    }
    sqlx::query(
        "UPDATE users SET
           display_name = COALESCE($2, display_name),
           locale = COALESCE($3, locale),
           timezone = COALESCE($4, timezone),
           date_format = COALESCE($5, date_format),
           first_day_of_week = COALESCE($6, first_day_of_week),
           email_notifications = COALESCE($7, email_notifications)
         WHERE id = $1",
    )
    .bind(user.id)
    .bind(req.display_name)
    .bind(req.locale)
    .bind(req.timezone)
    .bind(req.date_format)
    .bind(req.first_day_of_week)
    .bind(req.email_notifications)
    .execute(&state.db)
    .await?;
    Ok(Json(load_profile(&state, user.id).await?))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/me", get(me).patch(update_me))
        .route("/me/password", post(change_password))
        .route("/me/onboarding", post(complete_onboarding))
}

#[derive(Deserialize)]
struct OnboardingReq {
    base_currency: String,
    locale: String,
    timezone: String,
    first_day_of_week: i16,
}

/// Finishes first-run setup: base currency, number/date format, timezone and week start in one step.
/// A new account has no money in it yet, so choosing the currency here needs no conversion.
async fn complete_onboarding(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<OnboardingReq>,
) -> AppResult<Json<Profile>> {
    let timezone = canonical_timezone(&req.timezone);
    if req.locale.len() > 35
        || req
            .locale
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    {
        return Err(AppError::BadRequest(
            "That number and date format isn't valid.".into(),
        ));
    }
    if !(0..=6).contains(&req.first_day_of_week) {
        return Err(AppError::BadRequest(
            "Pick a day of the week to start on.".into(),
        ));
    }
    let tz_ok: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
            .bind(&timezone)
            .fetch_one(&state.db)
            .await?;
    if !tz_ok {
        return Err(AppError::BadRequest(
            "That timezone isn't one we recognise.".into(),
        ));
    }
    let cur_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM currencies c JOIN exchange_rates r ON r.quote = c.code WHERE c.code = $1)",
    )
    .bind(&req.base_currency)
    .fetch_one(&state.db)
    .await?;
    if !cur_ok {
        return Err(AppError::BadRequest(
            "That currency isn't available yet. Pick one from the list.".into(),
        ));
    }
    let done = sqlx::query(
        "UPDATE users SET base_currency = $2, locale = $3, timezone = $4, first_day_of_week = $5, onboarded_at = now()
         WHERE id = $1 AND onboarded_at IS NULL",
    )
    .bind(user.id)
    .bind(&req.base_currency)
    .bind(&req.locale)
    .bind(&timezone)
    .bind(req.first_day_of_week)
    .execute(&state.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "Setup is already finished. Change these under Settings instead.".into(),
        ));
    }
    Ok(Json(load_profile(&state, user.id).await?))
}

#[derive(Deserialize)]
struct ChangePasswordReq {
    current_password: Option<String>,
    new_password: String,
}

/// Change (or, for accounts that only use an external provider, first set) the password.
/// Other sessions are signed out; the current one stays.
async fn change_password(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    jar: CookieJar,
    Json(req): Json<ChangePasswordReq>,
) -> AppResult<Json<Profile>> {
    if req.new_password.len() < 8 || req.new_password.len() > 256 {
        return Err(AppError::BadRequest(
            "password must be 8 to 256 characters".into(),
        ));
    }
    let (hash, email): (Option<String>, String) =
        sqlx::query_as("SELECT password_hash, email FROM users WHERE id = $1")
            .bind(user.id)
            .fetch_one(&state.db)
            .await?;
    if let Some(h) = hash {
        let current = req.current_password.unwrap_or_default();
        if !check_password_guarded(&state, &headers, user.id, current.clone(), h.clone()).await? {
            log_event(
                &state,
                Some(user.id),
                &email,
                "password_change_failed",
                &headers,
            )
            .await;
            return Err(AppError::BadRequest(
                "the current password is not correct".into(),
            ));
        }
        if verify_password(req.new_password.clone(), h).await {
            return Err(AppError::BadRequest(
                "choose a password you have not used for this account".into(),
            ));
        }
    }
    let new_hash = hash_password(req.new_password).await?;
    sqlx::query("UPDATE users SET password_hash = $2, must_change_password = FALSE WHERE id = $1")
        .bind(user.id)
        .bind(new_hash)
        .execute(&state.db)
        .await?;
    if let Some(c) = jar.get(cookie_name(&state, &headers)) {
        sqlx::query(
            "UPDATE sessions SET revoked_at = now() WHERE user_id = $1 AND token_hash <> $2 AND revoked_at IS NULL",
        )
        .bind(user.id)
        .bind(hash_token(c.value()))
        .execute(&state.db)
        .await?;
    }
    // Whoever signed in elsewhere with the old password is a stranger again.
    sqlx::query("DELETE FROM known_devices WHERE user_id = $1 AND token_hash IS DISTINCT FROM $2")
        .bind(user.id)
        .bind(device_hash(&state, &headers))
        .execute(&state.db)
        .await?;
    crate::tokens::revoke_all(&state, user.id).await?;
    log_event(&state, Some(user.id), &email, "password_changed", &headers).await;
    Ok(Json(load_profile(&state, user.id).await?))
}

/// AUTH-9: keeps a default administrator in place, defined by ADMIN_EMAIL (and ADMIN_PASSWORD) in the environment.
/// On every start: no such account -> it is created with that password and must change it at first sign-in;
/// an existing account is made an administrator and switched on, and its password is never touched.
/// Leave both blank to turn this off.
pub async fn bootstrap_admin(state: &AppState) -> AppResult<()> {
    let get = |k: &str| {
        std::env::var(k)
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    let (email, password) = (
        get("ADMIN_EMAIL").to_lowercase(),
        std::env::var("ADMIN_PASSWORD").unwrap_or_default(),
    );
    if email.is_empty() && password.is_empty() {
        return Ok(());
    }
    if !valid_email(&email) {
        tracing::warn!("ADMIN_EMAIL ignored: it isn't a valid email address");
        return Ok(());
    }
    let mut tx = state.db.begin().await?;
    sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let existing: Option<(Uuid, bool, bool)> =
        sqlx::query_as("SELECT id, is_admin, disabled_at IS NOT NULL FROM users WHERE email = $1")
            .bind(&email)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some((id, is_admin, disabled)) = existing {
        if !is_admin || disabled {
            sqlx::query("UPDATE users SET is_admin = TRUE, disabled_at = NULL WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            tracing::info!("the ADMIN_EMAIL account is now an administrator");
        }
        return Ok(());
    }
    if password.len() < 8 {
        tracing::warn!(
            "default admin (ADMIN_EMAIL) not created: ADMIN_PASSWORD must be at least 8 characters"
        );
        return Ok(());
    }
    let hash = hash_password(password).await?;
    // The server's TZ variable (for example Asia/Kolkata) is the administrator's starting timezone.
    let tz = canonical_timezone(&get("TZ"));
    let tz_known: bool = !tz.is_empty()
        && sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
            .bind(&tz)
            .fetch_one(&mut *tx)
            .await?;
    if !tz.is_empty() && !tz_known {
        tracing::warn!(
            "TZ={tz} isn't a timezone name Postgres knows; the default admin starts on UTC"
        );
    }
    // With both ADMIN_CURRENCY and ADMIN_LOCALE set (and valid) the administrator starts fully set up;
    // otherwise they go through the first-run setup screen like everyone else.
    let (cur, loc) = (get("ADMIN_CURRENCY").to_uppercase(), get("ADMIN_LOCALE"));
    let preset = if cur.is_empty() && loc.is_empty() {
        None
    } else {
        let cur_ok: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM currencies WHERE code = $1)")
                .bind(&cur)
                .fetch_one(&mut *tx)
                .await?;
        let loc_ok = !loc.is_empty()
            && loc.len() <= 35
            && loc
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if cur_ok && loc_ok {
            Some((cur, loc))
        } else {
            tracing::warn!(
                "ADMIN_CURRENCY and ADMIN_LOCALE must both be set to a known currency code and a locale such as en-IN; the default admin will go through first-run setup instead"
            );
            None
        }
    };
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, display_name, password_hash, is_admin, must_change_password, timezone, base_currency, locale, onboarded_at)
         VALUES ($1, 'Administrator', $2, TRUE, TRUE, $3, COALESCE($4, 'USD'), COALESCE($5, 'en-US'), CASE WHEN $4 IS NULL THEN NULL ELSE now() END)
         RETURNING id",
    )
    .bind(&email)
    .bind(hash)
    .bind(if tz_known { tz.as_str() } else { "UTC" })
    .bind(preset.as_ref().map(|p| p.0.as_str()))
    .bind(preset.as_ref().map(|p| p.1.as_str()))
    .fetch_one(&mut *tx)
    .await?;
    seed_categories(&mut tx, id).await?;
    tx.commit().await?;
    tracing::info!(
        "created the default admin (ADMIN_EMAIL); a password change is required at first sign-in"
    );
    Ok(())
}
