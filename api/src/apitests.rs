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
use chrono::{Datelike, Days, Months, Utc};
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

    /// Makes every account look years old, so that payments of the last months fall within its history.
    async fn age_accounts(&self) {
        sqlx::query("UPDATE accounts SET created_at = now() - interval '5 years'")
            .execute(&self.state.db)
            .await
            .unwrap();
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
        app.age_accounts().await;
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
fn a_suggestion_becomes_an_investment_from_the_payments_that_really_happened() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        let today = (Utc::now() + chrono::Duration::minutes(330)).date_naive();
        // The 10th of this month or the last one, whichever has been, and months counted back from it.
        let ten = today.with_day(10).unwrap();
        let ten = if ten > today {
            ten - Months::new(1)
        } else {
            ten
        };
        let back = |n: u32| (ten - Months::new(n)).to_string();
        // A running SIP with one month missing, and an RD that stopped five months ago.
        for (amount, text, months) in [
            (500_000, "AXIS SIP 88", vec![5, 4, 3, 1, 0]),
            (200_000, "RD INSTALLMENT 7", vec![8, 7, 6]),
        ] {
            for m in months {
                p.entry(json!({ "kind": "expense", "amount_minor": amount, "account_id": bank, "occurred_on": back(m), "payee": text })).await;
            }
        }
        let before = p.balance(&bank).await;
        let all = p.get("/recurring/suggestions").await;
        let (sip, rd) = (all[0].clone(), all[1].clone());
        assert_eq!(
            (&sip["investment"], &sip["lapsed"]),
            (&json!("sip"), &json!(false))
        );
        assert_eq!(
            (&rd["investment"], &rd["lapsed"]),
            (&json!("rd"), &json!(true))
        );
        assert_eq!(rd["first_on"], json!(back(8)));

        let plan = |s: &Value, ended: bool| {
            json!({ "kind": s["investment"], "name": "Plan", "from_account_id": bank, "amount_minor": s["amount_minor"],
                "frequency": s["frequency"], "interval_n": s["interval_n"], "start_on": s["next_on"],
                "from_past_payments": true, "ended": ended, "already_invested_minor": 100 })
        };
        let a = p
            .ask("POST", "/investments", plan(&sip, false))
            .await
            .is(200);
        assert_eq!(a["invested_minor"], 5 * 500_000 + 100);
        assert_eq!(
            (&a["status"], &a["next_instalment_on"]),
            (&json!("active"), &sip["next_on"])
        );
        let b = p.ask("POST", "/investments", plan(&rd, true)).await.is(200);
        assert_eq!(b["invested_minor"], 3 * 200_000 + 100);
        assert_eq!(
            (&b["status"], &b["next_instalment_on"]),
            (&json!("ended"), &Value::Null)
        );

        // Moved, not repeated: the bank balance is the same and nothing counts as spending any more.
        assert_eq!(p.balance(&bank).await, before);
        let spent = p.get("/transactions?kind=expense").await;
        assert_eq!(spent["items"], json!([]));
        assert_eq!(p.get("/recurring/suggestions").await, json!([]));
        // Sent twice, or for payments that have gone: refused, and no empty plan is left behind.
        p.ask("POST", "/investments", plan(&rd, true)).await.is(400);
        assert_eq!(
            p.get("/investments").await["items"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(p.get("/accounts").await.as_array().unwrap().len(), 3);
    });
}

#[test]
fn people_already_here_get_the_salaries_categories_once() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let staff = |all: &Value| {
            let all = all.as_array().unwrap().clone();
            let top = all.iter().find(|c| c["name"] == "Salaries").unwrap();
            assert_eq!(top["kind"], "expense");
            let under = all.iter().filter(|c| c["parent_id"] == top["id"]);
            under
                .map(|c| c["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let new = staff(&p.get("/categories").await);
        assert_eq!(new.len(), 9);
        let update = include_str!("../migrations/0012_salaries_categories.sql");

        // Someone from before, who had made a "maid" of their own.
        sqlx::query("DELETE FROM categories WHERE name = 'Salaries'")
            .execute(&app.state.db)
            .await
            .unwrap();
        p.ask(
            "POST",
            "/categories",
            json!({ "name": "maid", "kind": "expense" }),
        )
        .await
        .is(200);
        let mut db = app.state.db.acquire().await.unwrap();
        for _ in 0..2 {
            db.execute(update).await.unwrap();
        }
        let all: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM categories WHERE lower(name) IN ('salaries', 'maid')",
        )
        .fetch_all(&app.state.db)
        .await
        .unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        let mut now = staff(&p.get("/categories").await);
        now.push("Maid".into());
        now.sort();
        // The same list as a new account's.
        assert_eq!(now, new);
    });
}

#[test]
fn a_statements_opening_balance_is_used_asked_about_or_left_alone() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let file = |text: &str| {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(text)
        };
        let send = |account: &str, text: &str| {
            json!({ "content_b64": file(text), "filename": "s.csv", "account_id": account, "remember": false,
                "mapping": { "header_row": 0, "date_col": 0, "description_col": 1, "amount_col": 2, "debit_col": null, "credit_col": null,
                    "reference_col": null, "date_format": "dmy", "decimal": ".", "invert": false } })
        };
        let table = "Date,Description,Amount\n";
        let half1 = "05/01/2026,Shop,-1000.00\n10/02/2026,Pay,4000.00\n";
        let half2 = "05/06/2026,Shop two,-500.00\n10/07/2026,Pay two,1500.00\n";
        let summary = |o: &str, c: &str| {
            format!("STATEMENT SUMMARY :-\nOpening Balance,Dr Count,Cr Count,Debits,Credits,Closing Bal\n{o},2,2,1500.00,5500.00,{c}\n")
        };
        let year = format!(
            "{table}{half1}{half2}{}",
            summary("\"5,000.00\"", "\"9,000.00\"")
        );

        // A new account with nothing filled in simply takes it, and undoing gives it back.
        let new = p.account("bank", 0).await;
        let d = p.ask("POST", "/imports", send(&new, &year)).await.is(201);
        assert_eq!(d["balance"]["kind"], "set");
        let first = format!("/imports/{}", d["batch"]["id"].as_str().unwrap());
        p.ask("POST", &format!("{first}/commit"), json!({}))
            .await
            .is(200);
        assert_eq!(p.balance(&new).await, 900_000);
        // The same statement again has nothing left to ask.
        let again = p.ask("POST", "/imports", send(&new, &year)).await.is(201);
        assert_eq!(again["balance"], Value::Null);
        p.ask("POST", &format!("{first}/undo"), json!({}))
            .await
            .is(200);
        assert_eq!(p.balance(&new).await, 0);

        // 10,000 on 1 June and entries since. The year's statement says it was 8,000.
        let june = format!("{table}{half2}");
        for (answer, balance) in [("statement", 900_000), ("keep", 1_100_000)] {
            let old = p.account("bank", 1_000_000).await;
            let d = p.ask("POST", "/imports", send(&old, &june)).await.is(201);
            assert_eq!(
                d["balance"],
                Value::Null,
                "nothing is known, so nothing is asked"
            );
            let path = format!("/imports/{}/commit", d["batch"]["id"].as_str().unwrap());
            p.ask("POST", &path, json!({})).await.is(200);
            assert_eq!(p.balance(&old).await, 1_100_000);

            let d = p.ask("POST", "/imports", send(&old, &year)).await.is(201);
            let b = &d["balance"];
            assert_eq!((&b["kind"], &b["gap"]), (&json!("ask"), &json!(false)));
            assert_eq!(d["summary"]["to_import"], 2);
            assert_eq!(b[format!("balance_with_{answer}_minor")], balance);
            let path = format!("/imports/{}", d["batch"]["id"].as_str().unwrap());
            p.ask(
                "POST",
                &format!("{path}/commit"),
                json!({ "opening": answer }),
            )
            .await
            .is(200);
            assert_eq!(p.balance(&old).await, balance);
            // The answer is remembered: the same statement again says at most that the two disagree.
            let again = p.ask("POST", "/imports", send(&old, &year)).await.is(201);
            let kind = &again["balance"]["kind"];
            assert_eq!(
                kind,
                &if answer == "keep" {
                    json!("differs")
                } else {
                    Value::Null
                }
            );
            p.ask("POST", &format!("{path}/undo"), json!({}))
                .await
                .is(200);
            assert_eq!(p.balance(&old).await, 1_100_000);
        }

        // A later statement never asks, whatever it opened with. A running balance beside the rows works as well.
        let later = p.account("bank", 100_000).await;
        p.entry(json!({ "kind": "expense", "amount_minor": 100, "account_id": later, "occurred_on": "2025-12-01" })).await;
        let running = "Date,Description,Amount,Closing Balance\n05/01/2026,Shop,-1.00,998.00\n06/01/2026,Shop,-2.00,996.00\n";
        let d = p
            .ask("POST", "/imports", send(&later, running))
            .await
            .is(201);
        assert_eq!(d["balance"], Value::Null);
        let d = p
            .ask(
                "POST",
                "/imports",
                send(&later, &running.replace("99", "88")),
            )
            .await
            .is(201);
        assert_eq!(d["balance"]["kind"], "differs");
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

#[test]
fn transfers_in_a_statement_leave_the_other_accounts_balance_right() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 0).await;
        // Savings held 50,000 before its first entry in June. The wallet was given 2,000 and has no entries. The card
        // was never given a balance.
        let savings = p.account("savings", 5_000_000).await;
        let wallet = p.account("wallet", 200_000).await;
        let card = p.account("credit_card", 0).await;
        p.entry(json!({ "kind": "income", "amount_minor": 100_000, "account_id": savings, "occurred_on": "2026-06-01" })).await;
        let text = "Date,Description,Amount\n05/01/2026,To savings,-1000.00\n06/01/2026,To wallet,-300.00\n07/01/2026,To card,-70.00\n05/07/2026,To savings again,-20.00\n";
        use base64::Engine;
        let body = json!({ "content_b64": base64::engine::general_purpose::STANDARD.encode(text), "filename": "s.csv",
            "account_id": bank, "remember": false,
            "mapping": { "header_row": 0, "date_col": 0, "description_col": 1, "amount_col": 2, "debit_col": null, "credit_col": null,
                "reference_col": null, "date_format": "dmy", "decimal": ".", "invert": false } });
        for (included, wallet_holds) in [(true, 200_000), (false, 230_000)] {
            let d = p.ask("POST", "/imports", body.clone()).await.is(201);
            assert_eq!(d["other_balances"], json!([]), "nothing is a transfer yet");
            let path = format!("/imports/{}", d["batch"]["id"].as_str().unwrap());
            let mut d = d;
            for (n, to) in [&savings, &wallet, &card, &savings].into_iter().enumerate() {
                let row = d["rows"][n]["id"].clone();
                d = p
                    .ask(
                        "PATCH",
                        &path,
                        json!({ "ids": [row], "transfer_account_id": to }),
                    )
                    .await
                    .is(200);
            }
            let o = d["other_balances"].as_array().unwrap();
            assert_eq!(o.len(), 2, "{o:?}");
            let of = |id: &str| o.iter().find(|x| x["account_id"] == id).unwrap();
            assert_eq!(of(&savings)["first_entry_on"], "2026-06-01");
            assert_eq!(of(&savings)["transfers"], 1);
            assert_eq!(of(&wallet)["first_entry_on"], Value::Null);
            assert_eq!(of(&wallet)["balance_with_minor"], 230_000);
            let mut answers = json!({});
            answers[&wallet] = json!(included);
            p.ask(
                "POST",
                &format!("{path}/commit"),
                json!({ "included": answers }),
            )
            .await
            .is(200);
            // January's was already part of the 50,000, July's was not.
            assert_eq!(p.balance(&savings).await, 5_102_000);
            assert_eq!(p.balance(&wallet).await, wallet_holds);
            assert_eq!(p.balance(&card).await, 7_000);
            p.ask("POST", &format!("{path}/undo"), json!({}))
                .await
                .is(200);
            assert_eq!(p.balance(&savings).await, 5_100_000);
            assert_eq!(p.balance(&wallet).await, 200_000);
            assert_eq!(p.balance(&card).await, 0);
        }
    });
}

/// A statement as an import request: date, text, amount, and lines printed around the table.
fn statement(account: &str, rows: &str, around: &str) -> Value {
    use base64::Engine;
    let text = format!("Date,Description,Amount\n{rows}{around}");
    json!({ "content_b64": base64::engine::general_purpose::STANDARD.encode(text), "filename": "s.csv", "account_id": account, "remember": false,
        "mapping": { "header_row": 0, "date_col": 0, "description_col": 1, "amount_col": 2, "debit_col": null, "credit_col": null,
            "reference_col": null, "date_format": "dmy", "decimal": ".", "invert": false } })
}

impl Person {
    /// Imports it with everything as suggested. The path of the import, and what the review showed.
    async fn import(&mut self, body: Value) -> (String, Value) {
        let d = self.ask("POST", "/imports", body).await.is(201);
        let path = format!("/imports/{}", d["batch"]["id"].as_str().unwrap());
        self.ask("POST", &format!("{path}/commit"), json!({}))
            .await
            .is(200);
        (path, d)
    }
    async fn undo(&mut self, path: &str) {
        self.ask("POST", &format!("{path}/undo"), json!({}))
            .await
            .is(200);
    }
    /// The entries of one account.
    async fn on(&mut self, account: &str) -> Vec<Value> {
        let all = self
            .get(&format!("/transactions?account_id={account}"))
            .await;
        all["items"].as_array().unwrap().clone()
    }
}

#[test]
fn changing_what_an_entry_is_and_back_leaves_every_balance_as_it_was() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let card = p.account("credit_card", 0).await;
        let savings = p.account("savings", 50_000).await;
        // The same payment on both statements, not linked yet, and a payment to someone else.
        p.import(statement(
            &bank,
            "05/06/2026,Card bill,-300.00\n06/06/2026,Shop,-70.00\n",
            "",
        ))
        .await;
        p.import(statement(
            &card,
            "01/06/2026,Things,-300.00\n06/06/2026,Thank you,300.00\n",
            "",
        ))
        .await;
        let start = [
            p.balance(&bank).await,
            p.balance(&card).await,
            p.balance(&savings).await,
        ];
        assert_eq!(start, [963_000, 0, 50_000]);
        let find = |all: &[Value], amount: i64, on: &str| {
            all.iter()
                .find(|t| t["amount_minor"] == amount && t["occurred_on"] == on)
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let food = p.category("Shopping").await;
        for (amount, on, to) in [
            (30_000, "2026-06-05", &card),
            (7_000, "2026-06-06", &card),
            (7_000, "2026-06-06", &savings),
        ] {
            let id = find(&p.on(&bank).await, amount, on);
            let path = format!("/transactions/{id}");
            let as_kind = |kind: &str, to: Option<&String>, cat: Option<&String>| json!({ "kind": kind, "amount_minor": amount, "account_id": bank, "to_account_id": to, "category_id": cat, "occurred_on": on, "payee": "Card bill" });
            p.ask("PUT", &path, as_kind("expense", None, Some(&food)))
                .await
                .is(200);
            for _ in 0..2 {
                let t = p
                    .ask("PUT", &path, as_kind("transfer", Some(to), None))
                    .await
                    .is(200);
                assert_eq!(t["id"], id.as_str());
                // The form goes back to where the entry came from.
                assert_eq!(
                    (&t["own_account_id"], &t["own_category_id"]),
                    (&json!(bank), &json!(food))
                );
                p.ask("PUT", &path, as_kind("income", None, None))
                    .await
                    .is(200);
                assert_eq!(p.balance(&bank).await, start[0] + 2 * amount);
                p.ask("PUT", &path, as_kind("expense", None, Some(&food)))
                    .await
                    .is(200);
                let now = [
                    p.balance(&bank).await,
                    p.balance(&card).await,
                    p.balance(&savings).await,
                ];
                assert_eq!(now, start, "{amount} to {to}");
            }
        }
        // Money that came in: it stays on its account, whichever half is then turned back.
        let id = p.entry(json!({ "kind": "income", "amount_minor": 900, "account_id": savings, "occurred_on": "2026-06-20" })).await;
        let with = p.balance(&savings).await;
        let shown = p
            .ask("PUT", &format!("/transactions/{id}"), json!({ "kind": "transfer", "amount_minor": 900, "account_id": bank, "to_account_id": savings, "occurred_on": "2026-06-20" }))
            .await
            .is(200);
        assert_eq!(
            (p.balance(&bank).await, p.balance(&savings).await),
            (start[0] - 900, with)
        );
        assert_eq!(shown["own_account_id"], savings.as_str());
        let path = format!("/transactions/{}", shown["id"].as_str().unwrap());
        let back = p
            .ask("PUT", &path, json!({ "kind": "income", "amount_minor": 900, "account_id": savings, "occurred_on": "2026-06-20" }))
            .await
            .is(200);
        assert_eq!(back["id"], id.as_str());
        assert_eq!(
            (p.balance(&bank).await, p.balance(&savings).await),
            (start[0], with)
        );
    });
}

