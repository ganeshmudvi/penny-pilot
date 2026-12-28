//! Changes that can safely be sent twice. When a connection drops, the sender can't tell whether a change was made. With
//! an `Idempotency-Key` header (any text of their choosing, new for each change) they can just send it again: if it was
//! made the first time they get that answer back, marked `Idempotency-Replayed`, and nothing happens twice.
//!
//! Only successes are kept, for a day. After an error nothing was changed, so the key can be used again.

use std::time::Duration;

use axum::{
    body::{to_bytes, Body},
    extract::{FromRequestParts, Request, State},
    http::{header, HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use sha2::{Digest, Sha256};
use tracing::Instrument;
use uuid::Uuid;

use crate::{auth::AuthUser, error::AppError, AppState};

const REPLAYED: HeaderName = HeaderName::from_static("idempotency-replayed");
/// The largest thing anyone may send (a statement); each route's own limit still applies.
const MAX_REQUEST: usize = 45 * 1024 * 1024;
const MAX_ANSWER: usize = 1024 * 1024;
/// How long to wait for the first one to finish before saying it hasn't.
const WAIT: Duration = Duration::from_secs(10);

/// Answers here can hold passwords, recovery codes and tokens, which mustn't be kept; or nothing is changed, so there is
/// nothing to protect.
fn left_out(path: &str) -> bool {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    [
        "/auth/",
        "/admin/",
        "/me/2fa/",
        "/me/password",
        "/me/account",
        "/imports/preview",
        "/reports/custom/",
        "/forecast/what-if",
    ]
    .iter()
    .any(|x| p.starts_with(x))
}

fn fingerprint(method: &Method, path: &str, body: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(format!("{method} {path}\n"));
    h.update(body);
    hex::encode(h.finalize())
}

enum Claim {
    /// Nobody has used this key: go ahead.
    Ours,
    Done(StatusCode, Option<Vec<u8>>),
    Running,
    Mismatch,
}

async fn claim(state: &AppState, user: Uuid, key: &str, print: &str) -> Result<Claim, sqlx::Error> {
    // Also takes over a key whose request died along with its copy of the API.
    let ours = sqlx::query(
        "INSERT INTO idempotency_keys AS k (user_id, key, fingerprint) VALUES ($1,$2,$3)
         ON CONFLICT (user_id, key) DO UPDATE SET fingerprint = EXCLUDED.fingerprint, started_at = now(), status = NULL, body = NULL
         WHERE k.started_at < now() - CASE WHEN k.status IS NULL THEN interval '4 minutes' ELSE interval '1 day' END",
    )
    .bind(user)
    .bind(key)
    .bind(print)
    .execute(&state.db)
    .await?
    .rows_affected()
        == 1;
    if ours {
        return Ok(Claim::Ours);
    }
    let row: Option<(String, Option<i16>, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT fingerprint, status, body FROM idempotency_keys WHERE user_id = $1 AND key = $2",
    )
    .bind(user)
    .bind(key)
    .fetch_optional(&state.db)
    .await?;
    Ok(match row {
        Some((p, _, _)) if p != print => Claim::Mismatch,
        Some((_, Some(s), body)) => Claim::Done(
            StatusCode::from_u16(s as u16).unwrap_or(StatusCode::OK),
            body,
        ),
        // Still going, or it failed just now and the next look will claim it.
        _ => Claim::Running,
    })
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

fn json(status: StatusCode, body: Vec<u8>) -> Response {
    let mut res = Response::new(Body::from(body.clone()));
    *res.status_mut() = status;
    if !body.is_empty() {
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }
    res
}

pub async fn layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let read = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let Some(key) = req.headers().get("idempotency-key").cloned() else {
        return next.run(req).await;
    };
    if read || left_out(req.uri().path()) {
        return next.run(req).await;
    }
    let key = match key.to_str() {
        Ok(k) if !k.is_empty() && k.len() <= 100 => k.to_string(),
        _ => {
            return AppError::BadRequest(
                "The Idempotency-Key header must be 1 to 100 plain characters.".into(),
            )
            .into_response()
        }
    };
    let (mut parts, body) = req.into_parts();
    // Signed out: the handler gives its usual answer.
    let Ok(user) = AuthUser::from_request_parts(&mut parts, &state).await else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    let Ok(body) = to_bytes(body, MAX_REQUEST).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or_default();
    let print = fingerprint(&parts.method, path, &body);

    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match claim(&state, user.id, &key, &print).await {
            Ok(Claim::Ours) => break,
            Ok(Claim::Done(status, Some(body))) => {
                let mut res = json(status, body);
                res.headers_mut()
                    .insert(REPLAYED, HeaderValue::from_static("true"));
                return res;
            }
            Ok(Claim::Done(_, None)) => {
                return refuse(
                    StatusCode::CONFLICT,
                    "already_done",
                    "That was already saved. Refresh to see it.",
                )
            }
            Ok(Claim::Mismatch) => {
                return refuse(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "idempotency_mismatch",
                    "This was already saved, before your latest edits. Close this and open the saved entry to change it.",
                )
            }
            Ok(Claim::Running) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Ok(Claim::Running) => {
                return refuse(
                    StatusCode::CONFLICT,
                    "in_progress",
                    "Your last try is still being saved. Give it a moment, then refresh.",
                )
            }
            Err(e) => return AppError::from(e).into_response(),
        }
    }

    let req = Request::from_parts(parts, Body::from(body));
    // In its own task, so that it is finished and noted down even when the sender has hung up.
    let task = tokio::spawn(
        async move {
            let res = tokio::spawn(next.run(req).in_current_span())
                .await
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            if !res.status().is_success() {
                let freed =
                    sqlx::query("DELETE FROM idempotency_keys WHERE user_id = $1 AND key = $2")
                        .bind(user.id)
                        .bind(&key)
                        .execute(&state.db)
                        .await;
                if let Err(e) = freed {
                    tracing::error!("idempotency key not freed: {e}");
                }
                return res;
            }
            let (parts, body) = res.into_parts();
            let Ok(bytes) = to_bytes(body, usize::MAX).await else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            let plain = parts
                .headers
                .get(header::CONTENT_TYPE)
                .is_none_or(|v| v.as_bytes().starts_with(b"application/json"));
            let saved = sqlx::query(
            "UPDATE idempotency_keys SET status = $3, body = $4 WHERE user_id = $1 AND key = $2",
        )
        .bind(user.id)
        .bind(&key)
        .bind(parts.status.as_u16() as i16)
        .bind((plain && bytes.len() <= MAX_ANSWER).then_some(&bytes[..]))
        .execute(&state.db)
        .await;
            if let Err(e) = saved {
                tracing::error!("idempotent answer not saved: {e}");
            }
            Response::from_parts(parts, Body::from(bytes))
        }
        .in_current_span(),
    );
    task.await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_never_kept() {
        for p in [
            "/api/v1/auth/token",
            "/me/2fa/enable",
            "/admin/users",
            "/admin/users/1/reset-password",
            "/me/password",
        ] {
            assert!(left_out(p), "{p}");
        }
        for p in [
            "/api/v1/transactions",
            "/imports/1/commit",
            "/me/base-currency",
            "/goals/1/contributions",
        ] {
            assert!(!left_out(p), "{p}");
        }
    }

    #[test]
    fn anything_different_is_a_different_request() {
        let base = fingerprint(&Method::POST, "/goals", b"{}");
        assert_eq!(base, fingerprint(&Method::POST, "/goals", b"{}"));
        assert_ne!(base, fingerprint(&Method::PUT, "/goals", b"{}"));
        assert_ne!(base, fingerprint(&Method::POST, "/goals?a=1", b"{}"));
        assert_ne!(base, fingerprint(&Method::POST, "/goals", b"{ }"));
    }
}
