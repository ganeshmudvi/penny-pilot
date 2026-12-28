//! Optional Redis cache for the pages that add up a lot of entries (dashboard, budgets, insights...). Off unless
//! REDIS_URL is set, and never required: when Redis is down or slow, everything is worked out from the database.
//!
//! These are people's finances, so a stale figure is a wrong figure. Nothing is ever deleted from the cache by name;
//! instead every key contains a version that changes, before the response goes out, whenever its owner changes anything:
//!
//!   pp:epoch      changes when everyone's figures may have: new exchange rates, a restart
//!   pp:v:{user}   changes after every request from that user that isn't a plain read, and when a bill of theirs is posted
//!   pp:c:{user}:{epoch}:{version}:{slot}:{path}
//!
//! It also holds `pp:tb:{bucket}:{who}`, the sign-in and heavy-work limits that all copies of the API share (guard.rs).
//!
//! `slot` is the current quarter of an hour. Every timezone's midnight falls on one, so "today" can't go stale either.

use std::{
    future::Future,
    sync::atomic::{AtomicI64, Ordering},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{FromRequestParts, Request, State},
    http::{header, HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use tracing::Instrument;
use uuid::Uuid;

use crate::{auth::AuthUser, breaker, AppState};

/// Reads worth keeping: each adds up many entries and has no side effects.
const CACHED: [&str; 10] = [
    "/reports/dashboard",
    "/reports/monthly-summary",
    "/budgets",
    "/insights",
    "/insights/compare",
    "/insights/anomalies",
    "/forecast",
    "/networth",
    "/recurring/upcoming",
    "/recurring/suggestions",
];

const EPOCH: &str = "pp:epoch";
/// Length of a slot, and so the longest anything can live.
const SLOT_SECS: i64 = 900;
/// Past this, asking Redis would cost more than it saves.
const PATIENCE: Duration = Duration::from_millis(250);
/// How long to leave Redis alone after a failed read.
const PAUSE_SECS: i64 = 10;
const MAX_BODY: usize = 1024 * 1024;
const X_CACHE: HeaderName = HeaderName::from_static("x-cache");

/// The same sums as `guard::take`, done inside Redis so that two copies of the API can't both take the last token, and by
/// Redis's clock so theirs needn't agree. A bucket is dropped once it is full.
const TAKE: &str = r"
local t = redis.call('TIME')
local now = t[1] * 1000 + math.floor(t[2] / 1000)
local refill = tonumber(ARGV[1])
local from_empty = refill * tonumber(ARGV[2])
local full_at = tonumber(redis.call('GET', KEYS[1]) or 0)
full_at = math.min(math.max(full_at, now), now + from_empty) + refill
local wait = full_at - now - from_empty
if wait > 0 then return wait end
redis.call('SET', KEYS[1], string.format('%.0f', full_at), 'PX', full_at - now)
return 0";
const RETURN: &str = r"
local left = redis.call('PTTL', KEYS[1]) - tonumber(ARGV[1])
if left > 0 then
  local full_at = redis.call('GET', KEYS[1]) - ARGV[1]
  redis.call('SET', KEYS[1], string.format('%.0f', full_at), 'PX', left)
else
  redis.call('DEL', KEYS[1])
end";

pub struct Cache {
    conn: ConnectionManager,
    /// Unix time until which the cache isn't read or written.
    off_until: AtomicI64,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn key(user: Uuid, epoch: &str, version: &str, at: i64, path: &str) -> String {
    format!("pp:c:{user}:{epoch}:{version}:{}:{path}", at / SLOT_SECS)
}

fn cacheable(path: &str) -> bool {
    CACHED.contains(&path.strip_prefix("/api/v1").unwrap_or(path))
}

/// What Redis answered, or None if it failed or took too long.
async fn in_time<T>(ask: impl Future<Output = redis::RedisResult<T>>) -> Option<T> {
    if !breaker::admit(breaker::REDIS) {
        return None;
    }
    let answer = tokio::time::timeout(PATIENCE, ask).await;
    breaker::report(breaker::REDIS, matches!(answer, Ok(Ok(_))));
    match answer {
        Ok(Ok(v)) => Some(v),
        Ok(Err(e)) => {
            tracing::warn!("redis: {e}");
            None
        }
        Err(_) => {
            tracing::warn!("redis: no answer in time");
            None
        }
    }
}

impl Cache {
    /// None when REDIS_URL is blank. A bad address stops the start-up, like any other wrong setting.
    pub async fn from_env() -> Result<Option<Self>, String> {
        let url = std::env::var("REDIS_URL").unwrap_or_default();
        if url.trim().is_empty() {
            return Ok(None);
        }
        // The address can hold a password, so it stays out of the message.
        let client = redis::Client::open(url.trim())
            .map_err(|_| "REDIS_URL isn't a valid Redis address (redis://host:6379)".to_string())?;
        let config = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(1)))
            .set_response_timeout(Some(PATIENCE));
        let conn = ConnectionManager::new_lazy_with_config(client, config)
            .map_err(|e| format!("Redis cache: {e}"))?;
        let cache = Self {
            conn,
            off_until: AtomicI64::new(0),
        };
        // Changes made while this process wasn't watching (another version, a restore) must not be hidden.
        cache.renew(EPOCH).await;
        Ok(Some(cache))
    }

    async fn run<T: redis::FromRedisValue>(&self, cmd: redis::Cmd) -> Option<T> {
        let mut conn = self.conn.clone();
        in_time(cmd.query_async(&mut conn)).await
    }

    /// Takes a token from a bucket shared by every copy of the API (see guard.rs): 0 when there was one, otherwise how long
    /// (ms) until there is. None when Redis can't say.
    pub async fn take_token(&self, name: &str, refill_ms: i64, burst: u32) -> Option<i64> {
        let mut cmd = redis::cmd("EVAL");
        cmd.arg(TAKE).arg(1).arg(name).arg(refill_ms).arg(burst);
        self.run(cmd).await
    }

    pub async fn return_token(&self, name: &str, refill_ms: i64) {
        let mut cmd = redis::cmd("EVAL");
        cmd.arg(RETURN).arg(1).arg(name).arg(refill_ms);
        self.run::<()>(cmd).await;
    }

    fn pause(&self, secs: i64) {
        self.off_until.fetch_max(now() + secs, Ordering::Relaxed);
    }

    /// Gives `name` a new version, which abandons everything cached under the old one. If that fails, the cache stays off
    /// here until everything in it has expired: slower is fine, out of date isn't. Other copies of the API may still be
    /// reading it, so it is tried again until it works.
    async fn renew(&self, name: &str) {
        async fn set(mut conn: ConnectionManager, name: &str) -> bool {
            let mut cmd = redis::cmd("SET");
            cmd.arg(name).arg(Uuid::new_v4().simple().to_string());
            in_time(cmd.query_async::<()>(&mut conn)).await.is_some()
        }
        if set(self.conn.clone(), name).await {
            return;
        }
        self.pause(SLOT_SECS);
        let (conn, name, until) = (self.conn.clone(), name.to_string(), now() + SLOT_SECS);
        tokio::spawn(async move {
            while now() < until {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if set(conn.clone(), &name).await {
                    return;
                }
            }
        });
    }

    /// Everyone's figures may have changed.
    pub async fn renew_all(&self) {
        self.renew(EPOCH).await;
    }

    pub async fn renew_user(&self, user: Uuid) {
        self.renew(&format!("pp:v:{user}")).await;
    }

    /// The current epoch and user version. Versions are random, not counted, so one that Redis evicted can't come back
    /// with a value it had before.
    async fn versions(&self, user: Uuid) -> Option<(String, String)> {
        let mut out = vec![];
        for name in [EPOCH.to_string(), format!("pp:v:{user}")] {
            // "Set unless present, and give me what was there" in one step.
            let fresh = Uuid::new_v4().simple().to_string();
            let mut cmd = redis::cmd("SET");
            cmd.arg(&name).arg(&fresh).arg("NX").arg("GET");
            out.push(self.run::<Option<String>>(cmd).await?.unwrap_or(fresh));
        }
        let version = out.pop()?;
        Some((out.pop()?, version))
    }
}

/// Answers repeat reads from the cache, and moves the user's version on after anything that isn't a read.
pub async fn layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let Some(cache) = state.cache.clone() else {
        return next.run(req).await;
    };
    let read = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if read && (*req.method() != Method::GET || !cacheable(req.uri().path())) {
        return next.run(req).await;
    }
    // Signed out, expired and so on: the handler gives its usual answer.
    let (mut parts, body) = req.into_parts();
    let Ok(user) = AuthUser::from_request_parts(&mut parts, &state).await else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    parts.extensions.insert(user);
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.to_string())
        .unwrap_or_default();
    let req = Request::from_parts(parts, body);

    if !read {
        // In its own task, so a browser that hangs up can't stop the version moving on after the change was saved.
        let task = tokio::spawn(
            async move {
                let res = next.run(req).await;
                cache.renew_user(user.id).await;
                res
            }
            .in_current_span(),
        );
        return task
            .await
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let at = now();
    if at < cache.off_until.load(Ordering::Relaxed) {
        return next.run(req).await;
    }
    // The version is read before the figures are. A change in between moves it on, and this result is never looked up.
    let Some((epoch, version)) = cache.versions(user.id).await else {
        cache.pause(PAUSE_SECS);
        return next.run(req).await;
    };
    let key = key(user.id, &epoch, &version, at, &path);
    let mut get = redis::cmd("GET");
    get.arg(&key);
    match cache.run::<Option<Vec<u8>>>(get).await {
        Some(Some(hit)) => {
            return (
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    ),
                    (X_CACHE, HeaderValue::from_static("hit")),
                ],
                hit,
            )
                .into_response()
        }
        Some(None) => {}
        None => {
            cache.pause(PAUSE_SECS);
            return next.run(req).await;
        }
    }

    let res = next.run(req).await;
    if res.status() != StatusCode::OK {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(bytes) = to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if bytes.len() <= MAX_BODY {
        let mut set = redis::cmd("SET");
        set.arg(&key).arg(&bytes[..]).arg("EX").arg(SLOT_SECS);
        cache.run::<()>(set).await;
    }
    parts
        .headers
        .insert(X_CACHE, HeaderValue::from_static("miss"));
    Response::from_parts(parts, Body::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_reads_are_cached() {
        assert!(cacheable("/api/v1/budgets"));
        assert!(cacheable("/budgets"));
        assert!(!cacheable("/api/v1/transactions"));
        assert!(!cacheable("/api/v1/budgets/123"));
        assert!(!cacheable("/api/v1/me"));
    }

    #[test]
    fn keys_separate_people_versions_and_days() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let base = key(a, "e1", "v1", 0, "/budgets?month=2026-12");
        assert_eq!(base, key(a, "e1", "v1", 899, "/budgets?month=2026-12"));
        for other in [
            key(b, "e1", "v1", 0, "/budgets?month=2026-12"),
            key(a, "e2", "v1", 0, "/budgets?month=2026-12"),
            key(a, "e1", "v2", 0, "/budgets?month=2026-12"),
            key(a, "e1", "v1", 900, "/budgets?month=2026-12"),
            key(a, "e1", "v1", 0, "/budgets?month=2026-11"),
        ] {
            assert_ne!(base, other);
        }
        // Midnight in Kathmandu (UTC+5:45), one of the least round offsets there is, starts a new slot.
        let midnight = 1_798_416_000 - (5 * 3600 + 45 * 60);
        assert_ne!((midnight - 1) / SLOT_SECS, midnight / SLOT_SECS);
    }
}
