//! Edge protections: real client address, a per-IP rate limiter, and shared concurrency caps for heavy work.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, FromRequestParts, Request, State},
    http::{header::HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use tokio::sync::Semaphore;

use crate::{auth::AuthUser, AppState};

/// Header the edge middleware sets (and always overwrites) with the address we trust for this request.
pub(crate) const CLIENT_IP_HEADER: &str = "x-client-ip";

const WINDOW: Duration = Duration::from_secs(60);

/// Fixed-window counters keyed by (ip, bucket). Small and lock-based; entries are swept as windows expire.
type Counters = HashMap<(String, &'static str), (Instant, u32)>;

struct Limiter {
    map: Mutex<Counters>,
}

fn limiter() -> &'static Limiter {
    static L: OnceLock<Limiter> = OnceLock::new();
    L.get_or_init(|| Limiter {
        map: Mutex::new(HashMap::new()),
    })
}

/// True when this hit is within the allowance.
fn allow(ip: &str, bucket: &'static str, limit: u32, now: Instant) -> bool {
    let mut m = limiter().map.lock().unwrap_or_else(|e| e.into_inner());
    if m.len() > 20_000 {
        m.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
    }
    let e = m.entry((ip.to_string(), bucket)).or_insert((now, 0));
    if now.duration_since(e.0) >= WINDOW {
        *e = (now, 0);
    }
    e.1 += 1;
    e.1 <= limit
}

/// True while this address is within its allowance. Counted here first, then across every copy of the API when Redis is
/// set, so running more copies or restarting one doesn't hand out more attempts. If Redis can't be reached, the count
/// kept here still applies.
async fn within_limit(state: &AppState, who: &str, a: Allowance) -> bool {
    if !allow(who, a.name, a.per_window, Instant::now()) {
        return false;
    }
    let Some(redis) = state.cache.as_ref().filter(|_| a.shared) else {
        return true;
    };
    redis
        .count(&format!("pp:rl:{}:{who}", a.name), WINDOW.as_secs())
        .await
        .is_none_or(|n| n <= a.per_window)
}

/// One kind of request, and how many a minute one address may make.
#[derive(Debug, PartialEq, Clone, Copy)]
struct Allowance {
    name: &'static str,
    per_window: u32,
    /// Counted across every copy of the API. The general allowance isn't: it only keeps one address from swamping this
    /// process, and asking Redis on every request would slow everyone down.
    shared: bool,
    message: &'static str,
}

/// Anything that guesses at or hands out credentials.
const SIGN_IN: Allowance = Allowance {
    name: "auth",
    per_window: 20,
    shared: true,
    message: "Easy there, speed racer. That's a lot of sign-in activity from one place. Give it a minute and try again.",
};
/// Reading statements, converting photos, building exports, asking the AI.
const HEAVY: Allowance = Allowance {
    name: "heavy",
    per_window: 40,
    shared: true,
    message: "That's a lot of files and reports in one minute. Wait a moment, then carry on.",
};
/// Everything together. Far more than a person tapping through the app, or a household behind one address, gets to.
const GENERAL: Allowance = Allowance {
    name: "all",
    per_window: 600,
    shared: false,
    message: "Too many requests from your network in the last minute. Wait a moment and try again.",
};

/// The tighter allowance a request also counts against, if any.
fn tighter(method: &Method, path: &str) -> Option<Allowance> {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    let post = method == Method::POST;
    if post && p.starts_with("/auth/") && p != "/auth/logout"
        || post && matches!(p, "/me/password" | "/me/2fa/enable" | "/me/2fa/disable")
        || method == Method::DELETE && p == "/me/account"
        || method == Method::GET && p.starts_with("/auth/oauth/") && p.ends_with("/start")
    {
        return Some(SIGN_IN);
    }
    if post
        && (matches!(
            p,
            "/imports" | "/imports/preview" | "/ai/ask" | "/reports/custom/export"
        ) || p.ends_with("/receipts"))
        || method == Method::GET && p == "/me/export"
    {
        return Some(HEAVY);
    }
    None
}

/// Addresses that only exist inside a private network, where our own proxies are.
fn is_internal(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
    }
}

/// The visitor's address from an X-Forwarded-For chain. Each proxy adds the address it was called from at the end, so
/// the beginning is whatever the visitor cared to claim. Reading from the end, the first address outside our own network
/// is the one that really connected. When all are internal (used at home), it is the first in the chain.
fn visitor(chain: &str) -> Option<IpAddr> {
    let ips: Vec<IpAddr> = chain
        .split(',')
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .map(|ip| ip.to_canonical())
        .collect();
    ips.iter()
        .rev()
        .find(|ip| !is_internal(ip))
        .or(ips.first())
        .copied()
}

fn client_ip(state: &AppState, req: &Request) -> Option<IpAddr> {
    let forwarded = || {
        let chain: Vec<&str> = req
            .headers()
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        visitor(&chain.join(","))
    };
    let socket = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_canonical());
    if state.config.trust_proxy {
        forwarded().or(socket)
    } else {
        socket
    }
}

