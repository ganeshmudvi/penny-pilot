//! How fast the API answers. Every copy counts its requests into bands of time and adds them to one table twice a minute,
//! so the figures cover all copies, and survive them.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, OnceLock},
    time::Duration,
};

use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::{auth::AuthUser, error::AppResult, AppState};

/// Upper ends of the bands, in ms. Closer together where most requests are.
pub const BANDS: [i32; 17] = [
    5, 10, 25, 50, 75, 100, 150, 200, 300, 500, 750, 1000, 1500, 2500, 5000, 10_000, 30_000,
];
/// Anything slower.
const BEYOND: i32 = i32::MAX;
const FLUSH_EVERY: Duration = Duration::from_secs(30);

/// (requests, errors) by route and band. In order, so that copies writing at once lock rows in the same order.
type Counts = BTreeMap<(String, i32), (i64, i64)>;

fn counts() -> MutexGuard<'static, Counts> {
    static C: OnceLock<Mutex<Counts>> = OnceLock::new();
    C.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn band(ms: u64) -> i32 {
    BANDS
        .into_iter()
        .find(|b| ms <= *b as u64)
        .unwrap_or(BEYOND)
}

pub fn note(route: String, ms: u64, failed: bool) {
    let mut c = counts();
    let e = c.entry((route, band(ms))).or_default();
    e.0 += 1;
    e.1 += i64::from(failed);
}

/// Adds what has been counted to the table. If that fails, it is kept for next time.
pub async fn flush(db: &PgPool) {
    let taken = std::mem::take(&mut *counts());
    if taken.is_empty() {
        return;
    }
    let (mut routes, mut bands, mut requests, mut errors) = (vec![], vec![], vec![], vec![]);
    for ((r, b), (n, e)) in &taken {
        routes.push(r.as_str());
        bands.push(*b);
        requests.push(*n);
        errors.push(*e);
    }
    let saved = sqlx::query(
        "INSERT INTO request_stats AS s (slot, route, within_ms, requests, errors)
         SELECT date_bin('5 minutes', now(), '2000-01-01'), * FROM unnest($1::text[], $2::int[], $3::bigint[], $4::bigint[])
         ON CONFLICT (slot, route, within_ms) DO UPDATE SET requests = s.requests + EXCLUDED.requests, errors = s.errors + EXCLUDED.errors",
    )
    .bind(&routes)
    .bind(&bands)
    .bind(&requests)
    .bind(&errors)
    .execute(db)
    .await;
    if let Err(e) = saved {
        tracing::warn!("request times not saved: {e}");
        let mut c = counts();
        for (k, (n, e)) in taken {
            let x = c.entry(k).or_default();
            x.0 += n;
            x.1 += e;
        }
    }
}

pub async fn keep_flushing(db: PgPool) {
    loop {
        tokio::time::sleep(FLUSH_EVERY).await;
        flush(&db).await;
    }
}

/// The time within which a share `q` of requests was answered, from (band, requests) in order of band. Taken as evenly
/// spread within a band. None without requests.
fn quantile(bands: &BTreeMap<i32, i64>, q: f64) -> Option<i64> {
    let total: i64 = bands.values().sum();
    if total == 0 {
        return None;
    }
    let wanted = q * total as f64;
    let mut before = 0;
    for (&top, &n) in bands {
        if (before + n) as f64 >= wanted && n > 0 {
            if top == BEYOND {
                return Some(i64::from(BANDS[BANDS.len() - 1]));
            }
            let bottom = BANDS.into_iter().rev().find(|b| *b < top).unwrap_or(0);
            let share = (wanted - before as f64) / n as f64;
            return Some((f64::from(bottom) + share * f64::from(top - bottom)).round() as i64);
        }
        before += n;
    }
    None
}

#[derive(Default)]
struct Tally {
    bands: BTreeMap<i32, i64>,
    requests: i64,
    errors: i64,
}

impl Tally {
    fn add(&mut self, band: i32, requests: i64, errors: i64) {
        *self.bands.entry(band).or_default() += requests;
        self.requests += requests;
        self.errors += errors;
    }
}

#[derive(Deserialize)]
pub struct Period {
    hours: Option<i32>,
}

#[derive(Serialize)]
struct Route {
    route: String,
    requests: i64,
    errors: i64,
    p95_ms: Option<i64>,
}

#[derive(Serialize)]
pub struct Latency {
    hours: i32,
    requests: i64,
    /// Failed on our side (5xx).
    errors: i64,
    p50_ms: Option<i64>,
    p95_ms: Option<i64>,
    p99_ms: Option<i64>,
    /// What administrators are alerted above.
    alert_ms: i64,
    slowest: Vec<Route>,
}

