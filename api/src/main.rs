mod accounts;
mod admin;
mod adminapp;
mod alerts;
mod analytics;
#[cfg(test)]
mod apitests;
mod auth;
mod balances;
mod breaker;
mod budgets;
mod cache;
mod corrections;
mod emails;
mod envelopes;
mod error;
mod fx;
mod guard;
mod idempotency;
mod imports;
mod insights;
mod investments;
mod jobs;
mod latency;
mod loans;
mod mailer;
mod manage;
mod market;
mod oauth;
mod observe;
mod pdfstmt;
mod photo;
mod planning;
mod receipts;
mod recurring;
mod reminders;
mod reports;
mod reset;
mod series;
mod sheets;
mod storage;
mod summary;
mod tokens;
mod twofa;
mod txns;
mod unconfirmed;

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    Connection,
};
use tower_http::{catch_panic::CatchPanicLayer, compression::CompressionLayer, cors::CorsLayer};

#[derive(Clone)]
pub struct Config {
    pub cookie_secure: bool,
    pub web_origin: String,
    /// Additional browser origins allowed to make state-changing requests (e.g. an HTTPS domain), comma-separated in EXTRA_ORIGINS.
    pub extra_origins: Vec<String>,
    /// Dev convenience: also accept browser origins on private LAN addresses (phone on the same Wi-Fi).
    pub allow_private_origins: bool,
    /// Browser-facing base URL, used for OAuth redirect URIs and post-login redirects (defaults to WEB_ORIGIN).
    pub public_url: String,
    pub providers: Vec<oauth::ProviderConfig>,
    /// None when SMTP_HOST isn't set.
    pub mail: Option<mailer::MailConfig>,
    /// Some when RECEIPTS_STORAGE=s3; receipts then go to the bucket instead of the database.
    pub s3: Option<storage::S3>,
    /// Trust X-Forwarded-For for the client address (only when behind a proxy that sets it). TRUST_PROXY=true.
    pub trust_proxy: bool,
    /// Per-user receipt storage cap in bytes (RECEIPT_QUOTA_MB, default 500).
    pub receipt_quota_bytes: i64,
}