/// What an allowance is counted against. An IPv6 connection comes with a whole block of addresses (a /64) to pick from,
/// so the block counts as one.
fn limit_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v) => v.to_string(),
        IpAddr::V6(v) => {
            let s = v.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

/// Lets only administrators past for anything under /admin. Every handler there checks as well; this is here so that a new
/// one whose author forgets is closed rather than open.
pub(crate) async fn admin_area(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let path = path.strip_prefix("/api/v1").unwrap_or(path);
    if path != "/admin" && !path.starts_with("/admin/") {
        return next.run(req).await;
    }
    let (mut parts, body) = req.into_parts();
    let user = match AuthUser::from_request_parts(&mut parts, &state).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = crate::admin::require_admin(&state, &user).await {
        return e.into_response();
    }
    next.run(Request::from_parts(parts, body)).await
}

/// Sets the trusted client address header and applies the request limits.
pub(crate) async fn edge(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let ip = client_ip(&state, &req);
    let shown = ip.map(|i| i.to_string()).unwrap_or_default();
    if let Ok(v) = HeaderValue::from_str(&shown) {
        req.headers_mut()
            .insert(HeaderName::from_static(CLIENT_IP_HEADER), v);
    }
    // The health check is the server asking after itself.
    if let Some(ip) = ip.filter(|_| req.uri().path() != "/health") {
        let who = limit_key(ip);
        let extra = tighter(req.method(), req.uri().path());
        for a in std::iter::once(GENERAL).chain(extra) {
            if !within_limit(&state, &who, a).await {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(axum::http::header::RETRY_AFTER, "60")],
                    Json(serde_json::json!({ "error": { "code": "rate_limited", "message": a.message } })),
                )
                    .into_response();
            }
        }
    }
    // Long-running uploads (statement parsing, receipts) get more time than ordinary calls.
    let path = req.uri().path();
    let secs = if path.contains("/imports") || path.ends_with("/receipts") {
        180
    } else {
        60
    };
    match tokio::time::timeout(Duration::from_secs(secs), next.run(req)).await {
        Ok(res) => res,
        Err(_) => (
            StatusCode::REQUEST_TIMEOUT,
            Json(serde_json::json!({ "error": { "code": "timeout",
                "message": "That took longer than we allow, so we stopped it. Please try again, or try a smaller request." } })),
        )
            .into_response(),
    }
}

/// Caps simultaneous Argon2 hashes so a burst of logins can't starve the machine.
pub(crate) fn argon_permits() -> &'static Semaphore {
    static S: OnceLock<Semaphore> = OnceLock::new();
    S.get_or_init(|| Semaphore::new(4))
}

/// Caps simultaneous PDF and spreadsheet parses.
pub(crate) fn parse_permits() -> &'static Semaphore {
    static S: OnceLock<Semaphore> = OnceLock::new();
    S.get_or_init(|| Semaphore::new(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_blocks_after_limit_and_resets() {
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(allow("9.9.9.9", "t", 3, t0));
        }
        assert!(!allow("9.9.9.9", "t", 3, t0));
        assert!(allow(
            "9.9.9.9",
            "t",
            3,
            t0 + WINDOW + Duration::from_secs(1)
        ));
        assert!(allow("8.8.8.8", "t", 3, t0));
    }

    #[test]
    fn allowances() {
        let kind = |m: Method, p: &str| tighter(&m, p).map(|a| a.name);
        for p in [
            "/auth/login",
            "/auth/token",
            "/auth/reset",
            "/auth/2fa/lost",
            "/me/password",
        ] {
            assert_eq!(
                kind(Method::POST, &format!("/api/v1{p}")),
                Some("auth"),
                "{p}"
            );
        }
        assert_eq!(
            kind(Method::GET, "/api/v1/auth/oauth/google/start"),
            Some("auth")
        );
        assert_eq!(kind(Method::POST, "/api/v1/imports/preview"), Some("heavy"));
        assert_eq!(
            kind(Method::POST, "/api/v1/transactions/1/receipts"),
            Some("heavy")
        );
        assert_eq!(kind(Method::POST, "/api/v1/auth/logout"), None);
        assert_eq!(kind(Method::GET, "/api/v1/me"), None);
    }

    #[test]
    fn visitors_cannot_choose_their_address() {
        let ip = |chain| visitor(chain).map(|i| i.to_string());
        // Straight to the web server, and through a reverse proxy.
        assert_eq!(ip("203.0.113.9").as_deref(), Some("203.0.113.9"));
        assert_eq!(
            ip("203.0.113.9, 172.18.0.5").as_deref(),
            Some("203.0.113.9")
        );
        // Claims made by the visitor come first and are ignored.
        assert_eq!(
            ip("8.8.8.8, 203.0.113.9, 172.18.0.5").as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(
            ip("10.0.0.1, 203.0.113.9, 172.18.0.5").as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(ip("nonsense, 203.0.113.9").as_deref(), Some("203.0.113.9"));
        // At home everything is internal.
        assert_eq!(
            ip("192.168.1.20, 172.18.0.5").as_deref(),
            Some("192.168.1.20")
        );
        // Node writes IPv4 callers this way.
        assert_eq!(
            ip("::ffff:203.0.113.9, ::ffff:172.18.0.5").as_deref(),
            Some("203.0.113.9")
        );
        assert_eq!(ip(""), None);
    }

    #[test]
    fn an_ipv6_block_counts_as_one() {
        let key = |s: &str| limit_key(s.parse().unwrap());
        assert_eq!(key("2001:db8:1:2::1"), key("2001:db8:1:2:ffff::9"));
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
    }
}
