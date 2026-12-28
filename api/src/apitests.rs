//! The whole API against a real Postgres: each test gets the app as it is served, with an empty database of its own that
//! is dropped afterwards. They use the server in TEST_DATABASE_URL, or else DATABASE_URL (also from .env), and never
//! touch the database named there.

use std::{collections::BTreeMap, future::Future, net::SocketAddr, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{header, Method, Request, StatusCode},
    routing::get,
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{Days, Utc};
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    Connection, Executor, PgPool,
};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{jobs, latency, migrate, observe, router, AppState, Config, Role, DB_LIMITS};

const PASSWORD: &str = "a long enough password";

/// Someone at a browser: an address and the cookies they were given.
#[derive(Clone)]
struct Person {
    app: Router,
    address: SocketAddr,
    cookies: BTreeMap<String, String>,
    id: String,
    email: String,
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

impl Answer {
    #[track_caller]
    fn is(self, status: u16) -> Value {
        assert_eq!(self.status.as_u16(), status, "{}", self.body);
        self.body
    }
    fn message(&self) -> &str {
        self.body["error"]["message"].as_str().unwrap_or_default()
    }
}

impl Person {
    fn new(app: &Router) -> Self {
        let r = Uuid::new_v4();
        let b = r.as_bytes();
        // An address each, as limits go by address.
        let address = SocketAddr::from(([10, b[0], b[1], b[2]], 40_000));
        Self {
            app: app.clone(),
            address,
            cookies: BTreeMap::new(),
            id: String::new(),
            email: format!("{}@example.com", r.simple()),
        }
    }

    async fn send(&mut self, req: axum::http::request::Builder, body: Body) -> Answer {
        let cookies: Vec<String> = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let mut req = req
            .header(header::COOKIE, cookies.join("; "))
            .body(body)
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(self.address));
        let res = self.app.clone().oneshot(req).await.unwrap();
        for c in res.headers().get_all(header::SET_COOKIE) {
            let pair = c.to_str().unwrap().split(';').next().unwrap();
            let (k, v) = pair.split_once('=').unwrap();
            self.cookies.insert(k.into(), v.into());
        }
        let (parts, body) = res.into_parts();
        let bytes = to_bytes(body, usize::MAX).await.unwrap();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| String::from_utf8_lossy(&bytes).into_owned().into()),
        }
    }

    async fn ask(&mut self, method: &str, path: &str, body: Value) -> Answer {
        self.ask_with(method, path, body, &[]).await
    }

    async fn ask_with(
        &mut self,
        method: &str,
        path: &str,
        body: Value,
        headers: &[(&str, &str)],
    ) -> Answer {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/api/v1{path}"));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if body.is_null() {
            return self.send(req, Body::empty()).await;
        }
        let req = req.header(header::CONTENT_TYPE, "application/json");
        self.send(req, Body::from(body.to_string())).await
    }

    async fn get(&mut self, path: &str) -> Value {
        self.ask("GET", path, Value::Null).await.is(200)
    }

    async fn sign_in(&mut self, password: &str) -> Answer {
        let body = json!({ "email": self.email, "password": password });
        self.ask("POST", "/auth/login", body).await
    }

    /// The id of a new account.
    async fn account(&mut self, kind: &str, opening: i64) -> String {
        let mut body =
            json!({ "name": format!("My {kind}"), "type": kind, "opening_balance_minor": opening });
        if kind == "credit_card" {
            body["credit_limit_minor"] = json!(10_000_000);
        }
        let a = self.ask("POST", "/accounts", body).await;
        assert!(a.status.is_success(), "{}", a.body);
        a.body["id"].as_str().unwrap().into()
    }

    async fn balance(&mut self, account: &str) -> i64 {
        let all = self.get("/accounts").await;
        let a = all.as_array().unwrap().iter().find(|a| a["id"] == account);
        a.unwrap()["balance_minor"].as_i64().unwrap()
    }

    async fn category(&mut self, name: &str) -> String {
        let all = self.get("/categories").await;
        let c = all.as_array().unwrap().iter().find(|c| c["name"] == name);
        c.unwrap()["id"].as_str().unwrap().into()
    }

    /// The id of a new entry.
    async fn entry(&mut self, body: Value) -> String {
        let a = self.ask("POST", "/transactions", body).await;
        assert!(a.status.is_success(), "{}", a.body);
        a.body["id"].as_str().unwrap().into()
    }
}

