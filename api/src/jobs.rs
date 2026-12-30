//! Work done outside a request: emails, and everything that happens by the clock. Jobs are rows in the database, so a
//! restart loses none, and any number of copies of the API can share them (see the `jobs` table).
//!
//! A job is done at least once. If a copy dies after an email has gone out but before it could say so, the email goes
//! out again, which beats it never arriving.

use std::{sync::Arc, time::Duration};

use sqlx::{PgExecutor, PgPool};
use tokio::sync::{watch, Semaphore};
use tracing::Instrument;
use uuid::Uuid;

use crate::{
    alerts, analytics, emails, error::AppError, fx, latency, loans, receipts, recurring, reminders,
    reset, summary, tokens, twofa, AppState,
};

/// Things that happen by the clock, and how many seconds apart. Each is one row that is put back after every run, so
/// only one copy does it each time.
const REGULAR: [(&str, i64); 10] = [
    // Posts what is due and adds reminders.
    ("recurring", 60),
    ("digests", 120),
    ("receipt cleanup", 120),
    // These two look for people whose email is due, and add a job for each.
    ("summaries", 600),
    ("reports", 600),
    ("exchange rates", 3600),
    ("cleanup", 3600),
    // Looks two weeks ahead for everyone whose money may run out.
    ("forecast warnings", 21600),
    ("prune", 3600),
    // Tells administrators when the app is slow or failing, or a backup is overdue.
    ("watch", 300),
];

/// One copy does this many at a time.
const AT_ONCE: u32 = 4;
/// Past this, another copy may take a job over...
const LEASE_SECS: i64 = 300;
/// ...so this one stops well before.
const MAX_RUN: Duration = Duration::from_secs(240);
/// The last comes about 40 minutes after the first.
const MAX_ATTEMPTS: i32 = 5;
/// How long until a job that couldn't be tried is looked at again. Short, as another copy may be able to do it.
const NOT_NOW_SECS: i64 = 15;
const IDLE: Duration = Duration::from_secs(1);

pub enum JobError {
    /// Went wrong: try again, but not for ever.
    Failed(String),
    /// Couldn't be tried: something it needs is known to be down. Doesn't use up an attempt.
    NotNow(String),
}

impl From<AppError> for JobError {
    fn from(e: AppError) -> Self {
        // Debug, because what an internal error shows people leaves out the cause.
        Self::Failed(format!("{e:?}"))
    }
}

impl From<sqlx::Error> for JobError {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

pub type JobResult = Result<(), JobError>;

/// Adds a job. With a `key`, does nothing while another with the same one is waiting.
pub async fn add(
    db: impl PgExecutor<'_>,
    kind: &str,
    user_id: Uuid,
    key: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO jobs (kind, user_id, dedupe_key) VALUES ($1,$2,$3)
         ON CONFLICT (dedupe_key) WHERE finished_at IS NULL DO NOTHING",
    )
    .bind(kind)
    .bind(user_id)
    .bind(key)
    .execute(db)
    .await?;
    Ok(())
}

/// How many of these someone asked for in the last hour, to cap emails anyone can trigger.
pub async fn asked_lately(db: &PgPool, kind: &str, user_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE user_id = $1 AND kind = $2 AND created_at > now() - interval '1 hour'",
    )
    .bind(user_id)
    .bind(kind)
    .fetch_one(db)
    .await
}

#[derive(sqlx::FromRow)]
struct Job {
    id: i64,
    kind: String,
    user_id: Option<Uuid>,
    payload: serde_json::Value,
    attempts: i32,
    old: bool,
}

