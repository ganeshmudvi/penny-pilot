//! Exchange rates (Frankfurter, USD base), the daily refresh, and base-currency changes.

use std::time::Duration;

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    AppState,
};

const DEFAULT_API: &str = "https://api.frankfurter.dev/v2";
const REFRESH_AFTER_HOURS: i64 = 23;

#[derive(Deserialize)]
struct RateRow {
    date: NaiveDate,
    quote: String,
    rate: f64,
}

#[derive(Deserialize)]
struct CurrencyRow {
    iso_code: String,
    name: String,
    symbol: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

fn minor_digits(code: &str) -> i16 {
    match code {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" | "XAF" | "XOF" | "XPF" | "PYG" | "RWF"
        | "GNF" | "KMF" | "DJF" | "BIF" | "VUV" => 0,
        "BHD" | "KWD" | "OMR" | "JOD" | "TND" | "IQD" | "LYD" => 3,
        _ => 2,
    }
}

/// Downloads all fiat rates (base USD) and stores them. Crypto tickers are ignored.
pub async fn refresh_rates(pool: &PgPool, http: &reqwest::Client) -> AppResult<usize> {
    let api = std::env::var("FX_API_URL").unwrap_or_else(|_| DEFAULT_API.to_string());
    let internal = |e: reqwest::Error| AppError::Internal(format!("fx fetch: {e}"));

    let currencies: Vec<CurrencyRow> = http
        .get(format!("{api}/currencies"))
        .send()
        .await
        .map_err(internal)?
        .error_for_status()
        .map_err(internal)?
        .json()
        .await
        .map_err(internal)?;
    let rates: Vec<RateRow> = http
        .get(format!("{api}/rates?base=USD"))
        .send()
        .await
        .map_err(internal)?
        .error_for_status()
        .map_err(internal)?
        .json()
        .await
        .map_err(internal)?;

    let fiat: std::collections::HashMap<&str, &CurrencyRow> = currencies
        .iter()
        .filter(|c| {
            c.kind == "currency"
                && c.iso_code.len() == 3
                && c.iso_code.chars().all(|ch| ch.is_ascii_uppercase())
        })
        .map(|c| (c.iso_code.as_str(), c))
        .collect();

    let mut tx = pool.begin().await?;
    let mut stored = 0;
    for r in &rates {
        let Some(c) = fiat.get(r.quote.as_str()) else {
            continue;
        };
        if !r.rate.is_finite() || r.rate <= 0.0 {
            continue;
        }
        sqlx::query(
            "INSERT INTO currencies (code, name, symbol, minor_digits) VALUES ($1,$2,$3,$4)
             ON CONFLICT (code) DO UPDATE SET name = EXCLUDED.name, symbol = COALESCE(EXCLUDED.symbol, currencies.symbol)",
        )
        .bind(&c.iso_code)
        .bind(&c.name)
        .bind(&c.symbol)
        .bind(minor_digits(&c.iso_code))
        .execute(&mut *tx)
        .await?;
        // Bind the rate as text so it lands in NUMERIC without going through a float column.
        sqlx::query(
            "INSERT INTO exchange_rates (quote, rate, as_of, fetched_at) VALUES ($1, $2::numeric, $3, now())
             ON CONFLICT (quote) DO UPDATE SET rate = EXCLUDED.rate, as_of = EXCLUDED.as_of, fetched_at = now()",
        )
        .bind(&r.quote)
        .bind(r.rate.to_string())
        .bind(r.date)
        .execute(&mut *tx)
        .await?;
        stored += 1;
    }
    if stored < 10 {
        // A partial or malformed response must not replace good data.
        return Err(AppError::Internal(format!(
            "fx refresh returned only {stored} rates; keeping existing"
        )));
    }
    // USD is the base: always exactly 1.
    sqlx::query(
        "INSERT INTO exchange_rates (quote, rate, as_of, fetched_at) VALUES ('USD', 1, CURRENT_DATE, now())
         ON CONFLICT (quote) DO UPDATE SET rate = 1, fetched_at = now()",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(stored)
}

/// Converts many amounts into `base` in one query, in order. None where no rate is stored for the currency.
pub async fn convert_all(
    pool: &PgPool,
    base: &str,
    amounts: impl Iterator<Item = (i64, String)>,
) -> Result<Vec<Option<i64>>, sqlx::Error> {
    let (minor, currency): (Vec<i64>, Vec<String>) = amounts.unzip();
    if minor.is_empty() {
        return Ok(vec![]);
    }
    sqlx::query_scalar(
        "SELECT convert_minor(x.minor, x.currency, $3)
         FROM unnest($1::bigint[], $2::text[]) WITH ORDINALITY AS x(minor, currency, n) ORDER BY x.n",
    )
    .bind(minor)
    .bind(currency)
    .bind(base)
    .fetch_all(pool)
    .await
}

/// Refreshes when rates are older than a day (or only the built-in USD row exists).
pub async fn refresh_if_stale(pool: &PgPool, http: &reqwest::Client) -> AppResult<Option<usize>> {
    let fresh: bool = sqlx::query_scalar(
        "SELECT COALESCE(count(*) > 1 AND max(fetched_at) > now() - make_interval(hours => $1::int), false) FROM exchange_rates",
    )
    .bind(REFRESH_AFTER_HOURS as i32)
    .fetch_one(pool)
    .await?;
    if fresh {
        return Ok(None);
    }
    refresh_rates(pool, http).await.map(Some)
}

/// Background loop: check hourly, refresh once a day; retry sooner after a failure.
pub fn spawn_refresher(
    pool: PgPool,
    http: reqwest::Client,
    cache: Option<std::sync::Arc<crate::cache::Cache>>,
) {
    tokio::spawn(async move {
        loop {
            let wait = match refresh_if_stale(&pool, &http).await {
                Ok(Some(n)) => {
                    tracing::info!("refreshed {n} exchange rates");
                    if let Some(c) = &cache {
                        c.renew_all().await;
                    }
                    Duration::from_secs(3600)
                }
                Ok(None) => Duration::from_secs(3600),
                Err(e) => {
                    tracing::warn!("exchange rate refresh failed: {e}");
                    Duration::from_secs(900)
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

// ---------- API ----------

#[derive(Serialize, FromRow)]
struct CurrencyInfo {
    code: String,
    name: String,
    symbol: Option<String>,
    minor_digits: i16,
}

#[derive(Serialize)]
struct CurrenciesResp {
    items: Vec<CurrencyInfo>,
    rates_as_of: Option<NaiveDate>,
    fetched_at: Option<chrono::DateTime<chrono::Utc>>,
}

async fn list_currencies(
    State(state): State<AppState>,
    _user: AuthUser,
) -> AppResult<Json<CurrenciesResp>> {
    // Only currencies we can actually convert to/from.
    let items = sqlx::query_as::<_, CurrencyInfo>(
        "SELECT c.code, c.name, c.symbol, c.minor_digits FROM currencies c
         JOIN exchange_rates r ON r.quote = c.code ORDER BY c.code",
    )
    .fetch_all(&state.db)
    .await?;
    let (rates_as_of, fetched_at): (Option<NaiveDate>, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT max(as_of), max(fetched_at) FROM exchange_rates")
            .fetch_one(&state.db)
            .await?;
    Ok(Json(CurrenciesResp {
        items,
        rates_as_of,
        fetched_at,
    }))
}

#[derive(Deserialize)]
struct PreviewReq {
    currency: String,
}

#[derive(Serialize, FromRow)]
struct AccountPreview {
    id: Uuid,
    name: String,
    currency: String,
    balance_minor: i64,
    converted_balance_minor: Option<i64>,
    relabeled_balance_minor: Option<i64>,
    /// How many target-currency units one unit of this account's currency buys.
    rate: Option<f64>,
    rate_as_of: Option<NaiveDate>,
}

#[derive(Serialize)]
struct Preview {
    from: String,
    to: String,
    /// How many `to` one `from` buys (None if no rate is available).
    rate: Option<f64>,
    rate_as_of: Option<NaiveDate>,
    accounts: Vec<AccountPreview>,
    transactions: i64,
    recurring_rules: i64,
    budgets: i64,
}

fn norm(c: &str) -> AppResult<String> {
    let c = c.trim().to_uppercase();
    if c.len() != 3 || !c.chars().all(|ch| ch.is_ascii_uppercase()) {
        return Err(AppError::BadRequest(
            "currency must be a 3-letter code".into(),
        ));
    }
    Ok(c)
}

async fn preview(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<PreviewReq>,
) -> AppResult<Json<Preview>> {
    let to = norm(&req.currency)?;
    let from: String = sqlx::query_scalar("SELECT base_currency FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    let known: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM exchange_rates WHERE quote = $1)")
            .bind(&to)
            .fetch_one(&state.db)
            .await?;
    if !known {
        return Err(AppError::BadRequest(format!(
            "{to} is not a supported currency"
        )));
    }

    let rate: Option<(f64, NaiveDate)> = sqlx::query_as(
        "SELECT (rt.rate / rf.rate)::float8, GREATEST(rf.as_of, rt.as_of)
         FROM exchange_rates rf, exchange_rates rt WHERE rf.quote = $1 AND rt.quote = $2",
    )
    .bind(&from)
    .bind(&to)
    .fetch_optional(&state.db)
    .await?;

    // Mirrors `apply` exactly: opening balance and every transaction are converted individually and then
    // summed, so the preview matches the real result to the last minor unit.
    let signed = crate::accounts::SIGNED_AMOUNT;
    let accounts = sqlx::query_as::<_, AccountPreview>(&format!(
        "SELECT a.id, a.name, a.currency,
            a.opening_balance_minor + COALESCE(SUM({signed}), 0)::bigint AS balance_minor,
            convert_minor(a.opening_balance_minor, a.currency, $2)
                + COALESCE(SUM(convert_minor({signed}, t.currency, $2)), 0)::bigint AS converted_balance_minor,
            relabel_minor(a.opening_balance_minor, a.currency, $2)
                + COALESCE(SUM(relabel_minor({signed}, t.currency, $2)), 0)::bigint AS relabeled_balance_minor,
            (SELECT (rt.rate / rf.rate)::float8 FROM exchange_rates rf, exchange_rates rt
              WHERE rf.quote = a.currency AND rt.quote = $2) AS rate,
            (SELECT GREATEST(rf.as_of, rt.as_of) FROM exchange_rates rf, exchange_rates rt
              WHERE rf.quote = a.currency AND rt.quote = $2) AS rate_as_of
         FROM accounts a LEFT JOIN transactions t ON t.account_id = a.id AND t.deleted_at IS NULL
         WHERE a.user_id = $1 AND a.currency <> $2 AND NOT a.archived
         GROUP BY a.id ORDER BY a.created_at"
    ))
    .bind(user.id)
    .bind(&to)
    .fetch_all(&state.db)
    .await?;

    let (transactions, recurring_rules, budgets): (i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM transactions WHERE user_id = $1 AND currency <> $2 AND deleted_at IS NULL),
            (SELECT count(*) FROM recurring_rules r JOIN accounts a ON a.id = r.account_id WHERE r.user_id = $1 AND a.currency <> $2),
            (SELECT count(*) FROM budgets WHERE user_id = $1)",
    )
    .bind(user.id)
    .bind(&to)
    .fetch_one(&state.db)
    .await?;

    Ok(Json(Preview {
        from,
        to,
        rate: rate.map(|r| r.0),
        rate_as_of: rate.map(|r| r.1),
        accounts,
        transactions,
        recurring_rules,
        budgets,
    }))
}

#[derive(Deserialize)]
struct ApplyReq {
    currency: String,
    /// keep: only change the default/reporting currency. convert: apply today's rate to existing data.
    /// relabel: change the currency label only, keeping the numbers.
    mode: String,
}

#[derive(Serialize)]
struct ApplyResp {
    base_currency: String,
    accounts_changed: i32,
    transactions_changed: i32,
}

async fn apply(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<ApplyReq>,
) -> AppResult<Json<ApplyResp>> {
    let to = norm(&req.currency)?;
    if !["keep", "convert", "relabel"].contains(&req.mode.as_str()) {
        return Err(AppError::BadRequest(
            "mode must be keep, convert or relabel".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    // Serialise concurrent changes for this user.
    let from: String =
        sqlx::query_scalar("SELECT base_currency FROM users WHERE id = $1 FOR UPDATE")
            .bind(user.id)
            .fetch_one(&mut *tx)
            .await?;
    // Accounts that don't match the target. Normally empty when base == target, but a base currency
    // changed earlier (with "keep") can leave accounts in another currency: converting those is valid.
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT currency FROM accounts WHERE user_id = $1 AND currency <> $2",
    )
    .bind(user.id)
    .bind(&to)
    .fetch_all(&mut *tx)
    .await?;
    if from == to && sources.is_empty() {
        return Err(AppError::BadRequest(
            "that is already your base currency".into(),
        ));
    }
    if from == to && req.mode == "keep" {
        return Err(AppError::BadRequest(
            "choose convert or relabel to bring your accounts into this currency".into(),
        ));
    }

    // Every currency involved must be known; rates are needed for anything that converts.
    let mut involved: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT currency FROM accounts WHERE user_id = $1")
            .bind(user.id)
            .fetch_all(&mut *tx)
            .await?;
    involved.push(from.clone());
    involved.push(to.clone());
    for c in &involved {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM currencies c JOIN exchange_rates r ON r.quote = c.code WHERE c.code = $1)",
        )
        .bind(c)
        .fetch_one(&mut *tx)
        .await?;
        if !ok {
            return Err(AppError::BadRequest(format!(
                "no exchange rate available for {c}; try again later"
            )));
        }
    }

    // Budgets follow the base currency (converted, or relabeled in relabel mode).
    let budget_fn = if req.mode == "relabel" {
        "relabel_minor"
    } else {
        "convert_minor"
    };
    let acct_fn = if req.mode == "convert" {
        "convert_minor"
    } else {
        "relabel_minor"
    };

    let mut accounts_changed = 0;
    let mut transactions_changed = 0;
    if req.mode != "keep" {
        // Rules and pending overrides are priced in their account's (old) currency: update before accounts.
        sqlx::query(&format!(
            "UPDATE recurring_rules r SET amount_minor = GREATEST(1, {acct_fn}(r.amount_minor, a.currency, $2))
             FROM accounts a WHERE a.id = r.account_id AND r.user_id = $1 AND a.currency <> $2"
        ))
        .bind(user.id)
        .bind(&to)
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!(
            "UPDATE recurring_occurrences o SET amount_override = GREATEST(1, {acct_fn}(o.amount_override, a.currency, $2))
             FROM recurring_rules r JOIN accounts a ON a.id = r.account_id
             WHERE o.rule_id = r.id AND o.user_id = $1 AND o.amount_override IS NOT NULL AND a.currency <> $2"
        ))
        .bind(user.id)
        .bind(&to)
        .execute(&mut *tx)
        .await?;
        transactions_changed = sqlx::query(&format!(
            "UPDATE transactions SET amount_minor = GREATEST(1, {acct_fn}(amount_minor, currency, $2)),
                currency = $2, updated_at = now()
             WHERE user_id = $1 AND currency <> $2"
        ))
        .bind(user.id)
        .bind(&to)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i32;
        // Same transaction => same now(): these are exactly the rows we just changed.
        sqlx::query(
            "INSERT INTO transaction_history (transaction_id, user_id, action, snapshot)
             SELECT id, user_id, 'currency_change', to_jsonb(t) FROM transactions t
             WHERE user_id = $1 AND updated_at = now() AND currency = $2",
        )
        .bind(user.id)
        .bind(&to)
        .execute(&mut *tx)
        .await?;
        sqlx::query("SELECT rebalance_splits($1)")
            .bind(user.id)
            .execute(&mut *tx)
            .await?;
        accounts_changed = sqlx::query(&format!(
            "UPDATE accounts SET opening_balance_minor = {acct_fn}(opening_balance_minor, currency, $2),
                credit_limit_minor = {acct_fn}(credit_limit_minor, currency, $2), currency = $2
             WHERE user_id = $1 AND currency <> $2"
        ))
        .bind(user.id)
        .bind(&to)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i32;
    }
    // Budgets live in the base currency, so they move from the old base to the new one. When the base
    // isn't changing (only account currencies are being fixed) they are already in it: leave them alone.
    if from != to {
        sqlx::query(&format!(
            "UPDATE budgets SET amount_minor = GREATEST(1, {budget_fn}(amount_minor, $2, $3)) WHERE user_id = $1"
        ))
        .bind(user.id)
        .bind(&from)
        .bind(&to)
        .execute(&mut *tx)
        .await?;
        // Envelope moves are base-currency amounts too (and can be negative: money taken back out).
        sqlx::query(&format!(
            "UPDATE envelope_moves m SET amount_minor = sign(m.amount_minor) * GREATEST(1, {budget_fn}(abs(m.amount_minor), $2, $3))
             FROM envelopes e WHERE e.id = m.envelope_id AND e.user_id = $1"
        ))
        .bind(user.id)
        .bind(&from)
        .bind(&to)
        .execute(&mut *tx)
        .await?;
    }
    if req.mode == "relabel" && from != to {
        crate::accounts::relabel_goals(&mut tx, user.id, &from, &to, None).await?;
    }
    sqlx::query("UPDATE users SET base_currency = $2 WHERE id = $1")
        .bind(user.id)
        .bind(&to)
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "INSERT INTO currency_changes (user_id, from_currency, to_currency, mode, rate, rate_as_of, accounts_changed, transactions_changed)
         SELECT $1, $2, $3, $4, rt.rate / rf.rate, GREATEST(rf.as_of, rt.as_of), $5, $6
         FROM exchange_rates rf, exchange_rates rt WHERE rf.quote = $2 AND rt.quote = $3",
    )
    .bind(user.id)
    .bind(&from)
    .bind(&to)
    .bind(&req.mode)
    .bind(accounts_changed)
    .bind(transactions_changed)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(ApplyResp {
        base_currency: to,
        accounts_changed,
        transactions_changed,
    }))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/fx/currencies", get(list_currencies))
        .route("/me/base-currency/preview", post(preview))
        .route("/me/base-currency", post(apply))
}