struct App {
    router: Router,
    state: AppState,
}

impl App {
    /// Someone who has signed up. The first one in each test is the administrator.
    async fn person(&self) -> Person {
        let mut p = Person::new(&self.router);
        let body = json!({ "email": p.email, "password": PASSWORD, "display_name": "Test" });
        let me = p.ask("POST", "/auth/register", body).await.is(200);
        p.id = me["id"].as_str().unwrap().into();
        p.ask(
            "POST",
            "/me/onboarding",
            json!({ "base_currency": "INR", "locale": "en-IN", "timezone": "Asia/Kolkata", "date_format": "DD/MM/YYYY", "first_day_of_week": 1 }),
        )
        .await
        .is(200);
        p
    }
}

/// Runs a test against an app of its own, and cleans up even when it fails.
fn with_app<F, Fut>(test: F)
where
    F: FnOnce(App) -> Fut,
    Fut: Future<Output = ()> + 'static,
{
    let _ = dotenvy::dotenv();
    let url = std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("these tests need a Postgres server: set TEST_DATABASE_URL or DATABASE_URL");
    let server: PgConnectOptions = url.parse().expect("a Postgres address");
    let name = format!("pp_test_{}", Uuid::new_v4().simple());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let mut admin = sqlx::PgConnection::connect_with(&server)
            .await
            .expect("these tests need a running Postgres (docker compose ... up -d db)");
        let create = format!("CREATE DATABASE {name}");
        admin.execute(create.as_str()).await.unwrap();

        let result = match tokio::task::spawn_local(app(server.clone().database(&name))).await {
            Ok(a) => {
                let db = a.state.db.clone();
                let result = tokio::task::spawn_local(test(a)).await;
                db.close().await;
                result
            }
            Err(e) => Err(e),
        };
        let drop = format!("DROP DATABASE {name} WITH (FORCE)");
        admin.execute(drop.as_str()).await.unwrap();
        if let Err(e) = result {
            std::panic::resume_unwind(e.into_panic());
        }
    });
}

async fn app(options: PgConnectOptions) -> App {
    migrate(&options).await;
    let options = options
        .options(DB_LIMITS)
        // Nobody wants to wait ten seconds for a test.
        .options([("lock_timeout", "500ms")]);
    let state = AppState {
        db: PgPoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .unwrap(),
        cache: None,
        config: Arc::new(Config {
            cookie_secure: true,
            web_origin: "https://pennypilot.example.com".into(),
            extra_origins: vec![],
            allow_private_origins: false,
            public_url: "https://pennypilot.example.com".into(),
            providers: vec![],
            mail: None,
            s3: None,
            trust_proxy: false,
            receipt_quota_bytes: 10_000_000,
        }),
        dummy_hash: Arc::new(crate::auth::make_dummy_hash().await),
        http: reqwest::Client::new(),
        leaving: Arc::default(),
    };
    // A currency can be chosen once there is a rate for it.
    state
        .db
        .execute("INSERT INTO exchange_rates (quote, rate, as_of) VALUES ('INR', 90, '2026-11-01')")
        .await
        .unwrap();
    App {
        router: router(state.clone(), Role::All),
        state,
    }
}