impl Config {
    fn from_env() -> Self {
        Self {
            cookie_secure: std::env::var("COOKIE_SECURE")
                .map(|v| v == "true")
                .unwrap_or(true),
            web_origin: std::env::var("WEB_ORIGIN")
                .unwrap_or_else(|_| "http://localhost:3000".into()),
            extra_origins: std::env::var("EXTRA_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            allow_private_origins: std::env::var("ALLOW_PRIVATE_ORIGINS")
                .is_ok_and(|v| v == "true"),
            public_url: std::env::var("PUBLIC_URL").unwrap_or_else(|_| {
                std::env::var("WEB_ORIGIN").unwrap_or_else(|_| "http://localhost:3000".into())
            }),
            providers: oauth::load_providers(),
            mail: mailer::MailConfig::from_env(),
            s3: storage::from_env().unwrap_or_else(|e| panic!("{e}")),
            trust_proxy: std::env::var("TRUST_PROXY").is_ok_and(|v| v == "true"),
            receipt_quota_bytes: std::env::var("RECEIPT_QUOTA_MB")
                .ok()
                .and_then(|v| v.trim().parse::<i64>().ok())
                .filter(|v| *v > 0)
                .unwrap_or(500)
                * 1024
                * 1024,
        }
    }
}

/// True for http(s) origins whose host is a private IPv4 address (10/8, 172.16/12, 192.168/16) or `*.local`.
fn is_private_origin(origin: &str) -> bool {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    let Some(rest) = rest else { return false };
    let host = rest.split(['/', ':']).next().unwrap_or("");
    if host.ends_with(".local") {
        return true;
    }
    match host.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => ip.is_private(),
        Err(_) => false,
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: sqlx::PgPool,
    /// Some when REDIS_URL is set.
    pub cache: Option<Arc<cache::Cache>>,
    pub config: Arc<Config>,
    pub dummy_hash: Arc<String>,
    pub http: reqwest::Client,
    /// Set when this copy is about to stop.
    pub leaving: Arc<AtomicBool>,
}

/// CSRF defence for cookie sessions: browsers always send Origin on cross-site unsafe requests,
/// so reject any state-changing request whose Origin isn't our web origin.
/// Postgres text cannot hold NUL, and no legitimate field does either: refuse it up front with a clear message
/// instead of letting it surface as a 500 from deep inside a handler.
const MAX_JSON_BODY: usize = 2 * 1024 * 1024;
const MAX_IMPORT_JSON: usize = 40 * 1024 * 1024;

async fn reject_nul(req: Request, next: Next) -> Response {
    let nul_msg = || {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": { "code": "bad_request", "message": "text can't contain a NUL character" } })),
        )
            .into_response()
    };
    if req
        .uri()
        .query()
        .is_some_and(|q| q.to_ascii_lowercase().contains("%00"))
    {
        return nul_msg();
    }
    let req_is_import = req.uri().path().contains("/imports");
    let is_json = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if !is_json {
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    // Ordinary JSON is small; only statement imports (base64 files) legitimately need more.
    let limit = if req_is_import {
        MAX_IMPORT_JSON
    } else {
        MAX_JSON_BODY
    };
    let Ok(bytes) = axum::body::to_bytes(body, limit).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    if bytes.windows(6).any(|w| w.eq_ignore_ascii_case(b"\\u0000")) || bytes.contains(&0) {
        return nul_msg();
    }
    next.run(Request::from_parts(parts, axum::body::Body::from(bytes)))
        .await
}

async fn origin_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let unsafe_method = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if unsafe_method {
        if let Some(origin) = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        {
            if origin != state.config.web_origin
                && !state.config.extra_origins.iter().any(|o| o == origin)
                && !(state.config.allow_private_origins && is_private_origin(origin))
            {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({
                        "error": { "code": "forbidden", "message": "cross-origin request blocked" }
                    })),
                )
                    .into_response();
            }
        }
    }
    next.run(req).await
}

/// The API description, kept in sync with the router by the `openapi_covers_every_route` test.
async fn openapi_spec() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
        include_str!("../openapi.yaml"),
    )
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// What this copy of the API does. All of it by default; with many copies the background work can have its own.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    All,
    Api,
    Worker,
}

impl Role {
    fn from_env() -> Self {
        match std::env::var("APP_ROLE").unwrap_or_default().trim() {
            "" | "all" => Self::All,
            "api" => Self::Api,
            "worker" => Self::Worker,
            other => panic!("APP_ROLE must be all, api or worker, not {other:?}"),
        }
    }
}

/// For the load balancer: whether to send requests here. Leaves the database out of it. When that is down it is down for
/// every copy, and taking them all away would only replace a clear message with a worse one.
async fn ready(State(state): State<AppState>) -> StatusCode {
    if state.leaving.load(Ordering::Relaxed) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    }
}

/// Long enough for a load balancer to notice this copy is leaving.
const NOTICE: Duration = Duration::from_secs(5);
/// After that, how long requests and jobs in hand get to finish.
const FAREWELL: Duration = Duration::from_secs(60);

/// Waits to be told to stop. When it's Docker asking, keeps serving a moment longer while saying "not here" to the load
/// balancer; when it's someone at a keyboard (Ctrl-C), doesn't make them wait.
async fn stop_signal(leaving: Arc<AtomicBool>) {
    #[cfg(unix)]
    let asked = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => s.recv().await,
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let asked = std::future::pending::<Option<()>>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = asked => {
            tracing::info!("asked to stop: finishing what is in hand");
            leaving.store(true, Ordering::Relaxed);
            tokio::time::sleep(NOTICE).await;
        }
    }
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    match sqlx::query("SELECT 1").execute(&state.db).await {
        Ok(_) => (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "status": "db_unavailable" })),
        ),
    }
}