#[test]
fn a_transfer_never_takes_another_statements_entry_with_it() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 0).await;
        let card = p.account("credit_card", 0).await;
        p.import(statement(&bank, "05/06/2026,Card bill,-300.00\n", ""))
            .await;
        let (bill, _) = p
            .import(statement(
                &card,
                "06/06/2026,PAYMENT RECEIVED,300.00\n07/06/2026,Shop,-20.00\n",
                "",
            ))
            .await;
        let other = p.account("cash", 0).await;
        let out = p.on(&bank).await[0].clone();
        assert_eq!(
            (&out["kind"], &out["counterpart_account_id"]),
            (&json!("transfer"), &json!(card))
        );
        let path = format!("/transactions/{}", out["id"].as_str().unwrap());
        // Paid to somewhere else after all: the card's own entry stays on the card.
        let elsewhere = json!({ "kind": "transfer", "amount_minor": 30_000, "account_id": bank, "to_account_id": other, "occurred_on": "2026-06-05" });
        p.ask("PUT", &path, elsewhere).await.is(200);
        assert_eq!(
            (p.balance(&card).await, p.balance(&other).await),
            (28_000, 30_000)
        );
        let again = json!({ "kind": "transfer", "amount_minor": 30_000, "account_id": bank, "to_account_id": card, "occurred_on": "2026-06-05" });
        p.ask("PUT", &path, again).await.is(200);
        assert_eq!(
            (p.balance(&card).await, p.balance(&other).await),
            (28_000, 0)
        );
        // The two sides swapped: each entry stays on its account, the other way round.
        let swapped = json!({ "kind": "transfer", "amount_minor": 30_000, "account_id": card, "to_account_id": bank, "occurred_on": "2026-06-05" });
        p.ask("PUT", &path, swapped).await.is(200);
        assert_eq!(
            (p.balance(&bank).await, p.balance(&card).await),
            (30_000, -32_000)
        );
        let back = json!({ "kind": "transfer", "amount_minor": 30_000, "account_id": bank, "to_account_id": card, "occurred_on": "2026-06-05" });
        p.ask("PUT", &path, back).await.is(200);
        // Deleting the card's entry leaves the bank's.
        let credit = p
            .on(&card)
            .await
            .into_iter()
            .find(|t| t["kind"] == "transfer")
            .unwrap();
        let gone = p
            .ask(
                "DELETE",
                &format!("/transactions/{}", credit["id"].as_str().unwrap()),
                Value::Null,
            )
            .await
            .is(200);
        assert_eq!(gone["kept_on"], "My bank");
        assert_eq!(
            (p.balance(&bank).await, p.balance(&card).await),
            (-30_000, -2_000)
        );
        assert_eq!(p.on(&bank).await[0]["kind"], "expense");
        p.undo(&bill).await;
        assert_eq!(
            (p.balance(&bank).await, p.balance(&card).await),
            (-30_000, 0)
        );
        // A payment the bank's own statement doesn't know of isn't taken from the bank.
        p.ask(
            "PATCH",
            &format!("/accounts/{other}"),
            json!({ "archived": true }),
        )
        .await
        .is(200);
        p.import(statement(
            &bank,
            "01/07/2026,Shop,-1.00\n30/07/2026,Shop,-1.00\n",
            "",
        ))
        .await;
        let held = p.balance(&bank).await;
        p.import(statement(&card, "10/07/2026,PAYMENT RECEIVED,55.00\n", ""))
            .await;
        assert_eq!(
            (p.balance(&bank).await, p.balance(&card).await),
            (held, 5_500)
        );
    });
}

#[test]
fn a_card_owes_what_its_last_bill_says_however_it_got_there() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let card = p.account("credit_card", 0).await;
        let around = |due: &str, before: &str, on: &str| {
            format!("Total Amount Due,\"{due}\"\nPrevious dues,\"{before}\"\nStatement Date,\"{on}\"\nMinimum Amount Due,100.00\nCredit Limit,\"50,000\"\n")
        };
        // 1,000 was owed before the first bill.
        let june = statement(
            &card,
            "03/06/2026,PAYMENT RECEIVED,1000.00\n05/06/2026,Shop,-400.00\n",
            &around("400.00", "1,000.00", "13 Jun, 2026"),
        );
        let july = statement(
            &card,
            "20/06/2026,Shop,-250.50\n01/07/2026,PAYMENT RECEIVED,400.00\n",
            &around("250.50", "400.00", "13 Jul, 2026"),
        );
        let (j, d) = p.import(june.clone()).await;
        assert_eq!(
            d["bill"],
            json!({ "due_minor": 40_000, "on": "2026-06-13", "checked": true, "latest": true, "owed_otherwise_minor": -60_000 })
        );
        assert_eq!(p.balance(&card).await, -40_000);
        let (k, d) = p.import(july.clone()).await;
        assert_eq!(
            (&d["bill"]["latest"], &d["bill"]["owed_otherwise_minor"]),
            (&json!(true), &json!(25_050)),
            "already in step"
        );
        assert_eq!(p.balance(&card).await, -25_050);
        // Undone and imported again, in either order, any number of times.
        p.undo(&j).await;
        assert_eq!(p.balance(&card).await, -25_050);
        p.undo(&k).await;
        assert_eq!(p.balance(&card).await, 0, "as before the first bill");
        let (k, _) = p.import(july.clone()).await;
        assert_eq!(p.balance(&card).await, -25_050);
        let (_, d) = p.import(june.clone()).await;
        assert_eq!(
            (&d["bill"]["latest"], &d["bill"]["owed_otherwise_minor"]),
            (&json!(false), &json!(40_000))
        );
        assert_eq!(p.balance(&card).await, -25_050);
        // Entries deleted one by one, then the bill again.
        for t in p.on(&card).await {
            p.ask(
                "DELETE",
                &format!("/transactions/{}", t["id"].as_str().unwrap()),
                Value::Null,
            )
            .await
            .is(200);
        }
        p.import(july.clone()).await;
        assert_eq!(p.balance(&card).await, -25_050);
        p.undo(&k).await;
        // What was spent since comes on top.
        p.entry(json!({ "kind": "expense", "amount_minor": 1_000, "account_id": card, "occurred_on": "2026-07-20" })).await;
        assert_eq!(p.balance(&card).await, -26_050);
        // A figure typed in for a later day isn't undone by an older bill.
        let typed = json!({ "balance_minor": -99_900, "as_of": "2026-07-25" });
        p.ask("POST", &format!("/accounts/{card}/reconcile"), typed)
            .await
            .is(200);
        p.import(june).await;
        assert_eq!(p.balance(&card).await, -99_900);
        // A card bill headed for a bank account is noticed.
        let bank = p.account("bank", 0).await;
        let mut wrong = july;
        wrong["account_id"] = json!(bank);
        let seen = p.ask("POST", "/imports/preview", wrong).await.is(200);
        assert_eq!(seen["card_bill"], true);
        let plain = p
            .ask(
                "POST",
                "/imports/preview",
                statement(&bank, "01/07/2026,Shop,-1.00\n", ""),
            )
            .await
            .is(200);
        assert_eq!(plain["card_bill"], false);
    });
}

/// The day `n` months before this month's `day` (or last month's, if that hasn't come yet).
fn months_back(day: u32, n: u32) -> chrono::NaiveDate {
    let today = (Utc::now() + chrono::Duration::minutes(330)).date_naive();
    let this = today.with_day(day).unwrap();
    let last = if this > today {
        this - Months::new(1)
    } else {
        this
    };
    last - Months::new(n)
}

fn dates(list: &Value) -> Vec<String> {
    let mut d: Vec<String> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["occurred_on"].as_str().unwrap().to_string())
        .collect();
    d.sort();
    d
}

#[test]
fn a_plan_with_the_wrong_start_date_can_be_put_right() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        // The SIP really went out on the 7th, twice, and the statement says so.
        for m in [1, 0] {
            p.entry(json!({ "kind": "expense", "amount_minor": 500_000, "account_id": bank, "occurred_on": months_back(7, m), "payee": "SIP" })).await;
        }
        app.age_accounts().await;
        let honest = p.balance(&bank).await;
        // Entered as the 15th, from five months back: nothing matches, so every payment is made up.
        let plan = json!({ "kind": "sip", "name": "Fund", "from_account_id": bank, "amount_minor": 500_000, "start_on": months_back(15, 5) });
        let made = p.ask("POST", "/investments", plan).await.is(200);
        assert_eq!(made["invested_minor"], 6 * 500_000);
        assert_eq!(p.balance(&bank).await, honest - 6 * 500_000);
        let path = format!("/investments/{}", made["id"].as_str().unwrap());

        // The right date: the two real payments are the only ones.
        let fix = json!({ "name": "Fund", "scope": "all", "start_on": months_back(7, 1) });
        let fixed = p.ask("PATCH", &path, fix.clone()).await.is(200);
        assert_eq!(fixed["invested_minor"], 2 * 500_000);
        assert_eq!(p.balance(&bank).await, honest);
        assert_eq!(
            fixed["next_instalment_on"],
            json!(months_back(7, 0) + Months::new(1))
        );
        // Saying it again changes nothing.
        p.ask("PATCH", &path, fix).await.is(200);
        assert_eq!(p.balance(&bank).await, honest);

        // Earlier after all: only the months before are added.
        let earlier = json!({ "name": "Fund", "scope": "all", "start_on": months_back(7, 3) });
        let e = p.ask("PATCH", &path, earlier).await.is(200);
        assert_eq!(e["invested_minor"], 4 * 500_000);
        assert_eq!(p.balance(&bank).await, honest - 2 * 500_000);
        let later = json!({ "name": "Fund", "scope": "all", "start_on": months_back(7, 0) });
        let l = p.ask("PATCH", &path, later).await.is(200);
        assert_eq!(l["invested_minor"], 500_000);
        // The other real payment is ordinary spending again.
        assert_eq!(p.balance(&bank).await, honest);
        assert_eq!(
            dates(&p.get("/transactions?kind=expense").await),
            vec![months_back(7, 1).to_string()]
        );

        // Deleting it leaves the bank as its statement has it.
        p.ask("DELETE", &path, json!({})).await.is(200);
        assert_eq!(p.balance(&bank).await, honest);
        assert_eq!(p.get("/accounts").await.as_array().unwrap().len(), 1);
        assert_eq!(dates(&p.get("/transactions?kind=expense").await).len(), 2);
    });
}

#[test]
fn a_plan_can_change_from_now_on_stopped_and_started_again() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let (a, b) = (
            p.account("bank", 10_000_000).await,
            p.account("savings", 10_000_000).await,
        );
        app.age_accounts().await;
        let plan = json!({ "kind": "rd", "name": "RD", "from_account_id": a, "amount_minor": 100_000, "start_on": months_back(5, 2) });
        let made = p.ask("POST", "/investments", plan).await.is(200);
        let path = format!("/investments/{}", made["id"].as_str().unwrap());
        // From now on: what was put in stays.
        let next = months_back(5, 0) + Months::new(1) + chrono::Duration::days(4);
        let ch = json!({ "name": "RD", "kind": "sip", "amount_minor": 200_000, "from_account_id": b, "next_run_on": next,
            "frequency": "monthly", "interval_n": 3, "already_invested_minor": 700 });
        let c = p.ask("PATCH", &path, ch).await.is(200);
        assert_eq!(c["invested_minor"], 300_700);
        assert_eq!(
            (&c["kind"], &c["next_instalment_on"], &c["interval_n"]),
            (&json!("sip"), &json!(next), &json!(3))
        );
        assert_eq!(p.balance(&a).await, 10_000_000 - 300_000);
        assert_eq!(p.balance(&b).await, 10_000_000);

        // Correcting only the account and amount leaves the dates it was really paid on.
        let ch =
            json!({ "name": "RD", "scope": "all", "amount_minor": 150_000, "from_account_id": a });
        let c = p.ask("PATCH", &path, ch).await.is(200);
        assert_eq!(c["invested_minor"], 450_700);
        assert_eq!(c["next_instalment_on"], json!(next));
        assert_eq!(p.balance(&a).await, 10_000_000 - 450_000);

        // Stopped, corrected, and started again, with nothing made up for the time between.
        p.ask("POST", &format!("{path}/stop"), json!({}))
            .await
            .is(200);
        let ch = json!({ "name": "RD 2", "scope": "all", "frequency": "monthly", "interval_n": 1, "start_on": months_back(5, 1) });
        let c = p.ask("PATCH", &path, ch).await.is(200);
        assert_eq!(c["status"], "closed");
        assert_eq!(c["invested_minor"], 300_700);
        let r = p
            .ask("POST", &format!("{path}/resume"), json!({}))
            .await
            .is(200);
        assert_eq!(
            (&r["status"], &r["invested_minor"]),
            (&json!("active"), &json!(300_700))
        );

        // It was one deposit all along, and then not.
        let c = p
            .ask("PATCH", &path, json!({ "name": "FD", "kind": "fd" }))
            .await
            .is(200);
        assert_eq!(
            (&c["status"], &c["invested_minor"]),
            (&json!("ended"), &json!(150_700))
        );
        let c = p
            .ask("PATCH", &path, json!({ "name": "SIP", "kind": "sip" }))
            .await
            .is(200);
        assert_eq!(
            (&c["status"], &c["invested_minor"]),
            (&json!("active"), &json!(300_700))
        );
        // A last instalment in the past, then none.
        let c = p
            .ask(
                "PATCH",
                &path,
                json!({ "name": "SIP", "scope": "all", "end_on": months_back(5, 1) }),
            )
            .await
            .is(200);
        assert_eq!(
            (&c["status"], &c["invested_minor"]),
            (&json!("ended"), &json!(150_700))
        );
        let c = p
            .ask(
                "PATCH",
                &path,
                json!({ "name": "SIP", "scope": "all", "end_on": null }),
            )
            .await
            .is(200);
        assert_eq!(
            (&c["status"], &c["invested_minor"]),
            (&json!("active"), &json!(300_700))
        );
    });
}

#[test]
fn a_plan_from_past_payments_never_gets_ones_nobody_made() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        for m in [5, 4, 2, 1, 0] {
            p.entry(json!({ "kind": "expense", "amount_minor": 500_000, "account_id": bank, "occurred_on": months_back(10, m), "payee": "AXIS SIP" })).await;
        }
        let before = p.balance(&bank).await;
        let s = p.get("/recurring/suggestions").await[0].clone();
        let plan = json!({ "kind": "sip", "name": "Axis", "from_account_id": bank, "amount_minor": 500_000, "frequency": "monthly", "start_on": s["next_on"], "from_past_payments": true });
        let made = p.ask("POST", "/investments", plan).await.is(200);
        let rule = p.get("/recurring").await[0].clone();
        assert_eq!(rule["first_on"], json!(months_back(10, 5)));
        let path = format!("/investments/{}", made["id"].as_str().unwrap());
        for start in [months_back(12, 5), months_back(9, 5)] {
            let c = p
                .ask(
                    "PATCH",
                    &path,
                    json!({ "name": "Axis", "scope": "all", "start_on": start }),
                )
                .await
                .is(200);
            assert_eq!(c["invested_minor"], 5 * 500_000, "{start}");
            assert_eq!(p.balance(&bank).await, before);
        }
        // Without the first two.
        let c = p
            .ask(
                "PATCH",
                &path,
                json!({ "name": "Axis", "scope": "all", "start_on": months_back(10, 2) }),
            )
            .await
            .is(200);
        assert_eq!(c["invested_minor"], 3 * 500_000);
        assert_eq!(p.balance(&bank).await, before);
    });
}

