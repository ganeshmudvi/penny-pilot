//! Edge protections: real client address, a per-IP rate limiter, and shared concurrency caps for heavy work.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header::HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use tokio::sync::Semaphore;

use crate::AppState;

/// Header the edge middleware sets (and always overwrites) with the address we trust for this request.
pub(crate) const CLIENT_IP_HEADER: &str = "x-client-ip";

const WINDOW: Duration = Duration::from_secs(60);
const LIMIT_PER_WINDOW: u32 = 20;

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
async fn within_limit(state: &AppState, ip: &str, bucket: &'static str) -> bool {
    if !allow(ip, bucket, LIMIT_PER_WINDOW, Instant::now()) {
        return false;
    }
    let Some(redis) = &state.cache else {
        return true;
    };
    redis
        .count(&format!("pp:rl:{bucket}:{ip}"), WINDOW.as_secs())
        .await
        .is_none_or(|n| n <= LIMIT_PER_WINDOW)
}

/// Which limiter bucket a request falls into, if any.
fn bucket_for(method: &Method, path: &str) -> Option<&'static str> {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    match (method, p) {
        (&Method::POST, "/auth/login" | "/auth/register" | "/auth/forgot" | "/auth/2fa/lost")
        | (&Method::POST, "/auth/token" | "/auth/token/refresh") => Some("auth"),
        (&Method::GET, _) if p.starts_with("/auth/oauth/") && p.ends_with("/start") => Some("auth"),
        _ => None,
    }
}

fn client_ip(state: &AppState, req: &Request) -> String {
    let socket = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    if state.config.trust_proxy {
        if let Some(ip) = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
        {
            return ip.to_string();
        }
    }
    socket.map(|i| i.to_string()).unwrap_or_default()
}

/// Sets the trusted client address header and throttles credential-style endpoints.
pub(crate) async fn edge(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let ip = client_ip(&state, &req);
    if let Ok(v) = HeaderValue::from_str(&ip) {
        req.headers_mut()
            .insert(HeaderName::from_static(CLIENT_IP_HEADER), v);
    }
    if let Some(bucket) = bucket_for(req.method(), req.uri().path()) {
        if !ip.is_empty() && !within_limit(&state, &ip, bucket).await {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(axum::http::header::RETRY_AFTER, "60")],
                Json(serde_json::json!({ "error": { "code": "rate_limited",
                    "message": "Easy there, speed racer. That's a lot of sign-in activity from one place. Give it a minute and try again." } })),
            )
                .into_response();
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
    fn buckets() {
        assert_eq!(
            bucket_for(&Method::POST, "/api/v1/auth/login"),
            Some("auth")
        );
        assert_eq!(
            bucket_for(&Method::GET, "/api/v1/auth/oauth/google/start"),
            Some("auth")
        );
        assert_eq!(bucket_for(&Method::GET, "/api/v1/me"), None);
    }
}