/// Everything the API answers, with the checks around it.
fn router(state: AppState, role: Role) -> Router {
    let api = Router::new()
        .merge(auth::routes())
        .merge(accounts::routes())
        .merge(txns::routes())
        .merge(unconfirmed::routes())
        .merge(loans::routes())
        .merge(manage::routes())
        .merge(reports::routes())
        .merge(recurring::routes())
        .merge(series::routes())
        .merge(investments::routes())
        .merge(fx::routes())
        .merge(oauth::routes())
        .merge(planning::routes())
        .merge(market::routes())
        .merge(receipts::routes())
        .merge(analytics::routes())
        .merge(envelopes::routes())
        .merge(insights::routes())
        .merge(imports::routes())
        .merge(admin::routes())
        .merge(reset::routes())
        .merge(emails::routes())
        .merge(twofa::routes())
        .merge(adminapp::routes())
        .merge(summary::routes())
        .merge(tokens::routes())
        .layer(middleware::from_fn_with_state(state.clone(), cache::layer))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            idempotency::layer,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            guard::admin_area,
        ));

    let cors = CorsLayer::new()
        .allow_origin(
            state
                .config
                .web_origin
                .parse::<HeaderValue>()
                .expect("valid WEB_ORIGIN"),
        )
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::HeaderName::from_static("idempotency-key"),
        ])
        .allow_credentials(true);

    let checks = Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready));
    if role == Role::Worker {
        return checks.with_state(state);
    }
    checks
        .route("/openapi.yaml", get(openapi_spec))
        .nest("/api/v1", api)
        .layer(middleware::from_fn_with_state(state.clone(), origin_guard))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn(reject_nul))
        .layer(middleware::from_fn_with_state(state.clone(), guard::edge))
        .layer(cors)
        // For programs that call the API directly. Browsers come through the web app, which compresses for them.
        .layer(CompressionLayer::new())
        .layer(CatchPanicLayer::custom(observe::panicked))
        .layer(middleware::from_fn(observe::request))
        .with_state(state)
}

/// The longest the database works on one query, waits for something another one is changing, or keeps a transaction open
/// for a request that has gone quiet. A query outlives the request that asked for it, so without these a few slow ones
/// could hold every connection.
const DB_LIMITS: [(&str, &str); 3] = [
    ("statement_timeout", "45s"),
    ("lock_timeout", "10s"),
    ("idle_in_transaction_session_timeout", "60s"),
];

/// Brings the database up to date, without the limits above: a big table can take a while. Changes this version hasn't
/// heard of are fine. They come from a newer one that was rolled back, and newer versions only add (see the test
/// `new_migrations_leave_the_last_version_working`).
async fn migrate(options: &PgConnectOptions) {
    let mut db = sqlx::PgConnection::connect_with(options)
        .await
        .expect("connect to database");
    let mut migrator = sqlx::migrate!("./migrations");
    migrator.set_ignore_missing(true);
    migrator.run(&mut db).await.expect("run migrations");
    let _ = db.close().await;
}

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();
    let telemetry = observe::start();

    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let config = Config::from_env();

    let options: PgConnectOptions = database_url
        .parse()
        .expect("DATABASE_URL must be a Postgres address");
    migrate(&options).await;
    let db = PgPoolOptions::new()
        .max_connections(
            // Per copy: together they must stay under what Postgres allows (100 unless changed).
            std::env::var("DB_MAX_CONNECTIONS")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map_or(10, |v| {
                    v.trim()
                        .parse()
                        .expect("DB_MAX_CONNECTIONS must be a number")
                }),
        )
        // Better a quick "busy, try again" than a long queue of requests nobody is waiting for any more.
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options.options(DB_LIMITS))
        .await
        .expect("connect to database");

    let cache = cache::Cache::from_env()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .map(Arc::new);
    tracing::info!("cache: {}", if cache.is_some() { "Redis" } else { "off" });

    let state = AppState {
        db,
        cache,
        config: Arc::new(config),
        dummy_hash: Arc::new(auth::make_dummy_hash().await),
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .user_agent("penny-pilot")
            .build()
            .expect("http client"),
        leaving: Arc::default(),
    };

    if let Err(e) = auth::bootstrap_admin(&state).await {
        tracing::error!("admin bootstrap failed: {e}");
    }
    if let Some(s3) = &state.config.s3 {
        match s3.ensure_bucket(&state.http).await {
            Ok(()) => tracing::info!("receipt storage: S3 bucket ready"),
            Err(e) => tracing::error!("receipt storage: {e}"),
        }
    } else {
        tracing::info!("receipt storage: database");
    }

    let role = Role::from_env();
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let worker = (role != Role::Api).then(|| tokio::spawn(jobs::worker(state.clone(), stopping)));

    if role != Role::Worker {
        tokio::spawn(latency::keep_flushing(state.db.clone()));
    }

    let app = router(state.clone(), role);
    let listener = tokio::net::TcpListener::bind(&bind).await.expect("bind");
    tracing::info!("listening on {bind}");
    let (closing, closed) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown({
        let leaving = state.leaving.clone();
        async move {
            stop_signal(leaving).await;
            let _ = stop.send(true);
            let _ = closing.send(());
        }
    });
    let finished = async {
        server.await.expect("server");
        if let Some(w) = worker {
            let _ = w.await;
        }
    };
    let out_of_time = async {
        // Never, unless it was asked to stop.
        if closed.await.is_err() {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(FAREWELL).await;
    };
    tokio::select! {
        _ = finished => tracing::info!("stopped"),
        _ = out_of_time => tracing::warn!("stopped with work unfinished"),
    }
    latency::flush(&state.db).await;
    telemetry.stop().await;
}

