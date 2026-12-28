//! NW-4: optional price lookup for listed holdings. Prices are informational and fetched on demand.
//! Providers: mfapi.in (Indian mutual funds, no key), CoinGecko (crypto, no key), Alpha Vantage (stocks, needs `MARKET_STOCK_API_KEY`).

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    AppState,
};

fn stock_key() -> Option<String> {
    std::env::var("MARKET_STOCK_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Serialize)]
struct Status {
    mf: bool,
    crypto: bool,
    stock: bool,
}

async fn status(_user: AuthUser) -> Json<Status> {
    Json(Status {
        mf: true,
        crypto: true,
        stock: stock_key().is_some(),
    })
}

#[derive(Serialize, FromRow)]
struct Tracking {
    holding_id: Uuid,
    kind: String,
    symbol: String,
    units: String,
    last_price: Option<String>,
    last_price_currency: Option<String>,
    last_checked: Option<DateTime<Utc>>,
    last_error: Option<String>,
}

const SELECT: &str = "SELECT t.holding_id, t.kind, t.symbol, t.units::text AS units, t.last_price, t.last_price_currency,
        t.last_checked, t.last_error
     FROM holding_tracking t JOIN holdings h ON h.id = t.holding_id
     WHERE h.user_id = $1 AND ($2::uuid IS NULL OR h.id = $2)";

async fn list(State(s): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Tracking>>> {
    Ok(Json(
        sqlx::query_as(SELECT)
            .bind(user.id)
            .bind(None::<Uuid>)
            .fetch_all(&s.db)
            .await?,
    ))
}

#[derive(Deserialize)]
struct SetTracking {
    kind: String,
    symbol: String,
    units: String,
}

async fn set(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(b): Json<SetTracking>,
) -> AppResult<Json<Tracking>> {
    let kind = b.kind.as_str();
    if !["mf", "crypto", "stock"].contains(&kind) {
        return Err(AppError::BadRequest(
            "kind must be mf, crypto or stock".into(),
        ));
    }
    if kind == "stock" && stock_key().is_none() {
        return Err(AppError::BadRequest(
            "Stock prices need a market data key, and this server doesn’t have one yet. Ask the administrator to set MARKET_STOCK_API_KEY.".into(),
        ));
    }
    let symbol = b.symbol.trim();
    if symbol.is_empty()
        || symbol.len() > 40
        || !symbol
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._:".contains(c))
    {
        return Err(AppError::BadRequest(
            "That symbol doesn’t look right. Use the fund code, coin id or ticker exactly as the provider lists it.".into(),
        ));
    }
    let units: f64 = b.units.trim().parse().unwrap_or(0.0);
    if !(units > 0.0 && units < 1e12) || b.units.trim().len() > 30 {
        return Err(AppError::BadRequest(
            "Units must be a positive number, for example 12.5.".into(),
        ));
    }
    let owned: Option<bool> =
        sqlx::query_scalar("SELECT is_liability FROM holdings WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&s.db)
            .await?;
    match owned {
        None => return Err(AppError::NotFound),
        Some(true) => {
            return Err(AppError::BadRequest(
                "Loans and other debts can’t be tracked by price.".into(),
            ))
        }
        _ => {}
    }
    sqlx::query(
        "INSERT INTO holding_tracking (holding_id, kind, symbol, units) VALUES ($1,$2,$3,$4::numeric)
         ON CONFLICT (holding_id) DO UPDATE SET kind = EXCLUDED.kind, symbol = EXCLUDED.symbol, units = EXCLUDED.units,
           last_price = NULL, last_price_currency = NULL, last_checked = NULL, last_error = NULL",
    )
    .bind(id)
    .bind(kind)
    .bind(symbol)
    .bind(b.units.trim())
    .execute(&s.db)
    .await?;
    Ok(Json(
        sqlx::query_as(SELECT)
            .bind(user.id)
            .bind(Some(id))
            .fetch_one(&s.db)
            .await?,
    ))
}

async fn clear(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query(
        "DELETE FROM holding_tracking t USING holdings h WHERE t.holding_id = h.id AND h.id = $1 AND h.user_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .execute(&s.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Returns (price as decimal string, ISO currency of that price).
async fn fetch_price(
    s: &AppState,
    kind: &str,
    symbol: &str,
    holding_currency: &str,
) -> Result<(String, String), String> {
    let service = match kind {
        "mf" => "the fund price service",
        "crypto" => "the crypto price service",
        _ => "the stock price service",
    };
    let get = |url: String| async move {
        let req = s.http.get(url).timeout(std::time::Duration::from_secs(10));
        let r = crate::breaker::send(service, req)
            .await
            .map_err(|_| "The price service didn’t answer. Try again in a bit.".to_string())?;
        if !r.status().is_success() {
            return Err(format!("The price service said no ({}).", r.status()));
        }
        r.json::<serde_json::Value>()
            .await
            .map_err(|_| "The price service sent something unreadable.".to_string())
    };
    let ok_num = |t: &str| -> Option<String> {
        t.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|_| t.to_string())
    };
    match kind {
        "mf" => {
            let v = get(format!("https://api.mfapi.in/mf/{symbol}/latest")).await?;
            v["data"][0]["nav"]
                .as_str()
                .and_then(ok_num)
                .map(|p| (p, "INR".to_string()))
                .ok_or_else(|| "No NAV found for that fund code.".to_string())
        }
        "crypto" => {
            let id = symbol.to_lowercase();
            let v = get(format!(
                "https://api.coingecko.com/api/v3/simple/price?ids={id}&vs_currencies=usd"
            ))
            .await?;
            v[&id]["usd"]
                .as_f64()
                .filter(|p| *p > 0.0)
                .map(|p| (format!("{p}"), "USD".to_string()))
                .ok_or_else(|| {
                    "No price found for that coin id (use CoinGecko ids such as bitcoin)."
                        .to_string()
                })
        }
        _ => {
            let key = stock_key().ok_or("No market data key configured.")?;
            let v = get(format!(
                "https://www.alphavantage.co/query?function=GLOBAL_QUOTE&symbol={symbol}&apikey={key}"
            ))
            .await?;
            v["Global Quote"]["05. price"]
                .as_str()
                .and_then(ok_num)
                .map(|p| (p, holding_currency.to_string()))
                .ok_or_else(|| {
                    "No quote found for that ticker (or the daily limit is used up).".to_string()
                })
        }
    }
}

#[derive(Serialize)]
struct Refreshed {
    refreshed: usize,
    failed: usize,
}

async fn refresh_one(s: &AppState, uid: Uuid, id: Uuid) -> AppResult<Result<(), String>> {
    let row: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT t.kind, t.symbol, t.units::text, h.currency FROM holding_tracking t
         JOIN holdings h ON h.id = t.holding_id WHERE h.id = $1 AND h.user_id = $2",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&s.db)
    .await?;
    let Some((kind, symbol, units, currency)) = row else {
        return Err(AppError::NotFound);
    };
    match fetch_price(s, &kind, &symbol, &currency).await {
        Err(msg) => {
            sqlx::query("UPDATE holding_tracking SET last_error = $2, last_checked = now() WHERE holding_id = $1")
                .bind(id)
                .bind(&msg)
                .execute(&s.db)
                .await?;
            Ok(Err(msg))
        }
        Ok((price, pcur)) => {
            // value in the price's currency, then converted to the holding's currency
            let value: Option<i64> = sqlx::query_scalar(
                "SELECT convert_minor(
                    round($1::numeric * $2::numeric * power(10::numeric, c.minor_digits))::bigint, $3, $4)
                 FROM currencies c WHERE c.code = $3",
            )
            .bind(&units)
            .bind(&price)
            .bind(&pcur)
            .bind(&currency)
            .fetch_optional(&s.db)
            .await?
            .flatten();
            let Some(v) = value.filter(|v| *v >= 0 && *v <= 100_000_000_000_000) else {
                let msg = "Couldn’t convert that price into the holding’s currency.".to_string();
                sqlx::query("UPDATE holding_tracking SET last_error = $2, last_checked = now() WHERE holding_id = $1")
                    .bind(id)
                    .bind(&msg)
                    .execute(&s.db)
                    .await?;
                return Ok(Err(msg));
            };
            let mut tx = s.db.begin().await?;
            sqlx::query(
                "INSERT INTO holding_values (holding_id, as_of, value_minor) VALUES ($1, CURRENT_DATE, $2)
                 ON CONFLICT (holding_id, as_of) DO UPDATE SET value_minor = EXCLUDED.value_minor",
            )
            .bind(id)
            .bind(v)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE holding_tracking SET last_price = $2, last_price_currency = $3, last_checked = now(), last_error = NULL WHERE holding_id = $1")
                .bind(id)
                .bind(&price)
                .bind(&pcur)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(Ok(()))
        }
    }
}

async fn refresh(
    State(s): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Tracking>> {
    if let Err(msg) = refresh_one(&s, user.id, id).await? {
        return Err(AppError::BadRequest(msg));
    }
    Ok(Json(
        sqlx::query_as(SELECT)
            .bind(user.id)
            .bind(Some(id))
            .fetch_one(&s.db)
            .await?,
    ))
}

async fn refresh_all(State(s): State<AppState>, user: AuthUser) -> AppResult<Json<Refreshed>> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT h.id FROM holding_tracking t JOIN holdings h ON h.id = t.holding_id
         WHERE h.user_id = $1 AND NOT h.archived LIMIT 50",
    )
    .bind(user.id)
    .fetch_all(&s.db)
    .await?;
    let (mut ok, mut bad) = (0, 0);
    for id in ids {
        match refresh_one(&s, user.id, id).await? {
            Ok(()) => ok += 1,
            Err(_) => bad += 1,
        }
    }
    Ok(Json(Refreshed {
        refreshed: ok,
        failed: bad,
    }))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/market/status", get(status))
        .route("/holdings/tracking", get(list))
        .route("/holdings/refresh-prices", post(refresh_all))
        .route(
            "/holdings/{id}/tracking",
            axum::routing::put(set).delete(clear),
        )
        .route("/holdings/{id}/refresh-price", post(refresh))
}