pub async fn report(
    State(s): State<AppState>,
    user: AuthUser,
    Query(q): Query<Period>,
) -> AppResult<Json<Latency>> {
    crate::admin::require_admin(&s, &user).await?;
    let hours = q.hours.unwrap_or(24).clamp(1, 168);
    let rows: Vec<(String, i32, i64, i64)> = sqlx::query_as(
        "SELECT route, within_ms, sum(requests)::bigint, sum(errors)::bigint FROM request_stats
         WHERE slot > now() - make_interval(hours => $1) GROUP BY 1, 2",
    )
    .bind(hours)
    .fetch_all(&s.db)
    .await?;
    let mut all = Tally::default();
    let mut by_route: BTreeMap<String, Tally> = BTreeMap::new();
    for (route, band, n, e) in rows {
        all.add(band, n, e);
        by_route.entry(route).or_default().add(band, n, e);
    }
    let mut slowest: Vec<Route> = by_route
        .into_iter()
        .map(|(route, t)| Route {
            route,
            requests: t.requests,
            errors: t.errors,
            p95_ms: quantile(&t.bands, 0.95),
        })
        .collect();
    slowest.sort_by_key(|r| std::cmp::Reverse(r.p95_ms));
    slowest.truncate(8);
    Ok(Json(Latency {
        hours,
        requests: all.requests,
        errors: all.errors,
        p50_ms: quantile(&all.bands, 0.5),
        p95_ms: quantile(&all.bands, 0.95),
        p99_ms: quantile(&all.bands, 0.99),
        alert_ms: alert_ms(),
        slowest,
    }))
}

fn alert_ms() -> i64 {
    std::env::var("P95_ALERT_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(1000)
}

/// Fewer requests than this in a quarter of an hour say little.
const ENOUGH: i64 = 50;

/// What is wrong with the last quarter of an hour, if anything.
fn trouble(t: &Tally, limit: i64) -> Option<(&'static str, String)> {
    if t.requests < ENOUGH {
        return None;
    }
    if t.errors * 20 >= t.requests {
        return Some((
            "errors",
            format!(
                "{} of the last {} requests failed on the server. See Admin, Overview.",
                t.errors, t.requests
            ),
        ));
    }
    let p95 = quantile(&t.bands, 0.95)?;
    (p95 > limit).then(|| {
        (
            "slow",
            format!(
                "The app is slow: 1 in 20 requests is taking over {p95} ms. See Admin, Overview."
            ),
        )
    })
}

/// The job: tells administrators when the app has been slow or failing, or a backup is overdue. Once every six hours at
/// most for each, in the app and by email like any other alert.
pub async fn watch(s: &AppState) -> AppResult<()> {
    let rows: Vec<(i32, i64, i64)> = sqlx::query_as(
        "SELECT within_ms, sum(requests)::bigint, sum(errors)::bigint FROM request_stats
         WHERE slot > now() - interval '15 minutes' GROUP BY 1",
    )
    .fetch_all(&s.db)
    .await?;
    let mut t = Tally::default();
    for (band, n, e) in rows {
        t.add(band, n, e);
    }
    let mut found: Vec<(&str, String)> = trouble(&t, alert_ms()).into_iter().collect();
    // Only where backups run at all, and a new one has had time to try again. They are daily; a day and a bit allows for a
    // slow one.
    let overdue: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM backup_runs WHERE finished_at < now() - interval '1 hour') AND NOT EXISTS
           (SELECT 1 FROM backup_runs WHERE ok AND finished_at > now() - interval '26 hours')",
    )
    .fetch_one(&s.db)
    .await?;
    if overdue {
        found.push((
            "backup",
            "There hasn't been a good backup for over a day. See Admin, Overview.".into(),
        ));
    }
    for (what, message) in found {
        tracing::error!(alert = what, "{message}");
        sqlx::query(
            "INSERT INTO notifications (user_id, kind, message, dedupe_key, link)
             SELECT id, 'system', $1, 'system:' || $2 || ':' || (extract(epoch FROM now())::bigint / 21600), '/admin'
             FROM users WHERE is_admin AND disabled_at IS NULL
             ON CONFLICT (user_id, dedupe_key) DO NOTHING",
        )
        .bind(message)
        .bind(what)
        .execute(&s.db)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(times: &[(u64, i64)], errors: i64) -> Tally {
        let mut t = Tally::default();
        for (ms, n) in times {
            t.add(band(*ms), *n, 0);
        }
        t.errors = errors;
        t
    }

    #[test]
    fn quantiles_come_from_the_right_band() {
        // 90 fast ones and 10 slow: the 95th of 100 is halfway into the slow band.
        let t = tally(&[(8, 90), (400, 10)], 0);
        assert_eq!(quantile(&t.bands, 0.5), Some(8));
        assert_eq!(quantile(&t.bands, 0.95), Some(400));
        assert_eq!(quantile(&t.bands, 1.0), Some(500));
        assert_eq!(quantile(&BTreeMap::new(), 0.95), None);
        assert_eq!(
            quantile(&tally(&[(90_000, 3)], 0).bands, 0.95),
            Some(30_000)
        );
        assert_eq!(
            (band(0), band(5), band(6), band(30_001)),
            (5, 5, 10, BEYOND)
        );
    }

    #[test]
    fn alerts_only_on_enough_of_a_problem() {
        let kind = |t: &Tally| trouble(t, 1000).map(|x| x.0);
        assert_eq!(kind(&tally(&[(20, 1000)], 0)), None);
        assert_eq!(kind(&tally(&[(4000, 49)], 0)), None);
        assert_eq!(kind(&tally(&[(20, 90), (4000, 10)], 0)), Some("slow"));
        assert_eq!(kind(&tally(&[(20, 98), (4000, 2)], 0)), None);
        assert_eq!(kind(&tally(&[(20, 100)], 5)), Some("errors"));
        assert_eq!(kind(&tally(&[(20, 100)], 4)), None);
    }
}