async fn count(db: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

fn total(list: &Value) -> usize {
    list["items"].as_array().unwrap().len()
}

// ---- Who may do what ----

#[test]
fn signing_in_and_out() {
    with_app(|app| async move {
        let mut p = app.person().await;
        assert_eq!(p.get("/me").await["is_admin"], true);
        let mut second = app.person().await;
        assert_eq!(second.get("/me").await["is_admin"], false);

        let elsewhere = p.clone();
        p.ask("POST", "/auth/logout", Value::Null).await;
        // The session itself is over, not just forgotten by this browser.
        let mut stolen = elsewhere;
        stolen.ask("GET", "/me", Value::Null).await.is(401);

        p.sign_in("not the password").await.is(401);
        p.sign_in(PASSWORD).await.is(200);
        p.get("/me").await;

        let taken = json!({ "email": p.email, "password": PASSWORD, "display_name": "Again" });
        Person::new(&app.router)
            .ask("POST", "/auth/register", taken)
            .await
            .is(409);
    });
}

#[test]
fn strangers_get_locked_out_and_the_owner_does_not() {
    with_app(|app| async move {
        let mut owner = app.person().await;
        let mut stranger = Person::new(&app.router);
        stranger.email = owner.email.clone();
        for _ in 0..5 {
            stranger.sign_in("a guess").await.is(401);
        }
        // Even the right password is no use now.
        stranger.sign_in(PASSWORD).await.is(429);
        owner.ask("POST", "/auth/logout", Value::Null).await;
        owner.sign_in(PASSWORD).await.is(200);
    });
}

/// Every path in the API description, tried without signing in. A new route is covered as soon as it is described there,
/// which another test insists on.
#[test]
fn nothing_personal_without_signing_in() {
    with_app(|app| async move {
        let open = |path: &str| {
            path.starts_with("/auth/") || ["/health", "/ready", "/openapi.yaml"].contains(&path)
        };
        let mut path = String::new();
        let mut tried = 0;
        let mut let_in = vec![];
        for line in include_str!("../openapi.yaml").lines() {
            if let Some(p) = line.strip_prefix("  /") {
                path = format!("/{}", p.trim_end_matches(':'));
            }
            let method = line.trim().trim_end_matches(':').to_uppercase();
            let is_method = line.starts_with("    ") && !line.starts_with("     ");
            if path.is_empty() || !is_method || open(&path) {
                continue;
            }
            if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method.as_str()) {
                continue;
            }
            let id = Uuid::new_v4().to_string();
            let filled = path
                .split('/')
                .map(|x| if x.starts_with('{') { id.as_str() } else { x })
                .collect::<Vec<_>>()
                .join("/");
            let a = Person::new(&app.router)
                .ask(&method, &filled, Value::Null)
                .await;
            tried += 1;
            if a.status != StatusCode::UNAUTHORIZED {
                let_in.push(format!("{method} {path}: {}", a.status));
            }
        }
        assert!(
            tried > 80,
            "only {tried} found: has the file changed shape?"
        );
        assert!(let_in.is_empty(), "{let_in:#?}");
    });
}

#[test]
fn people_cannot_reach_each_others_things() {
    with_app(|app| async move {
        let mut a = app.person().await;
        let mut b = app.person().await;
        let account = a.account("bank", 100_000).await;
        let theirs = b.account("bank", 0).await;
        let food = a.category("Groceries").await;
        let entry = a
            .entry(json!({ "kind": "expense", "amount_minor": 5_000, "account_id": account, "category_id": food, "occurred_on": "2026-11-05" }))
            .await;

        for (method, path, body) in [
            ("DELETE", format!("/transactions/{entry}"), Value::Null),
            (
                "PUT",
                format!("/transactions/{entry}"),
                json!({ "kind": "expense", "amount_minor": 1, "account_id": theirs, "occurred_on": "2026-11-05" }),
            ),
            ("GET", format!("/transactions/{entry}/history"), Value::Null),
            (
                "PATCH",
                format!("/accounts/{account}"),
                json!({ "name": "Mine now" }),
            ),
            (
                "PATCH",
                format!("/categories/{food}"),
                json!({ "name": "Mine now" }),
            ),
            (
                "POST",
                "/transactions".into(),
                json!({ "kind": "expense", "amount_minor": 1, "account_id": account, "occurred_on": "2026-11-05" }),
            ),
            // Their own account, someone else's category; and money sent to someone else's account.
            (
                "POST",
                "/transactions".into(),
                json!({ "kind": "expense", "amount_minor": 1, "account_id": theirs, "category_id": food, "occurred_on": "2026-11-05" }),
            ),
            (
                "POST",
                "/transactions".into(),
                json!({ "kind": "transfer", "amount_minor": 1, "account_id": theirs, "to_account_id": account, "occurred_on": "2026-11-05" }),
            ),
        ] {
            let r = b.ask(method, &path, body).await;
            let nothing = r.status == 200 && r.body == json!([]);
            assert!(
                nothing || matches!(r.status.as_u16(), 400 | 404),
                "{method} {path}: {} {}",
                r.status,
                r.body
            );
        }
        assert_eq!(total(&b.get("/transactions").await), 0);
        assert_eq!(a.balance(&account).await, 95_000);
        assert_eq!(a.category("Groceries").await, food);
    });
}