#[cfg(test)]
mod tests {
    use super::is_private_origin;

    /// Every `.route("...")` in the source must be documented in openapi.yaml, so the spec cannot silently rot.
    #[test]
    fn openapi_covers_every_route() {
        let spec = include_str!("../openapi.yaml");
        let sources = [
            include_str!("accounts.rs"),
            include_str!("unconfirmed.rs"),
            include_str!("loans.rs"),
            include_str!("manage.rs"),
            include_str!("auth.rs"),
            include_str!("fx.rs"),
            include_str!("main.rs"),
            include_str!("admin.rs"),
            include_str!("adminapp.rs"),
            include_str!("reset.rs"),
            include_str!("summary.rs"),
            include_str!("tokens.rs"),
            include_str!("emails.rs"),
            include_str!("twofa.rs"),
            include_str!("imports.rs"),
            include_str!("insights.rs"),
            include_str!("latency.rs"),
            include_str!("oauth.rs"),
            include_str!("envelopes.rs"),
            include_str!("analytics.rs"),
            include_str!("market.rs"),
            include_str!("receipts.rs"),
            include_str!("planning.rs"),
            include_str!("recurring.rs"),
            include_str!("investments.rs"),
            include_str!("reports.rs"),
            include_str!("txns.rs"),
        ];
        let mut missing = vec![];
        for src in sources {
            for part in src.split(".route(").skip(1) {
                let path: String = part
                    .trim_start()
                    .trim_start_matches('"')
                    .chars()
                    .take_while(|c| *c != '"')
                    .collect();
                if path.starts_with('/') && !spec.contains(&format!("\n  {path}:")) {
                    missing.push(path);
                }
            }
        }
        assert!(missing.is_empty(), "undocumented routes: {missing:?}");
    }

    #[test]
    fn private_origins() {
        assert!(is_private_origin("http://192.168.1.20:3000"));
        assert!(is_private_origin("http://10.5.5.61:3000"));
        assert!(is_private_origin("http://172.20.0.4:3000"));
        assert!(is_private_origin("http://macbook.local:3000"));
        assert!(!is_private_origin("http://172.32.0.1:3000"));
        assert!(!is_private_origin("http://8.8.8.8:3000"));
        assert!(!is_private_origin("https://evil.example.com"));
        assert!(!is_private_origin("http://192.168.1.20.evil.com"));
    }
}