#[test]
fn a_subscription_can_be_corrected_cancelled_and_brought_back() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let (bank, card) = (
            p.account("bank", 1_000_000).await,
            p.account("wallet", 1_000_000).await,
        );
        app.age_accounts().await;
        let sub = json!({ "kind": "expense", "amount_minor": 50_000, "account_id": bank, "frequency": "monthly", "start_on": months_back(3, 2),
            "mode": "auto_post", "subscription": { "service_name": "Films" } });
        let rule = p.ask("POST", "/subscriptions", sub).await.is(200);
        assert_eq!(p.balance(&bank).await, 1_000_000 - 150_000);
        let path = format!("/recurring/{}", rule["id"].as_str().unwrap());
        // The first date needs the whole history corrected, and a next date can't be in the past.
        p.ask("PATCH", &path, json!({ "start_on": months_back(9, 1) }))
            .await
            .is(400);
        p.ask("PATCH", &path, json!({ "next_run_on": months_back(3, 1) }))
            .await
            .is(400);
        p.ask("PATCH", &path, json!({ "kind": "income" }))
            .await
            .is(400);
        let ch = json!({ "scope": "all", "start_on": months_back(9, 1), "account_id": card, "amount_minor": 60_000, "frequency": "monthly", "interval_n": 1 });
        p.ask("PATCH", &path, ch).await.is(200);
        assert_eq!(p.balance(&bank).await, 1_000_000);
        assert_eq!(p.balance(&card).await, 1_000_000 - 120_000);
        assert_eq!(
            dates(&p.get("/transactions").await),
            vec![months_back(9, 1).to_string(), months_back(9, 0).to_string()]
        );
        p.ask("PATCH", &path, json!({ "frequency": "yearly" }))
            .await
            .is(200);
        let all = p.get("/subscriptions").await;
        assert_eq!(all["items"][0]["billing_cycle"], "yearly");
        let id = format!("/subscriptions/{}", all["items"][0]["id"].as_str().unwrap());
        p.ask("POST", &format!("{id}/cancel"), json!({}))
            .await
            .is(200);
        p.ask("PATCH", &id, json!({ "service_name": "Films 2" }))
            .await
            .is(200);
        p.ask("POST", &format!("{id}/resume"), json!({}))
            .await
            .is(200);
        let s = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (&s["service_name"], &s["cancelled_at"], &s["status"]),
            (&json!("Films 2"), &Value::Null, &json!("active"))
        );
        // Forgotten, with what it paid kept.
        p.ask("DELETE", &format!("{path}?forget=true"), json!({}))
            .await
            .is(200);
        assert_eq!(p.get("/subscriptions").await["items"], json!([]));
        assert_eq!(p.balance(&card).await, 1_000_000 - 120_000);
    });
}

#[test]
fn ignored_suggestions_can_be_found_again() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        for m in [2, 1, 0] {
            p.entry(json!({ "kind": "expense", "amount_minor": 19_900, "account_id": bank, "occurred_on": months_back(4, m), "payee": "Music" })).await;
        }
        let s = p.get("/recurring/suggestions").await[0].clone();
        p.ask(
            "POST",
            "/recurring/suggestions/dismiss",
            json!({ "key": s["key"] }),
        )
        .await
        .is(200);
        assert_eq!(p.get("/recurring/suggestions").await, json!([]));
        let again = p.get("/recurring/suggestions?all=true").await;
        assert_eq!(
            (&again[0]["key"], &again[0]["dismissed"]),
            (&s["key"], &json!(true))
        );
    });
}

#[test]
fn everything_else_made_can_be_corrected() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let id = |v: &Value| v["id"].as_str().unwrap().to_string();
        let soon = (Utc::now().date_naive() + Months::new(6)).to_string();

        let g = p
            .ask(
                "POST",
                "/goals",
                json!({ "name": "Trip", "target_minor": 1000, "target_date": soon }),
            )
            .await
            .is(201);
        let goal = format!("/goals/{}", id(&g));
        p.ask(
            "POST",
            &format!("{goal}/contributions"),
            json!({ "amount_minor": 300 }),
        )
        .await
        .is(200);
        let c = p.get(&format!("{goal}/contributions")).await[0].clone();
        let left = p
            .ask(
                "DELETE",
                &format!("{goal}/contributions/{}", id(&c)),
                json!({}),
            )
            .await
            .is(200);
        assert_eq!(left["saved_minor"], 0);
        let g = p.ask("PATCH", &goal, json!({ "name": "Trip 2", "target_minor": 2000, "target_date": null, "account_id": bank })).await.is(200);
        assert_eq!(
            (&g["name"], &g["target_date"], &g["saved_minor"]),
            (&json!("Trip 2"), &Value::Null, &json!(100_000))
        );
        p.ask("PATCH", &goal, json!({ "kind": "sinking" }))
            .await
            .is(400);
        p.ask(
            "PATCH",
            &goal,
            json!({ "kind": "sinking", "account_id": null, "target_date": soon }),
        )
        .await
        .is(200);

        let h = p.ask("POST", "/holdings", json!({ "name": "Car", "class": "loan", "value_minor": 500, "as_of": "2024-01-01" })).await.is(201);
        let holding = format!("/holdings/{}", id(&h));
        p.ask("DELETE", &format!("{holding}/values/2024-01-01"), json!({}))
            .await
            .is(400);
        p.ask(
            "POST",
            &format!("{holding}/values"),
            json!({ "value_minor": 700, "as_of": "2024-02-01" }),
        )
        .await
        .is(200);
        p.ask("DELETE", &format!("{holding}/values/2024-01-01"), json!({}))
            .await
            .is(200);
        let h = p
            .ask(
                "PATCH",
                &holding,
                json!({ "name": "My car", "class": "vehicle" }),
            )
            .await
            .is(200);
        assert_eq!(
            (&h["class"], &h["is_liability"], &h["value_minor"]),
            (&json!("vehicle"), &json!(false), &json!(700))
        );

        let top = p
            .ask(
                "POST",
                "/categories",
                json!({ "name": "Pets", "kind": "expense" }),
            )
            .await
            .is(200);
        let sub = p
            .ask(
                "POST",
                "/categories",
                json!({ "name": "Vet", "kind": "income" }),
            )
            .await
            .is(200);
        let c = p
            .ask(
                "PATCH",
                &format!("/categories/{}", id(&sub)),
                json!({ "kind": "expense", "parent_id": top["id"] }),
            )
            .await
            .is(200);
        assert_eq!(
            (&c["kind"], &c["parent_id"]),
            (&json!("expense"), &top["id"])
        );
        p.ask(
            "PATCH",
            &format!("/categories/{}", id(&top)),
            json!({ "kind": "income" }),
        )
        .await
        .is(409);
        p.entry(json!({ "kind": "expense", "amount_minor": 10, "account_id": bank, "occurred_on": "2024-03-01", "category_id": sub["id"] })).await;
        p.ask(
            "PATCH",
            &format!("/categories/{}", id(&sub)),
            json!({ "kind": "income" }),
        )
        .await
        .is(409);

        let e = p
            .ask("POST", "/envelopes", json!({ "name": "Food" }))
            .await
            .is(201);
        let e = p
            .ask(
                "PATCH",
                &format!("/envelopes/{}", id(&e)),
                json!({ "name": "Pets", "category_id": top["id"] }),
            )
            .await
            .is(200);
        assert_eq!(e["category_id"], top["id"]);

        p.ask(
            "PUT",
            "/budgets",
            json!({ "category_id": top["id"], "amount_minor": 100 }),
        )
        .await
        .is(200);
        let b = p.get("/budgets").await[0].clone();
        p.ask(
            "PUT",
            "/budgets",
            json!({ "id": b["id"], "category_id": null, "amount_minor": 200 }),
        )
        .await
        .is(200);
        let all = p.get("/budgets").await;
        assert_eq!(all.as_array().unwrap().len(), 1);
        assert_eq!(
            (&all[0]["category_id"], &all[0]["amount_minor"]),
            (&Value::Null, &json!(200))
        );

        // A card entered as a bank account, and back.
        let path = format!("/accounts/{bank}");
        p.ask("PATCH", &path, json!({ "type": "credit_card" }))
            .await
            .is(400);
        let a = p
            .ask(
                "PATCH",
                &path,
                json!({ "type": "credit_card", "credit_limit_minor": 5000 }),
            )
            .await
            .is(200);
        assert_eq!(
            (&a["type"], &a["credit_limit_minor"]),
            (&json!("credit_card"), &json!(5000))
        );
        let a = p
            .ask("PATCH", &path, json!({ "type": "savings" }))
            .await
            .is(200);
        assert_eq!(
            (&a["type"], &a["credit_limit_minor"], &a["balance_minor"]),
            (&json!("savings"), &Value::Null, &json!(99_990))
        );
    });
}

#[test]
fn a_deleted_entry_can_be_brought_back() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let cash = p.account("cash", 0).await;
        let spent = p.entry(json!({ "kind": "expense", "amount_minor": 500, "account_id": bank, "occurred_on": "2026-11-01" })).await;
        let moved = p.entry(json!({ "kind": "transfer", "amount_minor": 7_000, "account_id": bank, "to_account_id": cash, "occurred_on": "2026-11-02" })).await;
        for (id, bank_after, cash_after) in [(&spent, 93_000, 7_000), (&moved, 99_500, 0)] {
            let path = format!("/transactions/{id}");
            p.ask("DELETE", &path, Value::Null).await.is(200);
            assert_eq!(p.balance(&bank).await, bank_after);
            assert_eq!(p.balance(&cash).await, cash_after);
            let back = format!("{path}/restore");
            // Nobody else can.
            let mut other = app.person().await;
            other.ask("POST", &back, json!({})).await.is(404);
            p.ask("POST", &back, json!({})).await.is(200);
            assert_eq!(p.balance(&bank).await, 92_500);
            assert_eq!(p.balance(&cash).await, 7_000);
            p.ask("POST", &back, json!({})).await.is(404);
        }
        // A payment of a recurring item counts as made again, and isn't added twice.
        app.age_accounts().await;
        let start = Utc::now().date_naive() - Days::new(40);
        let rule = json!({ "kind": "expense", "amount_minor": 1_000, "account_id": bank, "payee": "Gym",
                           "frequency": "yearly", "start_on": start, "mode": "auto_post" });
        assert!(p.ask("POST", "/recurring", rule).await.status.is_success());
        let gym = p
            .on(&bank)
            .await
            .into_iter()
            .find(|t| t["payee"] == "Gym")
            .unwrap();
        let path = format!("/transactions/{}", gym["id"].as_str().unwrap());
        p.ask("DELETE", &path, Value::Null).await.is(200);
        p.ask("POST", &format!("{path}/restore"), json!({}))
            .await
            .is(200);
        let made = "SELECT count(*) FROM recurring_occurrences WHERE status = 'posted' AND transaction_id IS NOT NULL";
        assert_eq!(count(&app.state.db, made).await, 1);
        assert_eq!(p.balance(&bank).await, 91_500);
    });
}

#[test]
fn a_transfer_whose_other_half_stayed_is_not_half_restored() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let cash = p.account("cash", 0).await;
        // Entered as income first, so it is an entry of its own.
        let income = |n: i64| json!({ "kind": "income", "amount_minor": n, "account_id": cash, "occurred_on": "2026-11-02" });
        let own = p.entry(income(7_000)).await;
        let moved = p.entry(json!({ "kind": "expense", "amount_minor": 7_000, "account_id": bank, "occurred_on": "2026-11-02" })).await;
        let joined = json!({ "kind": "transfer", "amount_minor": 7_000, "account_id": bank, "to_account_id": cash, "occurred_on": "2026-11-02" });
        p.ask("PUT", &format!("/transactions/{moved}"), joined)
            .await
            .is(200);
        let path = format!("/transactions/{moved}");
        let gone = p.ask("DELETE", &path, Value::Null).await.is(200);
        assert!(gone["kept_on"].is_string());
        // It is a different amount now, so nothing comes back.
        let own = format!("/transactions/{own}");
        p.ask("PUT", &own, income(8_000)).await.is(200);
        p.ask("POST", &format!("{path}/restore"), json!({}))
            .await
            .is(409);
        assert_eq!(
            (p.balance(&bank).await, p.balance(&cash).await),
            (100_000, 8_000)
        );
        // The same money again: both halves are one transfer.
        p.ask("PUT", &own, income(7_000)).await.is(200);
        p.ask("POST", &format!("{path}/restore"), json!({}))
            .await
            .is(200);
        assert_eq!(
            (p.balance(&bank).await, p.balance(&cash).await),
            (93_000, 7_000)
        );
    });
}

#[test]
fn a_skipped_date_shows_and_can_be_put_back() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let start = Utc::now().date_naive() + Days::new(5);
        let rule = json!({ "kind": "expense", "amount_minor": 1_000, "account_id": bank, "payee": "Music", "frequency": "monthly",
                           "start_on": start, "mode": "auto_post", "max_occurrences": 3, "subscription": { "service_name": "Music" } });
        let made = p.ask("POST", "/recurring", rule).await;
        assert!(made.status.is_success(), "{}", made.body);
        let path = format!(
            "/recurring/{}/occurrences",
            made.body["id"].as_str().unwrap()
        );
        let coming = |v: Value| v[0]["coming"].as_array().unwrap().clone();
        let dates = coming(p.get("/recurring").await);
        assert_eq!(dates.len(), 3);
        let first = dates[0]["date"].clone();
        p.ask("POST", &path, json!({ "due_on": first, "skip": true }))
            .await
            .is(204);
        assert_eq!(coming(p.get("/recurring").await)[0]["skipped"], true);
        let subs = p.get("/subscriptions").await;
        assert_eq!(subs["items"][0]["next_renewal_on"], dates[1]["date"]);
        p.ask("POST", &path, json!({ "due_on": first, "skip": false }))
            .await
            .is(204);
        assert_eq!(coming(p.get("/recurring").await), dates);
        p.ask(
            "POST",
            &path,
            json!({ "due_on": first, "amount_minor": 1_500 }),
        )
        .await
        .is(204);
        assert_eq!(coming(p.get("/recurring").await)[0]["amount_minor"], 1_500);
    });
}

#[test]
fn a_card_turned_into_a_bank_account_and_back_keeps_its_refund_categories() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let card = p.account("credit_card", 0).await;
        let shopping = p.category("Shopping").await;
        let refund = |on: &str| json!({ "kind": "income", "amount_minor": 999, "account_id": card, "category_id": shopping, "occurred_on": on });
        let (kept, cleared) = (
            p.entry(refund("2026-11-01")).await,
            p.entry(refund("2026-11-02")).await,
        );
        let path = format!("/accounts/{card}");
        p.ask("PATCH", &path, json!({ "type": "bank" }))
            .await
            .is(200);
        assert!(p.on(&card).await.iter().all(|t| t["category_id"].is_null()));
        // Saved without a category since, so that is what stays.
        let edit = json!({ "kind": "income", "amount_minor": 999, "account_id": card, "occurred_on": "2026-11-02" });
        p.ask("PUT", &format!("/transactions/{cleared}"), edit)
            .await
            .is(200);
        let back = json!({ "type": "credit_card", "credit_limit_minor": 100_000 });
        p.ask("PATCH", &path, back).await.is(200);
        for t in p.on(&card).await {
            let want = if t["id"] == json!(kept) {
                json!(shopping)
            } else {
                Value::Null
            };
            assert_eq!(t["category_id"], want);
        }
    });
}