async fn work(state: AppState, job: &Job) -> JobResult {
    if let Some(user) = job.user_id {
        let text = |k: &str| job.payload[k].as_str().unwrap_or_default().to_string();
        return match job.kind.as_str() {
            "verify email" => emails::mail_verification(&state, user).await,
            "reset email" => reset::mail_link(&state, user).await,
            "2fa email" => twofa::mail_disable_link(&state, user).await,
            "digest" => emails::mail_digest(&state, user).await,
            "summary" => summary::mail_month(&state, user, &text("month")).await,
            "report" => analytics::mail_report(&state, user, &text("report")).await,
            _ => Err(unknown()),
        };
    }
    match job.kind.as_str() {
        "recurring" => {
            // Reminders don't depend on the posting having worked.
            let posted = recurring::run_due(&state.db, state.cache.as_deref()).await;
            loans::charge_all(&state.db, state.cache.as_deref(), None).await?;
            reminders::run(&state.db).await?;
            let n = posted?;
            if n > 0 {
                tracing::info!("generated {n} recurring occurrences");
                alerts::budget_alerts_for_all(&state.db).await;
            }
        }
        "forecast warnings" => reminders::run_forecasts(&state).await?,
        "digests" => emails::plan_digests(&state).await?,
        "summaries" => summary::plan(&state).await?,
        "reports" => analytics::plan_reports(&state).await?,
        "receipt cleanup" => receipts::sweep(&state).await?,
        "cleanup" => tokens::purge(&state).await?,
        "watch" => latency::watch(&state).await?,
        "exchange rates" => {
            if let Some(n) = fx::refresh_if_stale(&state.db, &state.http).await? {
                tracing::info!("refreshed {n} exchange rates");
                if let Some(c) = &state.cache {
                    c.renew_all().await;
                }
            }
        }
        "prune" => {
            // Failures stay for a fortnight, for whoever goes looking.
            sqlx::query(
                "DELETE FROM jobs WHERE finished_at < now() - CASE WHEN failed THEN interval '14 days' ELSE interval '1 day' END",
            )
            .execute(&state.db)
            .await?;
            for q in [
                "DELETE FROM idempotency_keys WHERE started_at < now() - interval '1 day'",
                "DELETE FROM request_stats WHERE slot < now() - interval '14 days'",
                "DELETE FROM backup_runs WHERE finished_at < now() - interval '1 year'",
            ] {
                sqlx::query(q).execute(&state.db).await?;
            }
        }
        _ => return Err(unknown()),
    }
    Ok(())
}

/// During an upgrade, a newer copy can add kinds this one hasn't heard of. Leave them for it.
fn unknown() -> JobError {
    JobError::NotNow("this version doesn't know this kind of job".into())
}

fn regular_secs(job: &Job) -> Option<i64> {
    REGULAR
        .iter()
        .find(|(k, _)| job.user_id.is_none() && *k == job.kind)
        .map(|r| r.1)
}

/// Seconds to wait after the nth failure: half a minute, two, eight, half an hour.
fn backoff(attempts: i32) -> i64 {
    30 * 4_i64.pow(attempts.clamp(1, 4) as u32 - 1)
}

async fn claim(db: &PgPool, me: Uuid) -> Result<Option<Job>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE jobs SET attempts = attempts + 1, locked_by = $1, locked_until = now() + make_interval(secs => $2)
         WHERE id = (SELECT id FROM jobs
                     WHERE finished_at IS NULL AND run_at <= now() AND (locked_until IS NULL OR locked_until < now())
                     ORDER BY run_at LIMIT 1 FOR UPDATE SKIP LOCKED)
         RETURNING id, kind, user_id, payload, attempts, created_at < now() - interval '1 day' AS old",
    )
    .bind(me)
    .bind(LEASE_SECS as f64)
    .fetch_optional(db)
    .await
}