#[test]
fn admin_pages_are_for_administrators() {
    with_app(|app| async move {
        let mut admin = app.person().await;
        let mut other = app.person().await;
        for path in [
            "/admin/overview",
            "/admin/latency",
            "/admin/users",
            "/admin/audit",
        ] {
            admin.get(path).await;
            other.ask("GET", path, Value::Null).await.is(403);
        }
        let promote = json!({ "is_admin": true });
        let path = format!("/admin/users/{}", other.id);
        other.ask("PATCH", &path, promote.clone()).await.is(403);
        // The last administrator can't resign.
        let path = format!("/admin/users/{}", admin.id);
        admin
            .ask("PATCH", &path, json!({ "is_admin": false }))
            .await
            .is(400);
    });
}

#[test]
fn other_websites_cannot_make_changes() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let body = json!({ "name": "X", "type": "bank" });
        for (origin, status) in [
            ("https://evil.example.net", 403),
            ("http://192.168.1.5:3000", 403),
            ("https://pennypilot.example.com", 200),
        ] {
            let a = p
                .ask_with("POST", "/accounts", body.clone(), &[("origin", origin)])
                .await;
            assert_eq!(a.status.is_success(), status == 200, "{origin}: {}", a.body);
        }
    });
}

// ---- Money ----

#[test]
fn balances_follow_every_change() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let card = p.account("credit_card", 0).await;
        let food = p.category("Groceries").await;
        let salary = p.category("Salary").await;
        p.entry(json!({ "kind": "income", "amount_minor": 50_000, "account_id": bank, "category_id": salary, "occurred_on": "2026-11-01" })).await;
        let spent = p
            .entry(json!({ "kind": "expense", "amount_minor": 20_000, "account_id": card, "category_id": food, "occurred_on": "2026-11-02" }))
            .await;
        // Paying the card moves money; it is neither income nor spending.
        p.entry(json!({ "kind": "transfer", "amount_minor": 15_000, "account_id": bank, "to_account_id": card, "occurred_on": "2026-11-03" })).await;
        // Money back on the card is less spending, not income.
        p.entry(json!({ "kind": "income", "amount_minor": 2_000, "account_id": card, "category_id": food, "occurred_on": "2026-11-04" })).await;
        assert_eq!(p.balance(&bank).await, 135_000);
        assert_eq!(p.balance(&card).await, -3_000);

        let month = "/reports/dashboard?from=2026-11-01&to=2026-11-30";
        let d = p.get(month).await;
        assert_eq!(d["income_minor"], 50_000);
        assert_eq!(d["expense_minor"], 18_000);
        assert_eq!(d["refunds_minor"], 2_000);
        assert_eq!(d["net_balance_minor"], 132_000);

        let edit = json!({ "kind": "expense", "amount_minor": 25_000, "account_id": card, "category_id": food, "occurred_on": "2026-11-02" });
        let path = format!("/transactions/{spent}");
        assert!(p.ask("PUT", &path, edit).await.status.is_success());
        assert_eq!(p.balance(&card).await, -8_000);
        assert!(p
            .ask("DELETE", &path, Value::Null)
            .await
            .status
            .is_success());
        assert_eq!(p.balance(&card).await, 17_000);
        assert_eq!(p.get(month).await["income_minor"], 50_000);
    });
}

#[test]
fn impossible_entries_are_refused() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 0).await;
        let salary = p.category("Salary").await;
        for wrong in [
            json!({ "kind": "expense", "amount_minor": 0, "account_id": bank, "occurred_on": "2026-11-01" }),
            json!({ "kind": "expense", "amount_minor": -5, "account_id": bank, "occurred_on": "2026-11-01" }),
            json!({ "kind": "gift", "amount_minor": 5, "account_id": bank, "occurred_on": "2026-11-01" }),
            json!({ "kind": "transfer", "amount_minor": 5, "account_id": bank, "to_account_id": bank, "occurred_on": "2026-11-01" }),
            json!({ "kind": "expense", "amount_minor": 5, "account_id": bank, "category_id": salary, "occurred_on": "2026-11-01" }),
        ] {
            let a = p.ask("POST", "/transactions", wrong.clone()).await;
            assert_eq!(a.status, 400, "{wrong}");
            assert!(a.message().len() > 5, "{wrong}: {}", a.body);
        }
        assert_eq!(p.balance(&bank).await, 0);
    });
}