#[test]
fn a_plain_card_file_is_previewed_as_spending() {
    with_app(|app| async move {
        use base64::Engine;
        let mut p = app.person().await;
        let card = p.account("credit_card", 0).await;
        let bank = p.account("bank", 0).await;
        let file = |account: &str, text: &str| {
            json!({ "filename": "c.csv", "account_id": account,
            "content_b64": base64::engine::general_purpose::STANDARD.encode(text) })
        };
        let plain = "Date,Description,Amount\n02/12/2026,Books,100.00\n03/12/2026,Tea,20.00\n";
        let seen = p
            .ask("POST", "/imports/preview", file(&card, plain))
            .await
            .is(200);
        assert_eq!(seen["mapping"]["invert"], true);
        let seen = p
            .ask("POST", "/imports/preview", file(&bank, plain))
            .await
            .is(200);
        assert_eq!(seen["mapping"]["invert"], false);
        let marked = "Date,Description,Amount,Type\n02/12/2026,Books,100.00,Dr\n03/12/2026,Payment,20.00,Cr\n";
        let mut body = file(&card, marked);
        let seen = p
            .ask("POST", "/imports/preview", body.clone())
            .await
            .is(200);
        assert_eq!(seen["mapping"]["indicator_col"], 3);
        body["mapping"] = seen["mapping"].clone();
        p.import(body.clone()).await;
        assert_eq!(p.balance(&card).await, -8_000);
        let again = p.ask("POST", "/imports/preview", body).await.is(200);
        assert_eq!(again["already_imported"]["account_id"], json!(card));
    });
}

/// Payments to a service on past months, oldest first.
async fn paid(
    p: &mut Person,
    account: &str,
    amount: i64,
    payee: &str,
    day: u32,
    months: &[u32],
) -> Vec<String> {
    let mut ids = vec![];
    for m in months {
        ids.push(p.entry(json!({ "kind": "expense", "amount_minor": amount, "account_id": account, "occurred_on": months_back(day, *m), "payee": payee })).await);
    }
    ids
}

fn sub_from(s: &Value, name: &str, ended_on: Value) -> Value {
    json!({ "kind": "expense", "amount_minor": s["amount_minor"], "account_id": s["account_id"], "category_id": s["category_id"],
        "frequency": s["frequency"], "interval_n": s["interval_n"], "start_on": s["next_on"], "from_transaction": s["transaction_id"],
        "ended_on": ended_on, "mode": "auto_post", "subscription": { "service_name": name } })
}

#[test]
fn one_that_stopped_is_saved_as_ended_and_can_be_started_again() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        paid(&mut p, &bank, 19_900, "Gym club", 4, &[6, 5, 4, 3]).await;
        let before = p.balance(&bank).await;
        let s = p.get("/recurring/suggestions").await[0].clone();
        assert_eq!(
            (&s["lapsed"], s["dates"].as_array().unwrap().len()),
            (&json!(true), 4)
        );
        p.ask(
            "POST",
            "/subscriptions",
            sub_from(&s, "Gym", s["last_on"].clone()),
        )
        .await
        .is(200);
        let all = p.get("/subscriptions").await;
        let sub = &all["items"][0];
        assert_eq!(
            (
                &sub["status"],
                &sub["ended_on"],
                &sub["payments"],
                &sub["first_paid_on"],
                &all["monthly_total_minor"]
            ),
            (
                &json!("ended"),
                &json!(months_back(4, 3)),
                &json!(4),
                &json!(months_back(4, 6)),
                &json!(0)
            )
        );
        assert_eq!(all["saved_yearly_total_minor"], 19_900 * 12);
        assert_eq!(p.balance(&bank).await, before);
        assert_eq!(p.get("/recurring/suggestions?all=true").await, json!([]));
        let t = p.get("/transactions").await["items"][0].clone();
        assert_eq!(
            (&t["recurring_type"], &t["recurring_name"]),
            (&json!("subscription"), &json!("Gym"))
        );

        // Started again: from the next 4th, with nothing made up for the months in between.
        let id = format!("/subscriptions/{}", sub["id"].as_str().unwrap());
        p.ask("POST", &format!("{id}/resume"), json!({}))
            .await
            .is(200);
        let sub = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (
                &sub["status"],
                &sub["cancelled_at"],
                &sub["ended_on"],
                &sub["payments"]
            ),
            (&json!("active"), &Value::Null, &Value::Null, &json!(4))
        );
        assert!(
            sub["next_renewal_on"].as_str().unwrap().ends_with("-04"),
            "{sub}"
        );
        assert_eq!(p.balance(&bank).await, before);
    });
}

#[test]
fn any_subscription_can_be_closed_on_the_day_of_its_last_payment() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let next = (months_back(4, 0) + Months::new(1)).to_string();
        // Made the old way: from the next payment on, with no link to the four on record.
        paid(&mut p, &bank, 19_900, "Gym club", 4, &[5, 4, 3, 2]).await;
        let rule = |start: &str| {
            json!({ "kind": "expense", "amount_minor": 19_900, "account_id": bank, "frequency": "monthly",
            "start_on": start, "mode": "auto_post", "subscription": { "service_name": "Gym" } })
        };
        p.ask("POST", "/subscriptions", rule(&next)).await.is(200);
        let before = p.balance(&bank).await;
        let sub = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(sub["payments"], 0);
        let path = format!("/recurring/{}", sub["rule_id"].as_str().unwrap());
        let ahead = p
            .ask(
                "PATCH",
                &path,
                json!({ "closed_on": months_back(4, 0) + Months::new(2) }),
            )
            .await;
        assert_eq!(ahead.status, StatusCode::BAD_REQUEST);
        // The third payment was the last; the fourth is an ordinary entry.
        p.ask("PATCH", &path, json!({ "closed_on": months_back(4, 3) }))
            .await
            .is(200);
        let sub = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (&sub["status"], &sub["ended_on"], &sub["payments"]),
            (&json!("ended"), &json!(months_back(4, 3)), &json!(3))
        );
        // One more, after all.
        p.ask("PATCH", &path, json!({ "closed_on": months_back(4, 2) }))
            .await
            .is(200);
        let sub = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (&sub["ended_on"], &sub["payments"]),
            (&json!(months_back(4, 2)), &json!(4))
        );
        assert_eq!(p.balance(&bank).await, before);
        // It was a mistake: running, with a next payment.
        p.ask(
            "PATCH",
            &path,
            json!({ "status": "active", "end_on": null, "next_run_on": next }),
        )
        .await
        .is(200);
        let sub = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (
                &sub["status"],
                &sub["next_renewal_on"],
                &sub["cancelled_at"]
            ),
            (&json!("active"), &json!(next), &Value::Null)
        );
        p.ask("DELETE", &format!("{path}?forget=true"), json!({}))
            .await
            .is(200);

        // No payments at all: it ended when the user says.
        let mut other = rule(&next);
        other["amount_minor"] = json!(5_000);
        p.ask("POST", "/subscriptions", other).await.is(200);
        let path = format!(
            "/recurring/{}",
            p.get("/subscriptions").await["items"][0]["rule_id"]
                .as_str()
                .unwrap()
        );
        p.ask("PATCH", &path, json!({ "closed_on": months_back(9, 7) }))
            .await
            .is(200);
        let sub = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (&sub["status"], &sub["ended_on"], &sub["payments"]),
            (&json!("ended"), &json!(months_back(9, 7)), &json!(0))
        );
        assert_eq!(p.balance(&bank).await, before);

        // One the app has been paying: what it added after the last payment is taken back.
        let mut third = rule(&months_back(4, 5).to_string());
        third["amount_minor"] = json!(1_000);
        p.ask("POST", "/subscriptions", third).await.is(200);
        assert_eq!(p.balance(&bank).await, before - 6_000);
        let all = p.get("/subscriptions").await;
        let path = format!(
            "/recurring/{}",
            all["items"][0]["rule_id"].as_str().unwrap()
        );
        p.ask("PATCH", &path, json!({ "closed_on": months_back(4, 2) }))
            .await
            .is(200);
        assert_eq!(p.balance(&bank).await, before - 4_000);
    });
}

#[test]
fn a_new_plan_ends_the_old_subscription_and_starts_the_new_one() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let card = p.account("credit_card", 0).await;
        let old = paid(&mut p, &card, 49_900, "NETFLIX.COM MUMBAI", 2, &[6, 5, 4]).await;
        let new = p.entry(json!({ "kind": "expense", "amount_minor": 64_900, "account_id": card, "occurred_on": months_back(17, 3), "payee": "NETFLIX.COM MUMBAI" })).await;
        let stray = p.entry(json!({ "kind": "expense", "amount_minor": 49_900, "account_id": card, "occurred_on": months_back(20, 5), "payee": "Shoes" })).await;
        for m in [2, 1, 0] {
            p.entry(json!({ "kind": "expense", "amount_minor": 64_900, "account_id": card, "occurred_on": months_back(17, m), "payee": "NETFLIX.COM MUMBAI" })).await;
        }
        // From any of its payments, the whole run is found, and so is the price before it.
        let r = p.get(&format!("/transactions/{new}/repeats")).await;
        assert_eq!(
            (
                &r["found"]["payee"],
                r["found"]["dates"].as_array().unwrap().len(),
                &r["found"]["lapsed"]
            ),
            (&json!("Netflix"), 4, &json!(false))
        );
        assert_eq!(r["related"].as_array().unwrap().len(), 1, "{r}");
        let before = r["related"][0].clone();
        assert_eq!(
            (
                &before["amount_minor"],
                &before["last_on"],
                &before["lapsed"]
            ),
            (&json!(49_900), &json!(months_back(2, 4)), &json!(true))
        );
        let r2 = p.get(&format!("/transactions/{}/repeats", old[0])).await;
        assert_eq!(r2["related"][0]["amount_minor"], 64_900);

        p.ask(
            "POST",
            "/subscriptions",
            sub_from(&r["found"], "Netflix", Value::Null),
        )
        .await
        .is(200);
        p.ask(
            "POST",
            "/subscriptions",
            sub_from(&before, "netflix", before["last_on"].clone()),
        )
        .await
        .is(200);
        let all = p.get("/subscriptions").await;
        let (a, b) = (&all["items"][0], &all["items"][1]);
        assert_eq!(
            (
                &a["status"],
                &a["amount_minor"],
                &a["payments"],
                &a["next_renewal_on"]
            ),
            (
                &json!("active"),
                &json!(64_900),
                &json!(4),
                &r["found"]["next_on"]
            )
        );
        assert_eq!(
            (
                &b["status"],
                &b["amount_minor"],
                &b["payments"],
                &b["replaced"]
            ),
            (&json!("ended"), &json!(49_900), &json!(3), &json!(true))
        );
        // Changing plan is not a saving.
        assert_eq!(all["saved_yearly_total_minor"], 0);
        assert_eq!(p.balance(&card).await, -(3 * 49_900 + 4 * 64_900 + 49_900));
        // The other purchase of the same amount stays what it was, and used ones can't be used twice.
        let t = p.get("/transactions?limit=100").await;
        let t = t["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == json!(stray))
            .unwrap()
            .clone();
        assert_eq!(
            (&t["recurring_name"], &t["recurring_type"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!(
            p.ask("GET", &format!("/transactions/{new}/repeats"), Value::Null)
                .await
                .status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            p.ask(
                "POST",
                "/subscriptions",
                sub_from(&r["found"], "Netflix", Value::Null)
            )
            .await
            .status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            p.get("/subscriptions").await["items"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    });
}

#[test]
fn one_payment_or_an_income_can_start_a_repeating_item() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let one = p.entry(json!({ "kind": "expense", "amount_minor": 9_900, "account_id": bank, "occurred_on": months_back(3, 0), "payee": "New app" })).await;
        let r = p.get(&format!("/transactions/{one}/repeats")).await["found"].clone();
        assert_eq!(
            (&r["frequency"], &r["next_on"]),
            (
                &json!("monthly"),
                &json!(months_back(3, 0) + Months::new(1))
            )
        );
        let yearly = p
            .get(&format!("/transactions/{one}/repeats?frequency=yearly"))
            .await["found"]
            .clone();
        assert_eq!(
            yearly["next_on"],
            json!(months_back(3, 0) + Months::new(12))
        );
        p.ask(
            "POST",
            "/subscriptions",
            sub_from(&yearly, "New app", Value::Null),
        )
        .await
        .is(200);
        let s = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (&s["billing_cycle"], &s["payments"]),
            (&json!("yearly"), &json!(1))
        );

        for m in [1, 0] {
            p.entry(json!({ "kind": "income", "amount_minor": 500_000, "account_id": bank, "occurred_on": months_back(1, m), "payee": "Salary" })).await;
        }
        let before = p.balance(&bank).await;
        let pay = p.get("/transactions?kind=income").await["items"][0].clone();
        let r = p
            .get(&format!(
                "/transactions/{}/repeats",
                pay["id"].as_str().unwrap()
            ))
            .await["found"]
            .clone();
        assert_eq!(
            (&r["kind"], r["dates"].as_array().unwrap().len()),
            (&json!("income"), 2)
        );
        p.ask("POST", "/recurring", json!({ "kind": "income", "amount_minor": 500_000, "account_id": bank, "frequency": "monthly",
            "start_on": r["next_on"], "from_transaction": r["transaction_id"], "payee": "Salary", "mode": "confirm" })).await.is(200);
        let t = p.get("/transactions?kind=income").await["items"][0].clone();
        assert_eq!(t["recurring_type"], "regular");
        assert_eq!(p.balance(&bank).await, before);

        // It ended before the latest payment on record, which stays an ordinary one.
        let gym = paid(&mut p, &bank, 4_400, "Gym", 8, &[4, 3, 2]).await;
        let r = p.get(&format!("/transactions/{}/repeats", gym[0])).await["found"].clone();
        let early = p
            .ask(
                "POST",
                "/subscriptions",
                sub_from(&r, "Gym", json!(months_back(8, 6))),
            )
            .await;
        assert_eq!(early.status, StatusCode::BAD_REQUEST);
        p.ask(
            "POST",
            "/subscriptions",
            sub_from(&r, "Gym", json!(months_back(8, 3))),
        )
        .await
        .is(200);
        let all = p.get("/subscriptions").await;
        let s = all["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["service_name"] == "Gym")
            .unwrap();
        assert_eq!(
            (&s["status"], &s["payments"], &s["ended_on"]),
            (&json!("ended"), &json!(2), &json!(months_back(8, 3)))
        );

        // Someone else's payment, or a transfer, can't be used.
        let mut q = app.person().await;
        assert_eq!(
            q.ask("GET", &format!("/transactions/{one}/repeats"), Value::Null)
                .await
                .status,
            StatusCode::BAD_REQUEST
        );
        // An investment takes only the payments on its rhythm, up to its last one.
        let sip = paid(&mut p, &bank, 70_000, "FUND SIP", 6, &[5, 4, 3, 2]).await;
        p.entry(json!({ "kind": "expense", "amount_minor": 70_000, "account_id": bank, "occurred_on": months_back(21, 4), "payee": "Shoes" })).await;
        let plan = p.ask("POST", "/investments", json!({ "kind": "sip", "name": "Fund", "from_account_id": bank, "amount_minor": 70_000, "frequency": "monthly",
            "start_on": months_back(6, 0) + Months::new(1), "from_past_payments": true, "from_transaction": sip[0], "ended": true, "ended_on": months_back(6, 3) })).await.is(200);
        assert_eq!(
            (&plan["status"], &plan["invested_minor"]),
            (&json!("ended"), &json!(3 * 70_000))
        );
    });
}

