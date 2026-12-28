use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    BadRequest(String),
    #[error("unauthorized")]
    Unauthorized,
    #[error("sign in required")]
    NoSession,
    #[error("{0}")]
    Forbidden(String),
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
    #[error("too many attempts, try again later")]
    TooManyRequests,
    /// More work than the database can take right now.
    #[error("busy")]
    Busy,
    #[error("internal error")]
    Internal(String),
}

pub type AppResult<T> = Result<T, AppError>;

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        match &e {
            sqlx::Error::RowNotFound => AppError::NotFound,
            sqlx::Error::PoolTimedOut => AppError::Busy,
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                AppError::Conflict("already exists".into())
            }
            sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
                AppError::BadRequest("referenced item is invalid or still in use".into())
            }
            // The limits in main.rs: took too long, or waited too long for someone else's change. Or two changes wanted
            // each other's rows, and this one was asked to step back. All may well work a moment later.
            sqlx::Error::Database(db)
                if matches!(
                    db.code().as_deref(),
                    Some("57014" | "55P03" | "40P01" | "40001")
                ) =>
            {
                tracing::warn!("the database gave up: {db}");
                AppError::Busy
            }
            _ => AppError::Internal(e.to_string()),
        }
    }
}

/// Server messages are written for people: start with a capital and end with a full stop.
fn sentence(s: &str) -> String {
    let mut c = s.chars();
    let mut out: String = match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => return String::new(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            AppError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            AppError::NoSession => (StatusCode::UNAUTHORIZED, "unauthorized"),
            AppError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            AppError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            AppError::TooManyRequests => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            AppError::Busy => (StatusCode::SERVICE_UNAVAILABLE, "busy"),
            AppError::Internal(detail) => {
                tracing::error!("internal error: {detail}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal")
            }
        };
        let message = match &self {
            AppError::Internal(_) => "Something went wrong on our side. Please try again in a moment.".to_string(),
            AppError::Busy => "We're very busy right now. Please try again in a moment.".to_string(),
            AppError::NoSession => "Please sign in to continue.".to_string(),
            AppError::Unauthorized => "Those details don't match an account. Check the email and password and try again.".to_string(),
            AppError::TooManyRequests => "Too many failed attempts. For your security, sign-in is paused for 15 minutes. Try again then.".to_string(),
            other => sentence(&other.to_string()),
        };
        (
            status,
            Json(json!({ "error": { "code": code, "message": message } })),
        )
            .into_response()
    }
}