#[test]
fn budgets_count_spending_and_not_refunds() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let card = p.account("credit_card", 0).await;
        let food = p.category("Groceries").await;
        // The day where the person is; the server's may be another month.
        let today = (Utc::now() + chrono::Duration::minutes(330)).date_naive();
        p.ask(
            "PUT",
            "/budgets",
            json!({ "category_id": food, "amount_minor": 100_000 }),
        )
        .await
        .is(200);
        for (kind, amount) in [("expense", 30_000), ("expense", 12_000), ("income", 2_000)] {
            p.entry(json!({ "kind": kind, "amount_minor": amount, "account_id": card, "category_id": food, "occurred_on": today })).await;
        }
        let b = p.get("/budgets").await;
        assert_eq!(b[0]["spent_minor"], 40_000, "{b}");
        assert_eq!(b[0]["amount_minor"], 100_000);
    });
}

#[test]
fn the_same_request_twice_counts_once() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000).await;
        let body = json!({ "kind": "expense", "amount_minor": 700, "account_id": bank, "occurred_on": "2026-11-01" });
        let key = [("idempotency-key", "one-and-the-same")];
        // At the same moment, as well as one after the other.
        let mut also = p.clone();
        let (x, y) = tokio::join!(
            p.ask_with("POST", "/transactions", body.clone(), &key),
            also.ask_with("POST", "/transactions", body.clone(), &key),
        );
        let z = p
            .ask_with("POST", "/transactions", body.clone(), &key)
            .await;
        assert_eq!(x.body["id"], y.body["id"]);
        assert_eq!(x.body["id"], z.body["id"]);
        assert!(z.headers.contains_key("idempotency-replayed"));
        assert_eq!(p.balance(&bank).await, 9_300);
        // The key for something else is a mistake, and says so.
        let other = json!({ "kind": "expense", "amount_minor": 1, "account_id": bank, "occurred_on": "2026-11-01" });
        let a = p.ask_with("POST", "/transactions", other, &key).await;
        assert!(a.status.is_client_error());
        assert_eq!(p.balance(&bank).await, 9_300);
    });
}

#[test]
fn a_statement_can_be_imported_and_undone() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let csv = "Date,Description,Debit,Credit\n01/11/2026,CORNER SHOP,250.00,\n02/11/2026,EMPLOYER LTD,,1000.50\n03/11/2026,CORNER SHOP,49.50,\n";
        let file = json!({
            "content_b64": STANDARD.encode(csv), "filename": "november.csv", "account_id": bank,
            "mapping": { "header_row": 0, "date_col": 0, "description_col": 1, "debit_col": 2, "credit_col": 3,
                         "date_format": "dmy", "decimal": ".", "invert": false },
        });
        let staged = p.ask("POST", "/imports", file).await;
        assert!(staged.status.is_success(), "{}", staged.body);
        assert_eq!(staged.body["rows"].as_array().unwrap().len(), 3);
        // Nothing counts until it is confirmed.
        assert_eq!(p.balance(&bank).await, 100_000);
        let id = staged.body["batch"]["id"].as_str().unwrap().to_string();
        p.ask("POST", &format!("/imports/{id}/commit"), Value::Null)
            .await
            .is(200);
        assert_eq!(p.balance(&bank).await, 170_100);
        assert_eq!(total(&p.get("/transactions").await), 3);
        p.ask("POST", &format!("/imports/{id}/undo"), Value::Null)
            .await
            .is(200);
        assert_eq!(p.balance(&bank).await, 100_000);
    });
}

// ---- Behind the scenes ----