#[test]
fn the_home_total_is_money_that_can_be_used() {
    with_app(|app| async move {
        let mut p = app.person().await;
        for (kind, opening) in [
            ("bank", 100_000),
            ("cash", 5_000),
            ("investment", 900_000),
            ("credit_card", -30_000),
        ] {
            p.account(kind, opening).await;
        }
        let today = Utc::now().date_naive();
        let d = p
            .get(&format!("/reports/dashboard?from={today}&to={today}"))
            .await;
        assert_eq!(
            (
                &d["available_minor"],
                &d["card_debt_minor"],
                &d["net_balance_minor"]
            ),
            (&json!(105_000), &json!(30_000), &json!(975_000))
        );
    });
}

#[test]
fn people_already_here_get_the_new_categories_once() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let names = |all: &Value| {
            let all = all.as_array().unwrap().clone();
            let mut n: Vec<String> = all
                .iter()
                .map(|c| {
                    let top = all.iter().find(|t| t["id"] == c["parent_id"]);
                    format!(
                        "{}/{}/{}",
                        c["kind"].as_str().unwrap(),
                        top.map_or("", |t| t["name"].as_str().unwrap()),
                        c["name"].as_str().unwrap()
                    )
                })
                .collect();
            n.sort();
            n
        };
        let new = names(&p.get("/categories").await);
        let update = include_str!("../migrations/0016_more_categories.sql");
        let mut db = app.state.db.acquire().await.unwrap();
        db.execute(update).await.unwrap();
        assert_eq!(
            names(&p.get("/categories").await),
            new,
            "a new account has them all"
        );

        // Someone from before: some names are missing, one is their own under another parent, and Travel was deleted.
        for q in [
            "DELETE FROM categories WHERE name IN ('Bills', 'Pets', 'Movies', 'Clothing', 'Bonus', 'Travel')",
            "UPDATE categories SET name = 'vet', parent_id = NULL WHERE name = 'Toll' OR name = 'Tolls'",
        ] {
            db.execute(q).await.unwrap();
        }
        for _ in 0..2 {
            db.execute(update).await.unwrap();
        }
        let now = names(&p.get("/categories").await);
        let want: Vec<String> = {
            let mut w: Vec<String> = new
                .iter()
                .filter(|n| !n.contains("Travel") && *n != "expense/Pets/Vet")
                .cloned()
                .collect();
            w.push("expense//vet".into());
            w.sort();
            w
        };
        assert_eq!(now, want);
    });
}

#[test]
fn an_item_that_is_already_there_is_ended_or_added_to_not_doubled() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let card = p.account("credit_card", 0).await;
        paid(&mut p, &card, 49_900, "NETFLIX.COM MUMBAI", 2, &[5, 4, 3]).await;
        let new = paid(&mut p, &card, 64_900, "NETFLIX.COM MUMBAI", 17, &[2, 1, 0]).await;
        // The old price was added the old way and is still running.
        let next = (months_back(2, 0) + Months::new(1)).to_string();
        let sub = |amount: i64, next: &str| {
            json!({ "kind": "expense", "amount_minor": amount, "account_id": card, "frequency": "monthly",
            "start_on": next, "mode": "auto_post", "subscription": { "service_name": "Netflix" } })
        };
        p.ask("POST", "/subscriptions", sub(49_900, &next))
            .await
            .is(200);
        let path = format!("/transactions/{}/repeats", new[0]);
        let r = p.get(&path).await;
        let e = r["existing"][0].clone();
        assert_eq!(
            (
                &r["related"],
                &e["same"],
                &e["amount_minor"],
                &e["close_on"]
            ),
            (
                &json!([]),
                &json!(false),
                &json!(49_900),
                &json!(months_back(2, 3))
            )
        );
        p.ask(
            "PATCH",
            &format!("/recurring/{}", e["rule_id"].as_str().unwrap()),
            json!({ "closed_on": e["close_on"] }),
        )
        .await
        .is(200);
        let s = p.get("/subscriptions").await["items"][0].clone();
        assert_eq!(
            (&s["status"], &s["payments"], &s["ended_on"]),
            (&json!("ended"), &json!(3), &json!(months_back(2, 3)))
        );

        // The new price is there too, with no history: its payments go to it.
        let next = (months_back(17, 0) + Months::new(1)).to_string();
        p.ask("POST", "/subscriptions", sub(64_900, &next))
            .await
            .is(200);
        let r = p.get(&path).await;
        let e = r["existing"].as_array().unwrap().clone();
        assert_eq!((e.len(), &e[0]["same"]), (1, &json!(true)));
        let mut other = app.person().await;
        assert_eq!(
            other
                .ask("POST", &path, json!({ "rule_id": e[0]["rule_id"] }))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
        p.ask("POST", &path, json!({ "rule_id": e[0]["rule_id"] }))
            .await
            .is(200);
        let all = p.get("/subscriptions").await;
        assert_eq!(all["items"].as_array().unwrap().len(), 2);
        let s = &all["items"][0];
        assert_eq!(
            (&s["status"], &s["payments"], &s["next_renewal_on"]),
            (&json!("active"), &json!(3), &json!(next))
        );
        assert_eq!(p.balance(&card).await, -(3 * 49_900 + 3 * 64_900));
    });
}

#[test]
fn entries_without_a_category_can_be_found_and_filed_together() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let card = p.account("credit_card", 0).await;
        let shopping = p.category("Shopping").await;
        let salary = p.category("Salary").await;
        let day = months_back(5, 0);
        let entry = |kind: &str, account: &str, payee: &str| json!({ "kind": kind, "amount_minor": 1_000, "account_id": account, "occurred_on": day, "payee": payee });
        let a = p.entry(entry("expense", &bank, "Stall")).await;
        let b = p.entry(entry("expense", &card, "Shop")).await;
        let refund = p.entry(entry("income", &card, "Shop refund")).await;
        let pay = p.entry(entry("income", &bank, "Acme")).await;
        // None of these need one.
        p.entry(entry("income", &card, "PAYMENT RECEIVED THANK YOU"))
            .await;
        let mut moved = entry("transfer", &bank, "Bill");
        moved["to_account_id"] = json!(card);
        p.entry(moved).await;
        let mut filed = entry("expense", &bank, "Filed");
        filed["category_id"] = json!(shopping);
        p.entry(filed).await;
        let mut split = entry("expense", &bank, "Split");
        split["splits"] = json!([{ "category_id": shopping, "amount_minor": 400 }, { "category_id": p.category("Travel").await, "amount_minor": 600 }]);
        let split = p.entry(split).await;

        let found = |v: Value| {
            let mut ids: Vec<String> = v["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["id"].as_str().unwrap().into())
                .collect();
            ids.sort();
            ids
        };
        let mut want = vec![a.clone(), b.clone(), refund.clone(), pay.clone()];
        want.sort();
        assert_eq!(found(p.get("/transactions?category_id=none").await), want);
        assert_eq!(p.get("/transactions/uncategorized").await["count"], 4);
        assert_eq!(
            found(p.get("/transactions?category_id=none&kind=income").await),
            std::slice::from_ref(&pay)
        );
        assert_eq!(
            p.ask("GET", "/transactions?category_id=zzz", Value::Null)
                .await
                .status,
            StatusCode::BAD_REQUEST
        );

        // All or nothing: not both sides at once, not a split, and not someone else's.
        let path = "/transactions/categorize";
        for (ids, category) in [
            (vec![&a, &pay], &shopping),
            (vec![&a, &split], &shopping),
            (vec![&a], &salary),
            (vec![], &shopping),
        ] {
            let r = p
                .ask("POST", path, json!({ "ids": ids, "category_id": category }))
                .await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        }
        let mut other = app.person().await;
        let theirs = other.category("Shopping").await;
        assert_eq!(
            other
                .ask("POST", path, json!({ "ids": [a], "category_id": theirs }))
                .await
                .status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            p.ask("POST", path, json!({ "ids": [a], "category_id": theirs }))
                .await
                .status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(p.get("/transactions/uncategorized").await["count"], 4);

        let before = (p.balance(&bank).await, p.balance(&card).await);
        let r = p
            .ask(
                "POST",
                path,
                json!({ "ids": [a, b, refund], "category_id": shopping }),
            )
            .await
            .is(200);
        assert_eq!(r["updated"], 3);
        assert_eq!(
            found(p.get("/transactions?category_id=none").await),
            std::slice::from_ref(&pay)
        );
        // Undone.
        p.ask(
            "POST",
            path,
            json!({ "ids": [a, b, refund], "category_id": null }),
        )
        .await
        .is(200);
        assert_eq!(p.get("/transactions/uncategorized").await["count"], 4);
        assert_eq!((p.balance(&bank).await, p.balance(&card).await), before);
    });
}

#[test]
fn a_filtered_list_its_totals_and_its_export_agree() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let card = p.account("credit_card", 0).await;
        let food = p.category("Food").await;
        let groceries = p.category("Groceries").await;
        let travel = p.category("Travel").await;
        let day = |d: u32| months_back(d, 1).to_string();
        let entry = |kind: &str,
                     account: &str,
                     minor: i64,
                     on: String,
                     category: Option<&String>| {
            json!({ "kind": kind, "amount_minor": minor, "account_id": account, "occurred_on": on, "category_id": category, "payee": format!("P{minor}") })
        };
        p.entry(entry("expense", &bank, 5_000, day(1), Some(&food)))
            .await;
        p.entry(entry("expense", &card, 9_050, day(2), Some(&groceries)))
            .await;
        p.entry(entry("income", &card, 1_000, day(3), Some(&groceries)))
            .await;
        p.entry(entry("expense", &bank, 700, day(4), None)).await;
        p.entry(entry("income", &bank, 90_000, day(5), None)).await;
        let mut split = entry("expense", &bank, 3_000, day(6), None);
        split["splits"] = json!([{ "category_id": groceries, "amount_minor": 1_000 }, { "category_id": travel, "amount_minor": 2_000 }]);
        p.entry(split).await;
        let mut moved = entry("transfer", &bank, 4_000, day(7), None);
        moved["to_account_id"] = json!(card);
        p.entry(moved).await;

        // (filter, entries, income, spending net of refunds, moved in, moved out)
        for (q, count, income, spent, inward, outward) in [
            (String::new(), 7, 90_000, 16_750, 0, 4_000),
            (format!("account_id={card}"), 3, 0, 8_050, 4_000, 0),
            // Only the grocery part of the split.
            (format!("category_id={food}"), 4, 0, 14_050, 0, 0),
            (
                format!("category_id={travel},none&kind=expense"),
                2,
                0,
                2_700,
                0,
                0,
            ),
            (
                "amount_from=30&amount_to=50.00".into(),
                3,
                0,
                8_000,
                0,
                4_000,
            ),
            ("amount_from=90.5&amount_to=90.50".into(), 1, 0, 9_050, 0, 0),
            ("q=nothing-like-it".into(), 0, 0, 0, 0, 0),
        ] {
            let t = p.get(&format!("/transactions/totals?{q}")).await;
            assert_eq!(
                [
                    &t["count"],
                    &t["income_minor"],
                    &t["expense_minor"],
                    &t["moved_in_minor"],
                    &t["moved_out_minor"],
                    &t["unconverted"]
                ],
                [
                    &json!(count),
                    &json!(income),
                    &json!(spent),
                    &json!(inward),
                    &json!(outward),
                    &json!(0)
                ],
                "{q}: {t}"
            );
            assert_eq!(
                total(&p.get(&format!("/transactions?{q}")).await),
                count,
                "{q}"
            );
            let csv = p
                .get(&format!("/transactions/export.csv?as_listed=true&{q}"))
                .await;
            assert_eq!(csv.as_str().unwrap().lines().count(), count + 1, "{q}");
        }
        // An account in another currency: its own money when it is chosen, and otherwise what reports show.
        sqlx::query("INSERT INTO exchange_rates (quote, rate, as_of) SELECT c, r, current_date FROM (VALUES ('USD', 1.0), ('INR', 80.0)) v(c, r)
             ON CONFLICT (quote) DO UPDATE SET rate = EXCLUDED.rate")
            .execute(&app.state.db)
            .await
            .unwrap();
        let abroad = p
            .ask("POST", "/accounts", json!({ "name": "Abroad", "type": "bank", "currency": "USD", "opening_balance_minor": 0 }))
            .await;
        let abroad = abroad.body["id"].as_str().unwrap().to_string();
        let far = p
            .entry(entry("expense", &abroad, 1_000, day(8), Some(&travel)))
            .await;
        let t = p
            .get(&format!("/transactions/totals?account_id={abroad}"))
            .await;
        assert_eq!(
            (t["currency"].as_str(), t["expense_minor"].as_i64()),
            (Some("USD"), Some(1_000))
        );
        let t = p
            .get(&format!("/transactions/totals?category_id={travel}"))
            .await;
        assert_eq!(
            (t["currency"].as_str(), t["expense_minor"].as_i64()),
            (Some("INR"), Some(82_000))
        );
        assert_eq!(
            total(&p.get("/transactions?amount_from=800&amount_to=800").await),
            1
        );
        assert_eq!(
            total(
                &p.get(&format!(
                    "/transactions?amount_from=10&amount_to=10&account_id={abroad}"
                ))
                .await
            ),
            1
        );
        p.ask("DELETE", &format!("/transactions/{far}"), Value::Null)
            .await
            .is(200);

        // Everything, for a backup, has both sides of the transfer.
        let all = p.get("/transactions/export.csv").await;
        assert_eq!(all.as_str().unwrap().lines().count(), 9);

        // The comparison counts sub-categories under their parent, as the list it opens does.
        let month = &day(1)[..7];
        let c = p.get(&format!("/insights/compare?month={month}")).await;
        let row = c["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["category_id"] == json!(food))
            .unwrap()
            .clone();
        assert_eq!(row["current_minor"], 14_050);

        // Every order, one entry at a time, gives each entry once.
        for (sort, want) in [
            (
                "largest",
                vec![90_000, 9_050, 5_000, 4_000, 3_000, 1_000, 700],
            ),
            (
                "smallest",
                vec![700, 1_000, 3_000, 4_000, 5_000, 9_050, 90_000],
            ),
            (
                "oldest",
                vec![5_000, 9_050, 1_000, 700, 90_000, 3_000, 4_000],
            ),
            (
                "newest",
                vec![4_000, 3_000, 90_000, 700, 1_000, 9_050, 5_000],
            ),
        ] {
            let (mut got, mut cursor) = (vec![], String::new());
            loop {
                let page = p
                    .get(&format!("/transactions?limit=1&sort={sort}{cursor}"))
                    .await;
                got.push(page["items"][0]["amount_minor"].as_i64().unwrap());
                let Some(next) = page["next_cursor"].as_str() else {
                    break;
                };
                cursor = format!("&cursor={}", next.replace('|', "%7C"));
            }
            assert_eq!(got, want, "{sort}");
        }
        for bad in [
            "sort=best",
            "amount_from=1e5",
            "amount_to=-3",
            "sort=largest&cursor=x",
            "category_id=none,zzz",
        ] {
            let r = p
                .ask("GET", &format!("/transactions?{bad}"), Value::Null)
                .await;
            assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
        }
    });
}

#[test]
fn a_repeating_items_payments_can_be_listed() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let sub = json!({ "kind": "expense", "amount_minor": 50_000, "account_id": bank, "frequency": "monthly", "start_on": months_back(3, 2),
            "mode": "auto_post", "subscription": { "service_name": "Films" } });
        let rule = p.ask("POST", "/subscriptions", sub).await.is(200);
        p.entry(json!({ "kind": "expense", "amount_minor": 50_000, "account_id": bank, "occurred_on": months_back(4, 1) })).await;
        let q = format!("rule_id={}", rule["id"].as_str().unwrap());
        let all = p.get("/subscriptions").await;
        let paid = all["items"][0]["payments"].as_u64().unwrap() as usize;
        assert!(paid >= 2);
        assert_eq!(total(&p.get(&format!("/transactions?{q}")).await), paid);
        assert_eq!(
            p.get(&format!("/transactions/totals?{q}")).await["count"],
            paid
        );
    });
}

