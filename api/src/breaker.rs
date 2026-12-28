//! Circuit breakers for the services this one depends on. After several failures in a row a service is left alone for a
//! while, and callers are told so at once: people don't wait out a timeout each, requests don't pile up behind it, and
//! the service gets room to recover. Then one call is let through; if that works, so does everything else again.
//!
//! Each copy of the API keeps its own, since what one copy can't reach another may.

use std::{
    collections::HashMap,
    fmt,
    sync::{Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

use tracing::Instrument;

const TRIP_AFTER: u32 = 5;
const REST: Duration = Duration::from_secs(30);
/// Redis is next door and asked all the time, so finding out soon that it's back is cheap.
const REDIS_REST: Duration = Duration::from_secs(5);
pub const REDIS: &str = "Redis";

struct Breaker {
    rest: Duration,
    failures: u32,
    /// Set while the service is being left alone.
    until: Option<Instant>,
}

impl Breaker {
    fn of(service: &str) -> Self {
        Self {
            rest: if service == REDIS { REDIS_REST } else { REST },
            failures: 0,
            until: None,
        }
    }

    /// Whether a call may go ahead. Once the rest is over one may, and the next only after another rest unless that one
    /// has reported back. (So a call that never reports, because its request was dropped, can't block the rest for good.)
    fn admit(&mut self, now: Instant) -> bool {
        match self.until {
            Some(t) if now < t => false,
            Some(_) => {
                self.until = Some(now + self.rest);
                true
            }
            None => true,
        }
    }

    /// Returns true when this changed whether calls go ahead.
    fn report(&mut self, ok: bool, now: Instant) -> bool {
        let was_open = self.until.is_some();
        if ok {
            self.failures = 0;
            self.until = None;
        } else {
            self.failures += 1;
            if self.failures >= TRIP_AFTER {
                self.until = Some(now + self.rest);
            }
        }
        was_open != self.until.is_some()
    }
}

fn all() -> MutexGuard<'static, HashMap<String, Breaker>> {
    static B: OnceLock<Mutex<HashMap<String, Breaker>>> = OnceLock::new();
    B.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// False while `service` is being left alone. After true, say how it went with `report`.
pub fn admit(service: &str) -> bool {
    all()
        .entry(service.to_string())
        .or_insert_with(|| Breaker::of(service))
        .admit(Instant::now())
}

/// `ok` is whether the service is working, not whether it liked the question.
pub fn report(service: &str, ok: bool) {
    let changed = all()
        .entry(service.to_string())
        .or_insert_with(|| Breaker::of(service))
        .report(ok, Instant::now());
    match (changed, ok) {
        (true, true) => tracing::info!("{service} is answering again"),
        (true, false) => tracing::warn!("{service} keeps failing: leaving it alone for a while"),
        _ => {}
    }
}

#[derive(Debug)]
pub enum CallError {
    /// Not asked, because it has been failing.
    Resting,
    Failed(reqwest::Error),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Resting => write!(f, "not asked, as it has been failing"),
            Self::Failed(e) => write!(f, "{e}"),
        }
    }
}

/// Sends a request to `service`. No answer, a server error and "too many requests" count against it; any other refusal
/// doesn't, or a visitor could switch a service off for everyone with a few bad requests.
pub async fn send(
    service: &str,
    req: reqwest::RequestBuilder,
) -> Result<reqwest::Response, CallError> {
    if !admit(service) {
        return Err(CallError::Resting);
    }
    let span = tracing::info_span!(
        "call",
        otel.name = service,
        otel.kind = "client",
        http.response.status_code = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    );
    let res = req.send().instrument(span.clone()).await;
    match &res {
        Ok(r) => span.record("http.response.status_code", r.status().as_u16()),
        Err(_) => span.record("otel.status_code", "ERROR"),
    };
    report(
        service,
        res.as_ref().is_ok_and(|r| {
            !r.status().is_server_error() && r.status() != reqwest::StatusCode::TOO_MANY_REQUESTS
        }),
    );
    res.map_err(CallError::Failed)
}

/// The same, where only a success will do.
pub async fn send_ok(
    service: &str,
    req: reqwest::RequestBuilder,
) -> Result<reqwest::Response, CallError> {
    send(service, req)
        .await?
        .error_for_status()
        .map_err(CallError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_after_failures_in_a_row_and_tests_with_one_call() {
        let mut b = Breaker::of("x");
        let t = Instant::now();
        for _ in 0..TRIP_AFTER - 1 {
            assert!(b.admit(t));
            assert!(!b.report(false, t));
        }
        // A success in between starts the count again.
        b.report(true, t);
        for i in 1..=TRIP_AFTER {
            assert!(b.admit(t));
            assert_eq!(b.report(false, t), i == TRIP_AFTER);
        }
        assert!(!b.admit(t));
        assert!(!b.admit(t + REST - Duration::from_millis(1)));
        // One at a time after the rest.
        assert!(b.admit(t + REST));
        assert!(!b.admit(t + REST));
        // Still failing: another rest. Then working: open to all.
        b.report(false, t + REST);
        assert!(!b.admit(t + REST + REST / 2));
        assert!(b.admit(t + REST * 2));
        assert!(b.report(true, t + REST * 2));
        assert!(b.admit(t + REST * 2) && b.admit(t + REST * 2));
    }

    #[test]
    fn a_test_call_that_never_reports_does_not_block_for_good() {
        let mut b = Breaker::of("x");
        let t = Instant::now();
        for _ in 0..TRIP_AFTER {
            b.report(false, t);
        }
        assert!(b.admit(t + REST));
        assert!(!b.admit(t + REST));
        assert!(b.admit(t + REST * 2));
    }
}