#[test]
fn recurring_entries_are_posted_by_the_background_worker() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let start = Utc::now().date_naive() - Days::new(15);
        let rule = json!({ "kind": "expense", "amount_minor": 1_000, "account_id": bank, "payee": "Newspaper",
                           "frequency": "weekly", "start_on": start, "mode": "auto_post", "max_occurrences": 3 });
        let a = p.ask("POST", "/recurring", rule).await;
        assert!(a.status.is_success(), "{}", a.body);

        // Tests don't go out to the internet for exchange rates.
        app.state
            .db
            .execute("INSERT INTO jobs (kind, dedupe_key, run_at) VALUES ('exchange rates', 'regular:exchange rates', now() + interval '1 day')")
            .await
            .unwrap();
        // Two of them, as in production: each date is still posted once.
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let workers = [
            tokio::spawn(jobs::worker(app.state.clone(), stopping.clone())),
            tokio::spawn(jobs::worker(app.state.clone(), stopping)),
        ];
        for _ in 0..100 {
            let left = "SELECT count(*) FROM jobs WHERE run_at <= now() AND finished_at IS NULL";
            let posted = "SELECT count(*) FROM transactions";
            if count(&app.state.db, posted).await >= 3 && count(&app.state.db, left).await == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        stop.send(true).unwrap();
        for w in workers {
            w.await.unwrap();
        }
        assert_eq!(p.balance(&bank).await, 97_000);
        let trouble = "SELECT count(*) FROM jobs WHERE last_error IS NOT NULL OR attempts > 0";
        assert_eq!(count(&app.state.db, trouble).await, 0);
    });
}

/// Rows in every table, apart from the sign-in records, which are kept on purpose.
async fn rows(db: &PgPool) -> BTreeMap<String, i64> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' AND tablename NOT IN ('auth_events', '_sqlx_migrations')",
    )
    .fetch_all(db)
    .await
    .unwrap();
    let mut out = BTreeMap::new();
    for t in tables {
        let n = count(db, &format!("SELECT count(*) FROM {t}")).await;
        out.insert(t, n);
    }
    out
}

#[test]
fn deleting_an_account_leaves_nothing_behind() {
    with_app(|app| async move {
        app.person().await;
        let before = rows(&app.state.db).await;

        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let cash = p.account("cash", 0).await;
        let food = p.category("Groceries").await;
        let entry = p
            .entry(json!({ "kind": "expense", "amount_minor": 500, "account_id": bank, "category_id": food, "occurred_on": "2026-11-01", "tags": ["weekly"] }))
            .await;
        let edit = json!({ "kind": "expense", "amount_minor": 600, "account_id": bank, "category_id": food, "occurred_on": "2026-11-01" });
        p.ask_with(
            "PUT",
            &format!("/transactions/{entry}"),
            edit,
            &[("idempotency-key", "an-edit")],
        )
        .await;
        p.entry(json!({ "kind": "transfer", "amount_minor": 500, "account_id": bank, "to_account_id": cash, "occurred_on": "2026-11-01" })).await;
        p.ask(
            "PUT",
            "/budgets",
            json!({ "category_id": food, "amount_minor": 1_000 }),
        )
        .await
        .is(200);
        let goal = json!({ "name": "Bicycle", "target_minor": 50_000 });
        assert!(p.ask("POST", "/goals", goal).await.status.is_success());
        let gold = json!({ "name": "Gold", "class": "gold", "value_minor": 50_000 });
        p.ask("POST", "/holdings", gold).await;
        let pdf = Request::builder()
            .method(Method::POST)
            .uri(format!(
                "/api/v1/transactions/{entry}/receipts?name=bill.pdf"
            ))
            .header(header::CONTENT_TYPE, "application/pdf");
        let receipt = p
            .send(
                pdf,
                Body::from("%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF"),
            )
            .await;
        assert!(receipt.status.is_success(), "{}", receipt.body);

        let during = rows(&app.state.db).await;
        for t in [
            "transactions",
            "transaction_history",
            "budgets",
            "goals",
            "receipts",
            "idempotency_keys",
        ] {
            assert!(during[t] > before[t], "nothing in {t} to delete");
        }
        let wrong = json!({ "password": "not it", "confirm": "DELETE" });
        p.ask("DELETE", "/me/account", wrong).await.is(400);
        let right = json!({ "password": PASSWORD, "confirm": "DELETE" });
        assert!(p
            .ask("DELETE", "/me/account", right)
            .await
            .status
            .is_success());
        assert_eq!(rows(&app.state.db).await, before);
    });
}

#[test]
fn a_locked_row_is_a_busy_answer_and_not_a_long_wait() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 0).await;
        let mut other = app.state.db.begin().await.unwrap();
        other
            .execute("SELECT 1 FROM accounts FOR UPDATE")
            .await
            .unwrap();
        let path = format!("/accounts/{bank}");
        let rename = json!({ "name": "Renamed" });
        p.ask("PATCH", &path, rename.clone()).await.is(503);
        other.rollback().await.unwrap();
        p.ask("PATCH", &path, rename).await.is(200);
        let limit: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(limit, "45s");
    });
}