#[test]
fn many_entries_can_be_changed_together_and_put_back() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 100_000).await;
        let cash = p.account("cash", 50_000).await;
        let card = p.account("credit_card", 0).await;
        let day = months_back(5, 1);
        let entry = |kind: &str, minor: i64| json!({ "kind": kind, "amount_minor": minor, "account_id": bank, "occurred_on": day, "payee": "Stall" });
        let a = p.entry(entry("expense", 1_000)).await;
        let b = p.entry(entry("expense", 2_000)).await;
        let mut pay = entry("income", 500);
        pay["category_id"] = json!(p.category("Salary").await);
        let pay = p.entry(pay).await;
        let mut moved = entry("transfer", 4_000);
        moved["to_account_id"] = json!(cash);
        let moved = p.entry(moved).await;
        let start = (p.balance(&bank).await, p.balance(&cash).await);
        assert_eq!(start, (93_500, 54_000));
        assert_eq!(p.get(&format!("/transactions/{a}")).await["payee"], "Stall");

        // Tags: undoing only touches the ones that changed.
        let tag = "/transactions/tag";
        p.ask("POST", tag, json!({ "ids": [a], "tag": "Trip" }))
            .await
            .is(200);
        let r = p
            .ask("POST", tag, json!({ "ids": [a, b, moved], "tag": "#trip" }))
            .await
            .is(200);
        assert_eq!(r["tag"], "trip");
        assert_eq!(r["changed"].as_array().unwrap().len(), 2);
        assert_eq!(total(&p.get("/transactions?tag=trip").await), 3);
        p.ask(
            "POST",
            tag,
            json!({ "ids": r["changed"], "tag": "trip", "remove": true }),
        )
        .await
        .is(200);
        assert_eq!(total(&p.get("/transactions?tag=trip").await), 1);
        for n in 0..9 {
            p.ask("POST", tag, json!({ "ids": [a], "tag": format!("t{n}") }))
                .await
                .is(200);
        }
        p.ask("POST", tag, json!({ "ids": [a, b], "tag": "one more" }))
            .await
            .is(400);
        assert_eq!(total(&p.get("/transactions?tag=one%20more").await), 0);
        p.ask("POST", tag, json!({ "ids": [a], "tag": " # " }))
            .await
            .is(400);

        // Moves: not a transfer, and not filed income onto a card.
        let to = "/transactions/move";
        p.ask("POST", to, json!({ "ids": [a, moved], "account_id": cash }))
            .await
            .is(400);
        p.ask("POST", to, json!({ "ids": [a, pay], "account_id": card }))
            .await
            .is(400);
        let r = p
            .ask(
                "POST",
                to,
                json!({ "ids": [a, b, pay], "account_id": cash }),
            )
            .await
            .is(200);
        assert_eq!(r["updated"], 3);
        assert_eq!(
            (p.balance(&bank).await, p.balance(&cash).await),
            (96_000, 51_500)
        );
        for f in r["from"].as_array().unwrap() {
            p.ask("POST", to, f.clone()).await.is(200);
        }
        assert_eq!((p.balance(&bank).await, p.balance(&cash).await), start);

        // Deletes: both halves of one transfer count once, and all of it comes back.
        let half =
            p.get(&format!("/transactions?account_id={cash}")).await["items"][0]["id"].clone();
        let r = p
            .ask(
                "POST",
                "/transactions/delete",
                json!({ "ids": [a, pay, moved, half] }),
            )
            .await
            .is(200);
        assert_eq!(
            (r["kept"].as_i64(), r["undo"].as_array().unwrap().len()),
            (Some(0), 3)
        );
        assert_eq!(
            (p.balance(&bank).await, p.balance(&cash).await),
            (98_000, 50_000)
        );
        p.ask("POST", "/transactions/delete", json!({ "ids": [a, b] }))
            .await
            .is(400);
        assert_eq!(total(&p.get("/transactions").await), 1);
        p.ask("POST", "/transactions/restore", json!({ "ids": r["undo"] }))
            .await
            .is(200);
        assert_eq!((p.balance(&bank).await, p.balance(&cash).await), start);

        // Someone else can do none of this.
        let mut other = app.person().await;
        let theirs = other.account("bank", 0).await;
        for (path, body) in [
            ("delete", json!({ "ids": [a] })),
            ("tag", json!({ "ids": [a], "tag": "x" })),
            ("move", json!({ "ids": [a], "account_id": theirs })),
        ] {
            other
                .ask("POST", &format!("/transactions/{path}"), body)
                .await
                .is(400);
        }
        other
            .ask("GET", &format!("/transactions/{a}"), Value::Null)
            .await
            .is(404);
        p.ask("POST", to, json!({ "ids": [a], "account_id": theirs }))
            .await
            .is(400);
        p.ask("POST", "/transactions/delete", json!({ "ids": [a] }))
            .await
            .is(200);
        other
            .ask("POST", "/transactions/restore", json!({ "ids": [a] }))
            .await
            .is(404);
    });
}

/// Five months of statement for a bank that also pays a SIP of 5,000.00 on the 10th. The one of month 3 isn't on it.
fn five_months(account: &str) -> Value {
    let day = |d: u32, m: u32| months_back(d, m).format("%d/%m/%Y").to_string();
    let mut rows = String::new();
    for m in (1..=5).rev() {
        rows += &format!("{},Shop,-100.00\n", day(3, m));
        if m != 3 {
            rows += &format!("{},FUND HOUSE,-5000.00\n", day(10, m));
        }
        rows += &format!("{},Pay,8000.00\n", day(25, m));
    }
    statement(account, &rows, "")
}

#[test]
fn instalments_from_before_the_first_transaction_leave_the_bank_alone() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let (import, _) = p.import(five_months(&bank)).await;
        let honest = p.balance(&bank).await;
        assert_eq!(honest, 1_000_000 + 5 * 790_000 - 4 * 500_000);

        // A deposit and a SIP that began long before anything recorded here.
        let fd = json!({ "kind": "fd", "name": "FD", "from_account_id": bank, "amount_minor": 50_000_000, "start_on": months_back(20, 14) });
        let fd = p.ask("POST", "/investments", fd).await.is(200);
        assert_eq!(fd["invested_minor"], 50_000_000);
        assert_eq!(p.balance(&bank).await, honest);
        let sip = json!({ "kind": "sip", "name": "Fund", "from_account_id": bank, "amount_minor": 500_000,
            "start_on": months_back(10, 12), "end_on": months_back(10, 1) });
        let sip = p.ask("POST", "/investments", sip).await.is(200);
        // All twelve count as put in. Four are on the statement; the bank has seen nothing of the other eight.
        assert_eq!(sip["invested_minor"], 12 * 500_000);
        assert_eq!(p.balance(&bank).await, honest);
        assert_eq!(
            (&sip["not_found_count"], &sip["not_found_minor"]),
            (&json!(8), &json!(8 * 500_000))
        );
        let rule = sip["rule_id"].as_str().unwrap().to_string();
        let missing = format!("/transactions?rule_id={rule}&uncounted=true");
        let list = p.get(&missing).await;
        assert_eq!(list["items"].as_array().unwrap().len(), 8);
        assert!(list["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["uncounted"] == true));

        // Moving its start and moving it back changes nothing for the bank.
        let path = format!("/investments/{}", sip["id"].as_str().unwrap());
        for start in [months_back(10, 15), months_back(10, 12)] {
            p.ask(
                "PATCH",
                &path,
                json!({ "name": "Fund", "scope": "all", "start_on": start }),
            )
            .await
            .is(200);
            assert_eq!(p.balance(&bank).await, honest);
        }

        // One did leave this account after all, so the user says so, and takes it back.
        let one = p.get(&missing).await["items"][0]["id"].clone();
        let count = |on: bool| json!({ "ids": [one], "count": on });
        let r = p
            .ask("POST", "/transactions/count", count(true))
            .await
            .is(200);
        assert_eq!(r["changed"], json!([one]));
        assert_eq!(p.balance(&bank).await, honest - 500_000);
        p.ask("POST", "/transactions/count", count(false))
            .await
            .is(200);
        assert_eq!(p.balance(&bank).await, honest);

        // Undoing the statement and deleting the plans leave no trace either.
        p.ask("DELETE", &path, json!({})).await.is(200);
        assert_eq!(p.balance(&bank).await, honest);
        p.ask(
            "DELETE",
            &format!("/investments/{}", fd["id"].as_str().unwrap()),
            json!({}),
        )
        .await
        .is(200);
        assert_eq!(p.balance(&bank).await, honest);
        p.undo(&import).await;
        assert_eq!(p.balance(&bank).await, 1_000_000);
    });
}

#[test]
fn a_statement_that_arrives_later_confirms_the_instalments_on_it() {
    with_app(|app| async move {
        let mut p = app.person().await;
        // The plan comes first this time: the balance typed in is today's, so nothing in the past changes it.
        let bank = p.account("bank", 1_000_000).await;
        let sip = json!({ "kind": "sip", "name": "Fund", "from_account_id": bank, "amount_minor": 500_000,
            "start_on": months_back(10, 12), "end_on": months_back(10, 1) });
        let sip = p.ask("POST", "/investments", sip).await.is(200);
        assert_eq!(p.balance(&bank).await, 1_000_000);
        assert_eq!(sip["not_found_count"], 12);

        // The statement brings four of them, once each, and what the account holds now follows from it.
        let body = five_months(&bank);
        let (import, seen) = p.import(body.clone()).await;
        assert_eq!(seen["summary"]["to_import"], 10);
        assert_eq!(
            p.balance(&bank).await,
            1_000_000 + 5 * 790_000 - 4 * 500_000
        );
        let plan = |all: Value| all["items"][0].clone();
        let now = plan(p.get("/investments").await);
        assert_eq!(
            (&now["invested_minor"], &now["not_found_count"]),
            (&json!(6_000_000), &json!(8))
        );
        // Once more: nothing is new, and undoing that changes nothing.
        let (again, _) = p.import(body).await;
        p.undo(&again).await;
        assert_eq!(plan(p.get("/investments").await)["not_found_count"], 8);
        assert_eq!(
            p.balance(&bank).await,
            1_000_000 + 5 * 790_000 - 4 * 500_000
        );
        p.undo(&import).await;
        assert_eq!(plan(p.get("/investments").await)["not_found_count"], 12);
        assert_eq!(p.balance(&bank).await, 1_000_000);

        // A statement from further back, which says what the account held before it.
        let day = |m| months_back(10, m).format("%d/%m/%Y").to_string();
        let rows = format!(
            "{},FUND HOUSE,-5000.00\n{},FUND HOUSE,-5000.00\n",
            day(9),
            day(8)
        );
        let around = "STATEMENT SUMMARY :-\nOpening Balance,Dr Count,Cr Count,Debits,Credits,Closing Bal\n\"30,000.00\",2,0,10000.00,0.00,\"20,000.00\"\n";
        let d = p
            .ask("POST", "/imports", statement(&bank, &rows, around))
            .await
            .is(201);
        assert_eq!(d["balance"]["balance_with_statement_minor"], 2_000_000);
        assert_eq!(d["balance"]["balance_with_keep_minor"], 0);
        let path = format!("/imports/{}", d["batch"]["id"].as_str().unwrap());
        p.ask(
            "POST",
            &format!("{path}/commit"),
            json!({ "opening": "statement" }),
        )
        .await
        .is(200);
        assert_eq!(p.balance(&bank).await, 2_000_000);
        assert_eq!(plan(p.get("/investments").await)["not_found_count"], 10);
        p.undo(&path).await;
        assert_eq!(p.balance(&bank).await, 1_000_000);
    });
}

#[test]
fn balances_lowered_by_old_instalments_before_this_can_be_corrected() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        p.import(five_months(&bank)).await;
        let honest = p.balance(&bank).await;
        let fd = json!({ "kind": "fd", "name": "FD", "from_account_id": bank, "amount_minor": 50_000_000, "start_on": months_back(20, 14) });
        p.ask("POST", "/investments", fd).await.is(200);
        // As earlier versions left it.
        sqlx::query("UPDATE transactions SET uncounted = NULL")
            .execute(&app.state.db)
            .await
            .unwrap();
        assert_eq!(p.balance(&bank).await, honest - 50_000_000);

        let old = p.get("/accounts/unconfirmed").await;
        assert_eq!(old.as_array().unwrap().len(), 1);
        assert_eq!(
            (
                &old[0]["account_id"],
                &old[0]["count"],
                &old[0]["effect_minor"],
                &old[0]["balance_without_minor"]
            ),
            (&json!(bank), &json!(1), &json!(-50_000_000), &json!(honest))
        );
        // Someone else sees none of it and can't touch it.
        let mut other = app.person().await;
        assert_eq!(other.get("/accounts/unconfirmed").await, json!([]));
        let path = format!("/accounts/{bank}/unconfirmed");
        other
            .ask("POST", &path, json!({ "count": false }))
            .await
            .is(404);

        let r = p
            .ask("POST", &path, json!({ "count": false }))
            .await
            .is(200);
        assert_eq!(p.balance(&bank).await, honest);
        assert_eq!(p.get("/accounts/unconfirmed").await, json!([]));
        // Undo, and it isn't offered again: the user has decided.
        p.ask(
            "POST",
            "/transactions/count",
            json!({ "ids": r["changed"], "count": true }),
        )
        .await
        .is(200);
        assert_eq!(p.balance(&bank).await, honest - 50_000_000);
        assert_eq!(p.get("/accounts/unconfirmed").await, json!([]));

        // An entry on the bank's own statement always counts.
        let shop = p
            .get(&format!("/transactions?account_id={bank}&q=Shop"))
            .await["items"][0]["id"]
            .clone();
        p.ask(
            "POST",
            "/transactions/count",
            json!({ "ids": [shop], "count": false }),
        )
        .await
        .is(400);
    });
}

#[test]
fn a_repeating_item_with_a_past_start_follows_the_same_rule() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        // The account's history starts here, by hand. No statement says what else happened.
        p.entry(json!({ "kind": "expense", "amount_minor": 100, "account_id": bank, "occurred_on": months_back(5, 3) })).await;
        let sub = json!({ "kind": "expense", "amount_minor": 1_000, "account_id": bank, "frequency": "monthly", "start_on": months_back(5, 6),
            "end_on": months_back(5, 1), "mode": "auto_post", "subscription": { "service_name": "Gym" } });
        p.ask("POST", "/recurring", sub).await.is(200);
        // Three from before that are spending, but not money this account still had. Three since then are both.
        assert_eq!(p.balance(&bank).await, 1_000_000 - 100 - 3 * 1_000);
        let all = p.get("/transactions/totals?kind=expense").await;
        assert_eq!(all["expense_minor"], 100 + 6 * 1_000);
        // Between two accounts, each goes by its own history.
        let savings = p.account("savings", 5_000).await;
        let rule = json!({ "kind": "transfer", "amount_minor": 700, "account_id": bank, "to_account_id": savings, "frequency": "monthly",
            "start_on": months_back(20, 2), "end_on": months_back(20, 1), "mode": "auto_post" });
        p.ask("POST", "/recurring", rule).await.is(200);
        assert_eq!(
            p.balance(&bank).await,
            1_000_000 - 100 - 3 * 1_000 - 2 * 700
        );
        assert_eq!(p.balance(&savings).await, 5_000);
    });
}

fn today() -> chrono::NaiveDate {
    (Utc::now() + chrono::Duration::minutes(330)).date_naive()
}

impl Person {
    async fn told(&mut self) -> Vec<(String, String, String)> {
        let all = self.get("/notifications").await;
        let list = all
            .as_array()
            .or(all["items"].as_array())
            .unwrap()
            .iter()
            .map(|n| {
                let s = |k: &str| n[k].as_str().unwrap_or_default().to_string();
                (s("kind"), s("message"), s("link"))
            });
        list.collect()
    }
}

