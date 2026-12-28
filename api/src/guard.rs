//! Edge protections: real client address, request limits, and shared concurrency caps for heavy work.
//!
//! The limits are token buckets. Each holds `burst` tokens and fills at `per_minute`; a request takes one, and is refused
//! when there are none. Signed-in people have buckets of their own, so an address shared by many (an office, a mobile
//! network, a VPN) doesn't make them share a limit. Everyone else is counted by address.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Mutex, MutexGuard, OnceLock},
    time::{Duration, SystemTime},
};

use axum::{
    extract::{ConnectInfo, FromRequestParts, Request, State},
    http::{header, HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use tokio::sync::Semaphore;

use crate::{auth::AuthUser, AppState};

/// Header the edge middleware sets (and always overwrites) with the address we trust for this request.
pub(crate) const CLIENT_IP_HEADER: &str = "x-client-ip";

/// A bucket is kept as one number: the time (ms) at which it will be full again. Nothing has to run to fill it, and a full
/// one needn't be kept at all.
///
/// Takes a token: the new time, or how long (ms) until there is one.
fn take(full_at: i64, now: i64, a: Allowance) -> Result<i64, i64> {
    let from_empty = a.refill_ms() * i64::from(a.burst);
    // Never emptier than empty, which is what a clock that was set back would otherwise look like.
    let next = full_at.clamp(now, now + from_empty) + a.refill_ms();
    let wait = next - now - from_empty;
    if wait > 0 {
        Err(wait)
    } else {
        Ok(next)
    }
}

struct Buckets {
    full_at: HashMap<(String, &'static str), i64>,
    /// Size at which full buckets are next thrown out. Moves with the size, so a crowd doesn't mean a sweep per request.
    sweep_at: usize,
}

const SWEEP_AT: usize = 20_000;

/// The buckets this process keeps.
fn buckets() -> MutexGuard<'static, Buckets> {
    static B: OnceLock<Mutex<Buckets>> = OnceLock::new();
    B.get_or_init(|| {
        Mutex::new(Buckets {
            full_at: HashMap::new(),
            sweep_at: SWEEP_AT,
        })
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

impl Buckets {
    fn take(&mut self, who: &str, a: Allowance, now: i64) -> Result<(), i64> {
        if self.full_at.len() >= self.sweep_at {
            self.full_at.retain(|_, t| *t > now);
            self.sweep_at = SWEEP_AT.max(self.full_at.len() * 2);
        }
        let t = self.full_at.entry((who.to_string(), a.name)).or_insert(now);
        *t = take(*t, now, a)?;
        Ok(())
    }

    fn give_back(&mut self, who: &str, a: Allowance) {
        if let Some(t) = self.full_at.get_mut(&(who.to_string(), a.name)) {
            *t -= a.refill_ms();
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Takes one of `who`'s tokens, or says how long (ms) until there is one. Asked here first, then of the bucket every copy
/// of the API shares when Redis is set, so running more copies or restarting one doesn't hand out more attempts. If Redis
/// can't be reached, the bucket kept here still applies.
async fn spend(state: &AppState, who: &str, a: Allowance) -> Result<(), i64> {
    buckets().take(who, a, now_ms())?;
    let Some(redis) = state.cache.as_ref().filter(|_| a.shared) else {
        return Ok(());
    };
    match redis
        .take_token(&a.redis_key(who), a.refill_ms(), a.burst)
        .await
    {
        Some(wait) if wait > 0 => Err(wait),
        _ => Ok(()),
    }
}

/// Puts back a token whose request turned out not to be the kind being limited.
async fn refund(state: &AppState, who: &str, a: Allowance) {
    buckets().give_back(who, a);
    if let Some(redis) = state.cache.as_ref().filter(|_| a.shared) {
        redis.return_token(&a.redis_key(who), a.refill_ms()).await;
    }
}

/// One kind of request, and how many of them one address or person may make.
#[derive(Debug, PartialEq, Clone, Copy)]
struct Allowance {
    name: &'static str,
    /// How many at once, after a quiet spell.
    burst: u32,
    /// How many a minute after that.
    per_minute: u32,
    /// Counted across every copy of the API. The general allowance isn't: it only keeps one source from swamping this
    /// process, and asking Redis on every request would slow everyone down.
    shared: bool,
    message: &'static str,
}

impl Allowance {
    /// Time in which one token comes back.
    fn refill_ms(&self) -> i64 {
        60_000 / i64::from(self.per_minute)
    }

    fn redis_key(&self, who: &str) -> String {
        format!("pp:tb:{}:{who}", self.name)
    }
}

/// Anything that guesses at or hands out credentials, from one address. Successful sign-ins are given back.
const SIGN_IN: Allowance = Allowance {
    name: "auth",
    burst: 20,
    per_minute: 10,
    shared: true,
    message: "Too many sign-in attempts from your network. Wait a minute, then try again.",
};
/// The same for someone already signed in, who has to prove it's still them.
const CONFIRM: Allowance = Allowance {
    message: "Too many password or code attempts. Wait a minute, then try again.",
    ..SIGN_IN
};
/// Leaving for Google, GitHub and so on. Nothing is guessed at, so this only keeps the table of started sign-ins small.
const OAUTH_START: Allowance = Allowance {
    name: "oauth",
    burst: 60,
    per_minute: 60,
    shared: true,
    message: "Too many sign-ins were started from your network. Wait a minute, then try again.",
};
/// Reading statements, converting photos, building exports, asking the AI.
const HEAVY: Allowance = Allowance {
    name: "heavy",
    burst: 40,
    per_minute: 40,
    shared: true,
    message: "That's a lot of files and reports in one minute. Wait a moment, then carry on.",
};
/// Everything together, from an address that isn't signed in.
const GENERAL: Allowance = Allowance {
    name: "all",
    burst: 600,
    per_minute: 600,
    shared: false,
    message: "Too many requests from your network in the last minute. Wait a moment and try again.",
};
/// Everything together, from one person. Far more than tapping through the app gets to.
const PERSON: Allowance = Allowance {
    message: "Too many requests from your account in the last minute. Wait a moment and try again.",
    ..GENERAL
};
/// Looking up who a cookie or token belongs to, for one address. Given back when it belongs to someone, so only made-up
/// ones run it down; it stops them from costing a database query each, however many are sent.
const LOOKUP: Allowance = Allowance {
    name: "who",
    ..GENERAL
};

/// The tighter allowance a request also counts against, if any.
fn tighter(method: &Method, path: &str) -> Option<Allowance> {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    let post = method == Method::POST;
    if post && p.starts_with("/auth/") && p != "/auth/logout" {
        return Some(SIGN_IN);
    }
    if post && matches!(p, "/me/password" | "/me/2fa/enable" | "/me/2fa/disable")
        || method == Method::DELETE && p == "/me/account"
    {
        return Some(CONFIRM);
    }
    if method == Method::GET && p.starts_with("/auth/oauth/") && p.ends_with("/start") {
        return Some(OAUTH_START);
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

/// Requests that prove who someone is, so that one that succeeds was no guess. The other sign-in requests stay counted:
/// they create accounts or send email, or (a lost authenticator) answer the same whether or not they worked.
fn proves_identity(a: Allowance, path: &str) -> bool {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    a == CONFIRM || matches!(p, "/auth/login" | "/auth/token" | "/auth/token/refresh")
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

/// Who a request comes from, when its cookie or token says. The answer is kept with the request, so it isn't asked twice.
/// Err when this address has sent too many that belong to nobody.
async fn identify(
    state: &AppState,
    address: &str,
    req: Request,
) -> (Request, Result<Option<AuthUser>, i64>) {
    let headers = req.headers();
    if !headers.contains_key(header::COOKIE) && !headers.contains_key(header::AUTHORIZATION) {
        return (req, Ok(None));
    }
    if let Err(wait) = spend(state, address, LOOKUP).await {
        return (req, Err(wait));
    }
    let (mut parts, body) = req.into_parts();
    let user = AuthUser::from_request_parts(&mut parts, state).await.ok();
    if let Some(u) = user {
        parts.extensions.insert(u);
        crate::observe::is_from(u.id);
    }
    (Request::from_parts(parts, body), Ok(user))
}

fn refuse(wait_ms: i64, a: Allowance) -> Response {
    // Rounded up: a moment early would be refused again.
    let secs = (wait_ms + 999) / 1000;
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, secs.to_string())],
        Json(serde_json::json!({ "error": { "code": "rate_limited", "message": a.message } })),
    )
        .into_response()
}

/// Sets the trusted client address header and applies the request limits.
pub(crate) async fn edge(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let ip = client_ip(&state, &req);
    let shown = ip.map(|i| i.to_string()).unwrap_or_default();
    if let Ok(v) = HeaderValue::from_str(&shown) {
        req.headers_mut()
            .insert(HeaderName::from_static(CLIENT_IP_HEADER), v);
    }
    // Health checks are the server asking after itself.
    let Some(address) = ip
        .map(limit_key)
        .filter(|_| !matches!(req.uri().path(), "/health" | "/ready"))
    else {
        return run(req, next).await;
    };
    let user;
    (req, user) = identify(&state, &address, req).await;
    let person = match user {
        Ok(u) => u.map(|u| format!("user:{}", u.id)),
        Err(wait) => return refuse(wait, LOOKUP),
    };
    match &person {
        // The lookup is given back only once the request is let in, so someone flooding from their own account soon
        // stops costing lookups too.
        Some(p) => match spend(&state, p, PERSON).await {
            Ok(()) => refund(&state, &address, LOOKUP).await,
            Err(wait) => return refuse(wait, PERSON),
        },
        None => {
            if let Err(wait) = spend(&state, &address, GENERAL).await {
                return refuse(wait, GENERAL);
            }
        }
    }
    let Some(extra) = tighter(req.method(), req.uri().path()) else {
        return run(req, next).await;
    };
    // Signing in is counted by address even when signed in: it can be about any account.
    let who = match person {
        Some(p) if extra != SIGN_IN && extra != OAUTH_START => p,
        _ => address,
    };
    if let Err(wait) = spend(&state, &who, extra).await {
        return refuse(wait, extra);
    }
    let give_back = proves_identity(extra, req.uri().path());
    let res = run(req, next).await;
    // Taken first and given back after, so guesses sent all at once can't get in ahead of the count.
    if give_back && res.status().is_success() {
        refund(&state, &who, extra).await;
    }
    res
}

/// Runs a request, with a limit on how long it may take.
async fn run(req: Request, next: Next) -> Response {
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

    fn empty() -> Buckets {
        Buckets {
            full_at: HashMap::new(),
            sweep_at: SWEEP_AT,
        }
    }

    #[test]
    fn a_bucket_empties_and_fills_steadily() {
        let mut b = empty();
        let t = 1_000_000;
        for _ in 0..20 {
            assert_eq!(b.take("a", SIGN_IN, t), Ok(()));
        }
        // One comes back every six seconds, not all of them on the minute.
        assert_eq!(b.take("a", SIGN_IN, t), Err(6000));
        assert_eq!(b.take("a", SIGN_IN, t + 5999), Err(1));
        assert_eq!(b.take("a", SIGN_IN, t + 6000), Ok(()));
        assert_eq!(b.take("a", SIGN_IN, t + 6000), Err(6000));
        // A clock set back an hour leaves an empty bucket, not an hour's wait.
        assert_eq!(take(t + 3_600_000, t, SIGN_IN), Err(6000));
        // Being refused doesn't push the next one further away, and others aren't affected.
        assert_eq!(b.take("a", SIGN_IN, t + 12_000), Ok(()));
        assert_eq!(b.take("b", SIGN_IN, t), Ok(()));
        // However long it has been, no more than a full bucket.
        let later = t + 86_400_000;
        let got = (0..50)
            .filter(|_| b.take("a", SIGN_IN, later).is_ok())
            .count();
        assert_eq!(got, 20);
    }

    #[test]
    fn a_returned_token_can_be_used_again() {
        let mut b = empty();
        for _ in 0..200 {
            assert_eq!(b.take("a", SIGN_IN, 0), Ok(()));
            b.give_back("a", SIGN_IN);
        }
        let got = (0..50).filter(|_| b.take("a", SIGN_IN, 0).is_ok()).count();
        assert_eq!(got, 20);
        // Giving back to a bucket that has filled meanwhile doesn't overfill it.
        b.give_back("a", SIGN_IN);
        let got = (0..50)
            .filter(|_| b.take("a", SIGN_IN, 999_999).is_ok())
            .count();
        assert_eq!(got, 20);
    }

    #[test]
    fn full_buckets_are_thrown_out() {
        let mut b = empty();
        for i in 0..SWEEP_AT {
            assert_eq!(b.take(&i.to_string(), SIGN_IN, 0), Ok(()));
        }
        assert_eq!(b.take("late", SIGN_IN, 60_000), Ok(()));
        assert_eq!(b.full_at.len(), 1);
    }

    #[test]
    fn only_proof_of_identity_is_given_back() {
        let back = |p: &str| proves_identity(tighter(&Method::POST, p).unwrap(), p);
        for p in [
            "/api/v1/auth/login",
            "/auth/token",
            "/auth/token/refresh",
            "/me/password",
        ] {
            assert!(back(p), "{p}");
        }
        for p in [
            "/auth/register",
            "/auth/forgot",
            "/auth/2fa/lost",
            "/imports",
        ] {
            assert!(!back(p), "{p}");
        }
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
            Some("oauth")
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