async fn run(state: AppState, me: Uuid, job: Job) {
    let every = regular_secs(&job);
    let db = state.db.clone();
    let job = Arc::new(job);
    let result = if every.is_none() && job.attempts > MAX_ATTEMPTS {
        // Every earlier attempt ended without a word, so it probably brings the whole process down.
        Err(JobError::Failed("never finished".into()))
    } else {
        // In a task of its own, so that a panic is an error like any other.
        let mut task = tokio::spawn({
            let job = job.clone();
            async move { work(state, &job).await }.in_current_span()
        });
        match tokio::time::timeout(MAX_RUN, &mut task).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => Err(JobError::Failed(format!("panicked: {e}"))),
            Err(_) => {
                task.abort();
                Err(JobError::Failed("took too long".into()))
            }
        }
    };
    // (seconds until it runs again, or None when it is over; attempts so far; what went wrong; gave up)
    let (again, attempts, error, failed) = match result {
        Ok(()) => (every, 0, None, false),
        Err(JobError::NotNow(e)) => {
            let over = every.is_none() && job.old;
            (
                (!over).then_some(NOT_NOW_SECS),
                job.attempts - 1,
                Some(e),
                over,
            )
        }
        Err(JobError::Failed(e)) => {
            let over = every.is_none() && job.attempts >= MAX_ATTEMPTS;
            let wait = backoff(job.attempts).min(every.unwrap_or(i64::MAX));
            ((!over).then_some(wait), job.attempts, Some(e), over)
        }
    };
    if let Some(e) = &error {
        let next = again.map_or("giving up".to_string(), |s| {
            format!("trying again in {s} s")
        });
        tracing::error!(
            "job {} ({}), attempt {}: {e}; {next}",
            job.id,
            job.kind,
            job.attempts
        );
    }
    // Only if it is still ours: past its lease, another copy may be on it.
    let saved = sqlx::query(
        "UPDATE jobs SET locked_by = NULL, locked_until = NULL, last_error = $3, failed = $4,
           attempts = CASE WHEN $5::bigint IS NULL THEN attempts ELSE $6 END,
           run_at = now() + make_interval(secs => COALESCE($5::bigint, 0)::float8),
           finished_at = CASE WHEN $5::bigint IS NULL THEN now() END
         WHERE id = $1 AND locked_by = $2",
    )
    .bind(job.id)
    .bind(me)
    .bind(error.map(|e| e.chars().take(500).collect::<String>()))
    .bind(failed)
    .bind(again)
    .bind(attempts)
    .execute(&db)
    .await;
    if let Err(e) = saved {
        tracing::error!("job {} ({}) not marked: {e}", job.id, job.kind);
    }
}

/// Works through jobs until told to stop, then finishes the ones in hand.
pub async fn worker(state: AppState, mut stop: watch::Receiver<bool>) {
    let me = Uuid::new_v4();
    for (kind, _) in REGULAR {
        let added = sqlx::query(
            "INSERT INTO jobs (kind, dedupe_key) VALUES ($1, 'regular:' || $1)
             ON CONFLICT (dedupe_key) WHERE finished_at IS NULL DO NOTHING",
        )
        .bind(kind)
        .execute(&state.db)
        .await;
        if let Err(e) = added {
            tracing::error!("couldn't schedule {kind}: {e}");
        }
    }
    let slots = Arc::new(Semaphore::new(AT_ONCE as usize));
    while !*stop.borrow() {
        let slot = tokio::select! {
            s = slots.clone().acquire_owned() => s,
            _ = stop.changed() => break,
        };
        let Ok(slot) = slot else { break };
        let wait = match claim(&state.db, me).await {
            Ok(Some(job)) => {
                let state = state.clone();
                let span = tracing::info_span!(
                    "job",
                    otel.name = format!("job: {}", job.kind),
                    kind = job.kind,
                    job = job.id
                );
                tokio::spawn(
                    async move {
                        run(state, me, job).await;
                        drop(slot);
                    }
                    .instrument(span),
                );
                continue;
            }
            Ok(None) => IDLE,
            Err(e) => {
                tracing::error!("couldn't look for jobs: {e}");
                IDLE * 5
            }
        };
        drop(slot);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = stop.changed() => break,
        }
    }
    let _ = slots.acquire_many(AT_ONCE).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_grow_between_attempts() {
        let waits: Vec<i64> = (1..=6).map(backoff).collect();
        assert_eq!(waits, [30, 120, 480, 1920, 1920, 1920]);
    }

    #[test]
    fn a_job_is_abandoned_before_another_copy_may_take_it() {
        assert!(MAX_RUN.as_secs() as i64 + 30 <= LEASE_SECS);
    }
}