#[test]
fn people_hear_in_time_about_what_is_coming() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 50_000).await;
        let soon = today() + chrono::Duration::days(2);
        let rent = json!({ "kind": "expense", "amount_minor": 1_500_000, "account_id": bank, "payee": "Rent", "frequency": "monthly", "start_on": soon });
        let rule = p.ask("POST", "/recurring", rent).await.is(200);
        assert_eq!(rule["remind_days"], 3);
        let quiet = json!({ "kind": "expense", "amount_minor": 100, "account_id": bank, "payee": "Quiet", "frequency": "monthly", "start_on": soon, "remind_days": 0 });
        p.ask("POST", "/recurring", quiet).await.is(200);
        let ask = json!({ "kind": "expense", "amount_minor": 200, "account_id": bank, "payee": "Maid", "frequency": "monthly", "start_on": today(), "mode": "confirm" });
        p.ask("POST", "/recurring", ask).await.is(200);
        let card = p.account("credit_card", -30_000).await;
        p.ask(
            "PATCH",
            &format!("/accounts/{card}"),
            json!({ "due_day": soon.day() }),
        )
        .await
        .is(200);
        p.ask(
            "PATCH",
            &format!("/accounts/{bank}"),
            json!({ "low_balance_minor": 60_000 }),
        )
        .await
        .is(200);
        let fd = json!({ "kind": "fd", "name": "My FD", "from_account_id": bank, "amount_minor": 1_000, "start_on": months_back(5, 3), "maturity_on": soon });
        p.ask("POST", "/investments", fd).await.is(200);

        for _ in 0..2 {
            crate::reminders::run(&app.state.db).await.unwrap();
            crate::reminders::run_forecasts(&app.state).await.unwrap();
        }
        let told = p.told().await;
        for (kind, words, link) in [
            ("bill", "Rent: ₹15,000.00 is due on", "/recurring"),
            ("confirm", "Maid: ₹2.00 is due today", "/recurring"),
            ("card_due", "You owe ₹300.00", "/accounts"),
            (
                "low_balance",
                "below the ₹600.00",
                "/transactions?account_id=",
            ),
            ("maturity", "My FD matures on", "/investments"),
            ("forecast", "may go below zero on", "/forecast"),
        ] {
            let of: Vec<_> = told.iter().filter(|t| t.0 == kind).collect();
            assert_eq!(of.len(), 1, "{kind}: {told:?}");
            assert!(
                of[0].1.contains(words) && of[0].2.starts_with(link),
                "{:?}",
                of[0]
            );
        }
        assert!(!told.iter().any(|t| t.1.contains("Quiet")));

        // A limit can be taken away again, and a wrong day is refused.
        let a = p
            .ask(
                "PATCH",
                &format!("/accounts/{bank}"),
                json!({ "low_balance_minor": null }),
            )
            .await
            .is(200);
        assert_eq!(a["low_balance_minor"], Value::Null);
        p.ask(
            "PATCH",
            &format!("/accounts/{card}"),
            json!({ "due_day": 32 }),
        )
        .await
        .is(400);
    });
}

#[test]
fn a_loan_goes_down_by_its_emi_less_the_interest() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        // 1,00,000 at 12%: 1,000 of the first EMI is interest.
        let loan = json!({ "name": "Car loan", "owed_minor": 10_000_000, "annual_rate": 12.0, "emi_minor": 888_488, "next_emi_on": today(),
            "from_account_id": bank, "borrowed_minor": 15_000_000 });
        let mut low = loan.clone();
        low["emi_minor"] = json!(100_000);
        let no = p.ask("POST", "/loans", low).await;
        assert!(no.message().contains("₹1,000.00 a month"), "{}", no.body);
        no.is(400);
        assert_eq!(p.get("/accounts").await.as_array().unwrap().len(), 1);

        let l = p.ask("POST", "/loans", loan).await.is(200);
        let owed = 10_000_000 + 100_000 - 888_488;
        assert_eq!(l["owed_minor"], owed);
        assert_eq!(l["interest_paid_minor"], 100_000);
        assert_eq!(l["emis_left"], 11);
        assert_eq!(p.balance(&bank).await, 10_000_000 - 888_488);
        // Only the interest is spending.
        let all = p.get("/transactions/totals?kind=expense").await;
        assert_eq!(all["expense_minor"], 100_000);
        let id = l["id"].as_str().unwrap().to_string();
        // Nothing twice.
        crate::loans::charge_all(&app.state.db, None, None)
            .await
            .unwrap();
        assert_eq!(p.get("/loans").await[0]["owed_minor"], owed);

        let s = p
            .get(&format!("/loans/{id}/schedule?extra_minor=1000000"))
            .await;
        assert!(
            s["emis_saved"].as_i64().unwrap() > 4 && s["interest_saved_minor"].as_i64() > Some(0)
        );

        // Its parts can't be taken away from under it.
        let account = l["account_id"].as_str().unwrap().to_string();
        p.ask("DELETE", &format!("/accounts/{account}"), Value::Null)
            .await
            .is(409);
        p.ask(
            "PATCH",
            &format!("/accounts/{account}"),
            json!({ "type": "bank" }),
        )
        .await
        .is(409);
        let mut other = app.person().await;
        other
            .ask("DELETE", &format!("/loans/{id}"), Value::Null)
            .await
            .is(404);

        // What the lender says, and an extra payment that leaves less than one EMI.
        let l = p
            .ask(
                "PATCH",
                &format!("/loans/{id}"),
                json!({ "owed_minor": 600_000, "annual_rate": 10.0 }),
            )
            .await
            .is(200);
        assert_eq!(
            (&l["owed_minor"], &l["emis_left"]),
            (&json!(600_000), &json!(1))
        );
        let next = p.get("/recurring/upcoming?days=60").await.to_string();
        assert!(next.contains("605000"), "{next}");
        // Paid off early: it closes and no EMI follows.
        let pay = format!("/loans/{id}/pay");
        let more = json!({ "amount_minor": 610_000, "from_account_id": bank });
        p.ask("POST", &pay, more.clone()).await.is(400);
        let mut all = more;
        all["close"] = json!(true);
        p.ask("POST", &pay, all.clone()).await.is(200);
        p.ask("POST", &pay, all).await.is(409);
        assert_eq!(p.balance(&bank).await, 10_000_000 - 888_488 - 610_000);
        let l = p.get("/loans").await[0].clone();
        assert_eq!(
            (&l["status"], &l["next_emi_on"]),
            (&json!("closed"), &Value::Null)
        );
        assert_eq!(l["interest_paid_minor"], 110_000);
        assert_eq!(p.balance(&account).await, 0);
        assert!(p.told().await.iter().any(|t| t.1.contains("is paid off")));
    });
}

#[test]
fn a_loan_can_start_from_the_emis_left() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        let mut loan = json!({ "name": "Loan", "owed_minor": 10_000_000, "emi_minor": 888_488, "next_emi_on": today() + chrono::Duration::days(3), "from_account_id": bank });
        p.ask("POST", "/loans", loan.clone()).await.is(400);
        loan["emis_left"] = json!(11);
        p.ask("POST", "/loans", loan.clone()).await.is(400);
        loan["emis_left"] = json!(12);
        let l = p.ask("POST", "/loans", loan).await.is(200);
        assert_eq!(l["emis_left"], 12);
        let r = l["annual_rate"].as_f64().unwrap();
        assert!((11.9..12.1).contains(&r), "{r}");
    });
}

#[test]
fn emis_from_before_a_loan_was_added_can_belong_to_it() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        app.age_accounts().await;
        for m in 0..6 {
            p.entry(json!({ "kind": "expense", "amount_minor": 888_488, "account_id": bank, "occurred_on": months_back(5, m), "payee": format!("ACH BAJAJ {m}") })).await;
        }
        // This one is not part of the row without a gap.
        p.entry(json!({ "kind": "expense", "amount_minor": 888_488, "account_id": bank, "occurred_on": months_back(5, 7), "payee": "ACH BAJAJ" })).await;
        let next = months_back(5, 0) + Months::new(1);
        let q = format!("/loans/past-emis?account_id={bank}&amount_minor=888488&next_on=");
        assert_eq!(p.get(&format!("{q}{next}")).await["count"], 6);
        let held = p.balance(&bank).await;
        let before = rows(&app.state.db).await;
        let loan = json!({ "name": "Car", "owed_minor": 5_149_209, "annual_rate": 12, "emi_minor": 888_488, "next_emi_on": next, "from_account_id": bank, "past_emis": true });
        let l = p.ask("POST", "/loans", loan).await.is(200);
        let interest = l["interest_paid_minor"].as_i64().unwrap();
        assert_eq!(l["owed_minor"], 5_149_209);
        // 1,00,000 at 12% a year: the first six months cost 4,801.37.
        assert!((480_135..=480_139).contains(&interest), "{interest}");
        // The bank paid the same. Only the interest, and the EMI from before the gap, is spending.
        assert_eq!(p.balance(&bank).await, held);
        let t = p.get("/transactions/totals?kind=expense").await;
        assert_eq!(t["expense_minor"], 888_488 + interest);
        let id = l["id"].as_str().unwrap();
        p.ask("DELETE", &format!("/loans/{id}"), Value::Null)
            .await
            .is(200);
        let t = p.get("/transactions/totals?kind=expense").await;
        assert_eq!(t["expense_minor"], 7 * 888_488);
        let after = rows(&app.state.db).await;
        for t in ["accounts", "loans", "recurring_rules"] {
            assert_eq!(after[t], before[t], "{t}");
        }
    });
}

#[test]
fn a_plan_can_use_the_account_its_transfers_went_to() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        let fund = p.account("investment", 0).await;
        app.age_accounts().await;
        for m in 1..=4 {
            p.entry(json!({ "kind": "transfer", "amount_minor": 500_000, "account_id": bank, "to_account_id": fund, "occurred_on": months_back(5, m) })).await;
        }
        let held = p.balance(&bank).await;
        let plan = json!({ "kind": "sip", "name": "SIP", "from_account_id": bank, "account_id": fund, "amount_minor": 500_000, "start_on": months_back(5, 4), "end_on": months_back(5, 1) });
        let made = p.ask("POST", "/investments", plan.clone()).await.is(200);
        assert_eq!(
            (&made["invested_minor"], &made["not_found_count"]),
            (&json!(2_000_000), &json!(0))
        );
        assert_eq!(p.balance(&bank).await, held);
        p.ask("POST", "/investments", plan).await.is(400);
        let gone = p
            .ask(
                "DELETE",
                &format!("/investments/{}", made["id"].as_str().unwrap()),
                Value::Null,
            )
            .await
            .is(200);
        assert_eq!(gone["account_kept"], true);
        // The transfers are what they were.
        assert_eq!(p.balance(&fund).await, 2_000_000);
        assert_eq!(p.balance(&bank).await, held);
        let t = p.get("/transactions/totals?kind=expense").await;
        assert_eq!(t["expense_minor"], 0);
    });
}

#[test]
fn card_bills_and_deposits_that_mature_are_foreseen() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        let card = p.account("credit_card", 0).await;
        let due = today() + chrono::Duration::days(5);
        let day = chrono::Datelike::day(&due);
        p.ask(
            "PATCH",
            &format!("/accounts/{card}"),
            json!({ "due_day": day }),
        )
        .await
        .is(200);
        p.entry(json!({ "kind": "expense", "amount_minor": 700_000, "account_id": card, "occurred_on": today() - chrono::Duration::days(10) })).await;
        let f = p.get("/forecast?days=7").await;
        assert_eq!(f["items"][0]["delta_minor"], -700_000);
        assert_eq!(f["safe_to_spend"]["committed_minor"], 700_000);
        let f = p.get("/forecast?days=60").await;
        assert!(f["items"].to_string().contains("(estimate)"));
        let fd = json!({ "kind": "fd", "name": "FD", "from_account_id": bank, "amount_minor": 1_000_000, "start_on": months_back(5, 3), "maturity_on": due });
        p.ask("POST", "/investments", fd).await.is(200);
        let up = p.get("/recurring/upcoming?days=30").await;
        let kinds: Vec<&str> = up
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["card_bill", "maturity"]);
        // The later bills are the same ones that the forecast has.
        let up = p.get("/recurring/upcoming?days=60").await;
        let later = |u: &&Value| u["kind"] == "card_bill" && u["estimate"] == true;
        assert_eq!(up.as_array().unwrap().iter().filter(later).count(), 1);
        // What follows a bill in the bank has the bill taken off.
        let held = p.balance(&bank).await;
        let rent = json!({ "kind": "expense", "amount_minor": 100_000, "account_id": bank, "frequency": "monthly", "start_on": due + chrono::Duration::days(2), "payee": "Rent" });
        let rent = p.ask("POST", "/recurring", rent).await.is(200);
        let up = p.get("/recurring/upcoming?days=20").await;
        let row = up
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["label"] == "Rent")
            .unwrap()
            .clone();
        assert_eq!(row["projected_balance_minor"], held - 700_000 - 100_000);
        p.ask(
            "DELETE",
            &format!("/recurring/{}", rent["id"].as_str().unwrap()),
            Value::Null,
        )
        .await
        .is(200);
        // A repeating transfer that pays the card is the plan.
        let rule = json!({ "kind": "transfer", "amount_minor": 700_000, "account_id": bank, "to_account_id": card, "frequency": "monthly", "start_on": due });
        p.ask("POST", "/recurring", rule).await.is(200);
        let up = p.get("/recurring/upcoming?days=30").await.to_string();
        assert!(!up.contains("card_bill"), "{up}");
    });
}

#[test]
fn money_back_in_the_bank_can_lower_the_spending_it_undoes() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let food = p.category("Groceries").await;
        p.entry(json!({ "kind": "expense", "amount_minor": 240_000, "account_id": bank, "occurred_on": today(), "category_id": food })).await;
        let back = p.entry(json!({ "kind": "income", "amount_minor": 120_000, "account_id": bank, "occurred_on": today(), "category_id": food, "payee": "Friend" })).await;
        assert_eq!(p.balance(&bank).await, 1_000_000 - 120_000);
        let d = p
            .get(&format!("/reports/dashboard?from={0}&to={0}", today()))
            .await;
        assert_eq!(
            (&d["income_minor"], &d["expense_minor"], &d["refunds_minor"]),
            (&json!(0), &json!(120_000), &json!(120_000))
        );
        // It can move to another spending category with others, and be income after all.
        let fun = p.category("Dining out").await;
        let set = |c: Value| json!({ "ids": [back], "category_id": c });
        p.ask("POST", "/transactions/categorize", set(json!(fun)))
            .await
            .is(200);
        p.ask("POST", "/transactions/categorize", set(Value::Null))
            .await
            .is(200);
        let t = p.get("/transactions/totals").await;
        assert_eq!(t["income_minor"], 120_000);
    });
}

#[test]
fn deleting_a_loan_puts_everything_back() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 10_000_000).await;
        let before = rows(&app.state.db).await;
        let loan = json!({ "name": "Loan", "owed_minor": 1_000_000, "annual_rate": 12, "emi_minor": 100_000, "next_emi_on": today(), "from_account_id": bank });
        let l = p.ask("POST", "/loans", loan).await.is(200);
        p.ask(
            "DELETE",
            &format!("/loans/{}", l["id"].as_str().unwrap()),
            Value::Null,
        )
        .await
        .is(200);
        assert_eq!(p.balance(&bank).await, 10_000_000);
        let after = rows(&app.state.db).await;
        for t in ["accounts", "loans", "recurring_rules"] {
            assert_eq!(after[t], before[t], "{t}");
        }
    });
}