#[test]
fn requests_are_timed_by_route_without_naming_anything() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let id = Uuid::new_v4();
        let a = p
            .ask_with(
                "GET",
                &format!("/transactions/{id}/history?secret=1"),
                Value::Null,
                &[("x-request-id", "from-the-balancer")],
            )
            .await;
        assert_eq!(a.headers["x-request-id"], "from-the-balancer");
        latency::flush(&app.state.db).await;
        let of = |route: &str| {
            format!("SELECT COALESCE(sum(requests), 0)::bigint FROM request_stats WHERE route LIKE '{route}'")
        };
        let pattern = "GET /api/v1/transactions/{id}/history";
        // At least: the count is for the whole process, so for tests running beside this one too.
        assert!(count(&app.state.db, &of(pattern)).await >= 1);
        assert_eq!(count(&app.state.db, &of("%secret%")).await, 0);
        assert_eq!(count(&app.state.db, &of(&format!("%{id}%"))).await, 0);
        assert!(p.get("/admin/latency").await["p95_ms"].is_number());
    });
}

#[test]
fn administrators_hear_about_trouble_once() {
    with_app(|app| async move {
        let mut admin = app.person().await;
        let mut other = app.person().await;
        let db = &app.state.db;
        latency::watch(&app.state).await.unwrap();
        assert_eq!(count(db, "SELECT count(*) FROM notifications").await, 0);
        db.execute("INSERT INTO request_stats VALUES (now(), 'GET /slow', 5000, 200, 0)")
            .await
            .unwrap();
        db.execute("INSERT INTO backup_runs (started_at, finished_at, ok, detail) VALUES (now(), now() - interval '2 hours', FALSE, 'disk full')")
            .await
            .unwrap();
        latency::watch(&app.state).await.unwrap();
        latency::watch(&app.state).await.unwrap();
        let heard = admin.get("/notifications").await.to_string();
        assert!(
            heard.contains("is slow") && heard.contains("good backup"),
            "{heard}"
        );
        assert_eq!(count(db, "SELECT count(*) FROM notifications").await, 2);
        assert!(!other
            .get("/notifications")
            .await
            .to_string()
            .contains("slow"));
        let o = admin.get("/admin/overview").await;
        assert_eq!(o["last_backup"]["detail"], "disk full");
        assert_eq!(o["last_good_backup_at"], Value::Null);
    });
}

#[tokio::test]
async fn a_crash_in_one_request_is_an_error_like_any_other() {
    async fn boom() {
        panic!("on purpose");
    }
    let app = Router::new()
        .route("/", get(boom))
        .layer(tower_http::catch_panic::CatchPanicLayer::custom(
            observe::panicked,
        ))
        .layer(axum::middleware::from_fn(observe::request));
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), 500);
    assert!(res.headers().contains_key("x-request-id"));
    let body = to_bytes(res.into_body(), 10_000).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("Something went wrong on our side"));
}

// ---- Going back a version ----

#[test]
fn an_older_version_starts_on_a_newer_database() {
    with_app(|app| async move {
        app.state
            .db
            .execute("INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (999999, 'from the future', TRUE, '\\x00', 0)")
            .await
            .unwrap();
        migrate(&app.state.db.connect_options()).await;
        app.person().await;
    });
}

/// After an upgrade that goes wrong, the version before runs on the database the new one left. So a change may add, but
/// what the last version reads and writes has to stay. Take things away one release later, marked `-- breaking:` with
/// the oldest version that can do without.
#[test]
fn new_migrations_leave_the_last_version_working() {
    // The first ones are older than going back at all.
    const SINCE: i64 = 11;
    let taking = [
        "DROP TABLE",
        "DROP COLUMN",
        "RENAME",
        "SET NOT NULL",
        " TYPE ",
        "DROP VIEW",
    ];
    for m in sqlx::migrate!("./migrations").iter() {
        let sql = m.sql.to_string();
        if m.version <= SINCE || sql.contains("-- breaking:") {
            continue;
        }
        for t in taking {
            assert!(
                !sql.to_uppercase().contains(t),
                "migration {} has {t}, which the last version may not survive (see the comment on this test)",
                m.version
            );
        }
    }
}