#[test]
fn money_back_from_a_deposit_is_the_deposit_and_its_interest() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 20_000_000).await;
        app.age_accounts().await;
        let fd = json!({ "kind": "fd", "name": "FD", "from_account_id": bank, "amount_minor": 10_000_000, "start_on": months_back(5, 12), "maturity_on": months_back(5, 0) });
        let plan = p.ask("POST", "/investments", fd).await.is(200);
        let id = plan["id"].as_str().unwrap();
        // The bank already shows it.
        let credit = p.entry(json!({ "kind": "income", "amount_minor": 10_700_000, "account_id": bank, "occurred_on": months_back(5, 0), "payee": "FD PROCEEDS" })).await;
        let held = p.balance(&bank).await;
        let back = json!({ "to_account_id": bank, "amount_minor": 10_700_000, "on": months_back(5, 0), "close": true });
        let path = format!("/investments/{id}/withdraw");
        let done = p.ask("POST", &path, back.clone()).await.is(200);
        assert_eq!(
            (&done["status"], &done["invested_minor"]),
            (&json!("closed"), &json!(0))
        );
        assert_eq!(p.balance(&bank).await, held);
        let t = p.get(&format!("/transactions/{credit}")).await;
        assert_eq!(t["kind"], "transfer");
        let all = p.get("/transactions/totals?kind=income").await;
        assert_eq!(all["income_minor"], 700_000);
        p.ask("POST", &path, back).await.is(409);
        // Taken back: without the transfer and the interest, the deposit is there again.
        for q in ["kind=income", "kind=transfer&amount_from=107000"] {
            let t = p.get(&format!("/transactions?{q}")).await["items"][0]["id"].clone();
            p.ask(
                "DELETE",
                &format!("/transactions/{}", t.as_str().unwrap()),
                Value::Null,
            )
            .await;
        }
        let open = p
            .ask("POST", &format!("/investments/{id}/resume"), json!({}))
            .await
            .is(200);
        assert_eq!(
            (&open["status"], &open["invested_minor"]),
            (&json!("ended"), &json!(10_000_000))
        );
        p.ask(
            "POST",
            &path,
            json!({ "to_account_id": bank, "amount_minor": 1, "on": today() + chrono::Duration::days(1) }),
        )
        .await
        .is(400);
    });
}

#[test]
fn an_imported_deposit_is_found_and_becomes_a_plan() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let mut other = app.person().await;
        let bank = p.account("bank", 20_000_000).await;
        app.age_accounts().await;
        let (open, end) = (months_back(5, 9), months_back(5, 3));
        for (kind, amount, on, payee) in [
            ("expense", 10_000_000, open, "FD Booking"),
            ("income", 60_000, months_back(5, 6), "FD Interest"),
            ("income", 10_350_000, end, "FD Closure Proceeds"),
            ("expense", 5_000_000, months_back(5, 1), "Fixed Deposit"),
            ("expense", 5_000_000, end, "Croma"),
        ] {
            p.entry(json!({ "kind": kind, "amount_minor": amount, "account_id": bank, "occurred_on": on, "payee": payee })).await;
        }
        let held = p.balance(&bank).await;
        assert_eq!(other.get("/investments/found").await, json!([]));
        let found = p.get("/investments/found").await;
        assert_eq!(found.as_array().unwrap().len(), 2, "{found}");
        assert_eq!(found[0]["back_minor"], Value::Null);
        assert_eq!(found[1]["back_minor"], 10_350_000);
        let key = format!("fd:{}", found[0]["transaction_id"].as_str().unwrap());
        p.ask(
            "POST",
            "/recurring/suggestions/dismiss",
            json!({ "key": key }),
        )
        .await
        .is(200);

        let fd = json!({ "kind": "fd", "name": "FD", "from_account_id": bank, "amount_minor": 10_000_000, "start_on": open });
        let plan = p.ask("POST", "/investments", fd).await.is(200);
        assert_eq!(p.get("/investments/found").await, json!([]));
        let finished = |all: Value, id: Value| {
            let a = all.as_array().unwrap().iter().find(|a| a["id"] == id);
            a.unwrap()["finished"].clone()
        };
        let account = plan["account_id"].clone();
        assert_eq!(finished(p.get("/accounts").await, account.clone()), false);
        let back =
            json!({ "to_account_id": bank, "amount_minor": 10_350_000, "on": end, "close": true });
        let path = format!("/investments/{}/withdraw", plan["id"].as_str().unwrap());
        let done = p.ask("POST", &path, back).await.is(200);
        assert_eq!(
            (&done["put_in_minor"], &done["earned_minor"]),
            (&json!(10_000_000), &json!(350_000))
        );
        assert_eq!(finished(p.get("/accounts").await, account), true);
        // Only what the entries are changed. No money appeared or went.
        assert_eq!(p.balance(&bank).await, held);
        let all = p.get("/transactions/totals?kind=income").await;
        assert_eq!(all["income_minor"], 410_000);
    });
}

#[test]
fn tags_import_rules_and_deleted_entries_can_be_managed() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let mut other = app.person().await;
        let bank = p.account("bank", 0).await;
        let empty = p.account("cash", 0).await;
        let mut ids = vec![];
        for tags in [json!(["trip"]), json!(["trips", "trip"]), json!(["trips"])] {
            ids.push(p.entry(json!({ "kind": "expense", "amount_minor": 100, "account_id": bank, "occurred_on": today(), "tags": tags })).await);
        }
        let tags = p.get("/tags/usage").await;
        assert_eq!(
            (&tags[0]["name"], &tags[0]["count"]),
            (&json!("trip"), &json!(2))
        );
        let trip = format!("/tags/{}", tags[0]["id"].as_str().unwrap());
        other
            .ask("PATCH", &trip, json!({ "name": "x" }))
            .await
            .is(404);
        let r = p
            .ask("PATCH", &trip, json!({ "name": "Trips" }))
            .await
            .is(200);
        assert_eq!(r["merged"], true);
        let tags = p.get("/tags/usage").await;
        assert_eq!(tags.as_array().unwrap().len(), 1);
        assert_eq!(tags[0]["count"], 3);
        p.ask(
            "DELETE",
            &format!("/tags/{}", tags[0]["id"].as_str().unwrap()),
            Value::Null,
        )
        .await
        .is(200);

        let food = p.category("Groceries").await;
        let rule = json!({ "pattern": " Corner  SHOP ", "category_id": food });
        let r = p.ask("POST", "/category-rules", rule.clone()).await.is(200);
        assert_eq!(r["pattern"], "corner shop");
        p.ask("POST", "/category-rules", rule.clone()).await.is(409);
        other.ask("POST", "/category-rules", rule).await.is(400);
        let path = format!("/category-rules/{}", r["id"].as_str().unwrap());
        other.ask("DELETE", &path, Value::Null).await.is(404);
        p.ask("DELETE", &path, Value::Null).await.is(200);

        let moved = p.entry(json!({ "kind": "transfer", "amount_minor": 70, "account_id": bank, "to_account_id": empty, "occurred_on": today() })).await;
        for id in [&ids[0], &moved] {
            p.ask("DELETE", &format!("/transactions/{id}"), Value::Null)
                .await;
        }
        let gone = p.get("/transactions/deleted").await;
        assert_eq!(gone["items"].as_array().unwrap().len(), 2, "{gone}");
        p.ask(
            "POST",
            &format!("/transactions/{}/restore", ids[0]),
            json!({}),
        )
        .await;
        let gone = p.get("/transactions/deleted").await;
        assert_eq!(gone["items"].as_array().unwrap().len(), 1);

        // An account nothing uses can go, and one in use says why not.
        let no = p
            .ask("DELETE", &format!("/accounts/{bank}"), Value::Null)
            .await;
        assert!(no.message().contains("3 transactions"), "{}", no.body);
        no.is(409);
        other
            .ask("DELETE", &format!("/accounts/{empty}"), Value::Null)
            .await
            .is(404);
        p.ask("DELETE", &format!("/accounts/{empty}"), Value::Null)
            .await
            .is(200);
        assert_eq!(p.get("/accounts").await.as_array().unwrap().len(), 1);
    });
}

#[test]
fn a_salary_is_suggested_as_regular_income() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 0).await;
        let card = p.account("credit_card", 0).await;
        for m in 0..4 {
            for (account, amount) in [(&bank, 19_300_000), (&card, 50_000)] {
                p.entry(json!({ "kind": "income", "amount_minor": amount, "account_id": account, "occurred_on": months_back(1, m), "payee": "NEFT ACME PAYROLL" })).await;
            }
        }
        // Money back on a card is a refund, not income.
        let all = p.get("/recurring/suggestions").await;
        assert_eq!(all.as_array().unwrap().len(), 1, "{all}");
        let s = &all[0];
        assert_eq!(
            (&s["kind"], &s["occurrences"]),
            (&json!("income"), &json!(4))
        );
        // It is no payment, so Insights does not warn about it.
        let odd = p.get("/insights/anomalies").await.to_string();
        assert!(!odd.contains("untracked_recurring"), "{odd}");
        let rule = json!({ "kind": "income", "amount_minor": 19_300_000, "account_id": bank, "payee": "Salary", "frequency": "monthly", "start_on": s["next_on"], "from_transaction": s["transaction_id"], "mode": "confirm" });
        p.ask("POST", "/recurring", rule).await.is(200);
        assert_eq!(p.get("/recurring/suggestions").await, json!([]));
        let f = p.get("/forecast?days=60").await;
        assert_eq!(f["items"][0]["delta_minor"], 19_300_000);
    });
}

#[test]
fn a_deposit_that_came_back_is_closed_when_its_plan_is_added_later() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 20_000_000).await;
        let fund = p.account("investment", 0).await;
        let (start, end) = (months_back(5, 10), months_back(5, 1));
        let mv = |from: &str, to: &str, n: i64, on: chrono::NaiveDate| json!({ "kind": "transfer", "amount_minor": n, "account_id": from, "to_account_id": to, "occurred_on": on });
        p.entry(mv(&bank, &fund, 10_000_000, start)).await;
        p.entry(mv(&fund, &bank, 10_512_000, end)).await;
        p.entry(json!({ "kind": "income", "amount_minor": 512_000, "account_id": fund, "occurred_on": end })).await;
        let fd = json!({ "kind": "fd", "name": "FD", "from_account_id": bank, "account_id": fund, "amount_minor": 10_000_000, "start_on": start });
        let mut late = fd.clone();
        late["start_on"] = json!(today());
        p.ask("POST", "/investments", late).await.is(400);
        p.ask("POST", "/investments", fd).await.is(200);
        let plan = p.get("/investments").await["items"][0].clone();
        assert_eq!(
            (
                &plan["status"],
                &plan["put_in_minor"],
                &plan["earned_minor"],
                &plan["invested_minor"]
            ),
            (
                &json!("closed"),
                &json!(10_000_000),
                &json!(512_000),
                &json!(0)
            )
        );
        let a = p.get("/accounts").await;
        let a = a
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == fund.as_str())
            .unwrap();
        assert_eq!(a["finished"], true);
    });
}

#[test]
fn an_import_row_can_be_money_back_on_a_spending_category() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 0).await;
        let tax = p.category("Income tax").await;
        let body = statement(
            &bank,
            "05/06/2026,Tax office,1143.00\n06/06/2026,Friend,70.00\n",
            "",
        );
        let d = p.ask("POST", "/imports", body).await.is(201);
        let path = format!("/imports/{}", d["batch"]["id"].as_str().unwrap());
        let ids: Vec<Value> = d["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect();
        // Among many rows it stays a mistake.
        let all = p
            .ask("PATCH", &path, json!({ "ids": ids, "category_id": tax }))
            .await
            .is(200);
        assert_ne!(all["rows"][0]["category_id"], tax.as_str());
        let one = p
            .ask(
                "PATCH",
                &path,
                json!({ "ids": [ids[0]], "category_id": tax }),
            )
            .await
            .is(200);
        assert_eq!(one["rows"][0]["category_id"], tax.as_str());
        p.ask("POST", &format!("{path}/commit"), json!({}))
            .await
            .is(200);
        let d = p
            .get("/reports/dashboard?from=2026-06-01&to=2026-06-30")
            .await;
        assert_eq!(
            (&d["income_minor"], &d["refunds_minor"]),
            (&json!(7_000), &json!(114_300))
        );
    });
}

#[test]
fn cash_from_a_machine_is_offered_as_a_transfer() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 0).await;
        let body = statement(&bank, "05/06/2026,ATM WDL 0042 MG ROAD,-2000.00\n06/06/2026,ATM ANNUAL FEE,-200.00\n07/06/2026,ATMOSPHERE CAFE,-90.00\n08/06/2026,CREDIT CARD PAYMENT AUTOPAY,-900.00\n09/06/2026,UPI-FRESH MART-payment,-80.00\n10/06/2026,DEBIT CARD PAYMENT SHOP,-70.00\n", "");
        let d = p.ask("POST", "/imports", body).await.is(201);
        let offered: Vec<&Value> = d["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| &r["looks_like_transfer"])
            .collect();
        assert_eq!(offered, [true, false, false, true, false, false]);
    });
}

#[test]
fn a_deleted_half_comes_back_and_joins_the_half_that_stayed() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        let cash = p.account("cash", 0).await;
        let file = |rows: &str| statement(&bank, rows, "");
        let d = p
            .ask(
                "POST",
                "/imports",
                file("05/06/2026,ATM WDL MG ROAD,-2000.00\n"),
            )
            .await
            .is(201);
        let path = format!("/imports/{}", d["batch"]["id"].as_str().unwrap());
        assert_eq!(d["rows"][0]["usual_transfer_account_id"], Value::Null);
        let to = json!({ "ids": [d["rows"][0]["id"]], "transfer_account_id": cash });
        p.ask("PATCH", &path, to).await.is(200);
        p.ask("POST", &format!("{path}/commit"), json!({}))
            .await
            .is(200);
        let held = (p.balance(&bank).await, p.balance(&cash).await);
        let half = p.on(&cash).await[0]["id"].as_str().unwrap().to_string();
        let gone = p
            .ask("DELETE", &format!("/transactions/{half}"), Value::Null)
            .await
            .is(200);
        assert!(gone["kept_on"].is_string());
        p.ask(
            "POST",
            &format!("/transactions/{half}/restore"),
            Value::Null,
        )
        .await
        .is(200);
        assert_eq!((p.balance(&bank).await, p.balance(&cash).await), held);
        assert_eq!(p.on(&bank).await[0]["kind"], "transfer");
        assert_eq!(p.get("/transactions/totals").await["expense_minor"], 0);
        // When the half that stayed has changed since, the two are not the same money.
        p.ask("DELETE", &format!("/transactions/{half}"), Value::Null)
            .await
            .is(200);
        let left = p.on(&bank).await[0]["id"].as_str().unwrap().to_string();
        p.ask("DELETE", &format!("/transactions/{left}"), Value::Null)
            .await
            .is(200);
        p.ask(
            "POST",
            &format!("/transactions/{half}/restore"),
            Value::Null,
        )
        .await
        .is(409);
        p.ask(
            "POST",
            &format!("/transactions/{left}/restore"),
            Value::Null,
        )
        .await
        .is(200);
        p.ask(
            "POST",
            &format!("/transactions/{half}/restore"),
            Value::Null,
        )
        .await
        .is(200);
        assert_eq!((p.balance(&bank).await, p.balance(&cash).await), held);
        // The next statement knows where this money goes.
        let d = p
            .ask(
                "POST",
                "/imports",
                file("05/07/2026,ATM WDL MG ROAD,-1000.00\n"),
            )
            .await
            .is(201);
        assert_eq!(d["rows"][0]["usual_transfer_account_id"], cash.as_str());
    });
}

#[test]
fn a_reminder_to_confirm_goes_when_it_is_confirmed() {
    with_app(|app| async move {
        let mut p = app.person().await;
        let bank = p.account("bank", 1_000_000).await;
        p.ask("POST", "/recurring", json!({ "kind": "expense", "amount_minor": 180_000, "account_id": bank, "payee": "Power", "frequency": "monthly", "start_on": today(), "mode": "confirm" })).await.is(200);
        crate::reminders::run(&app.state.db).await.unwrap();
        let unread = |n: Value| {
            n.as_array()
                .unwrap()
                .iter()
                .filter(|x| x["kind"] == "confirm" && x["read_at"].is_null())
                .count()
        };
        assert_eq!(unread(p.get("/notifications").await), 1);
        let due = p.get("/recurring/pending").await[0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        p.ask(
            "POST",
            &format!("/recurring/occurrences/{due}/confirm"),
            json!({}),
        )
        .await
        .is(200);
        assert_eq!(unread(p.get("/notifications").await), 0);
    });
}
