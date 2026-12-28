//! Monthly summary report (DSH-6): shown in the app, and emailed after each month ends.

use axum::{
    extract::{Query, State},
    routing::get,
    Json, Router,
};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    AppState,
};

#[derive(Serialize, FromRow)]
pub struct CategoryLine {
    pub category_id: Option<Uuid>,
    pub name: String,
    pub total_minor: i64,
    pub previous_minor: i64,
}

#[derive(Serialize, FromRow)]
pub struct Largest {
    pub id: Uuid,
    pub payee: Option<String>,
    pub category_name: Option<String>,
    pub occurred_on: NaiveDate,
    pub amount_minor: i64,
}

#[derive(Serialize)]
pub struct Summary {
    pub month: String,
    pub base_currency: String,
    pub income_minor: i64,
    pub expense_minor: i64,
    pub net_minor: i64,
    /// Share of income kept, as a whole percent (None when there was no income).
    pub savings_rate_pct: Option<i64>,
    pub previous_income_minor: i64,
    pub previous_expense_minor: i64,
    pub transactions: i64,
    pub top_categories: Vec<CategoryLine>,
    pub largest_expenses: Vec<Largest>,
    pub budgets_total: i64,
    pub budgets_over: i64,
    pub subscription_monthly_minor: i64,
    /// Decimal places of the base currency (from the currencies table); used for formatting only.
    #[serde(skip)]
    pub minor_digits: u32,
}

fn month_range(first: NaiveDate) -> (NaiveDate, NaiveDate) {
    let next = if first.month() == 12 {
        NaiveDate::from_ymd_opt(first.year() + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(first.year(), first.month() + 1, 1)
    }
    .expect("valid date");
    (first, next.pred_opt().expect("valid date"))
}

pub async fn build(state: &AppState, user_id: Uuid, first: NaiveDate) -> AppResult<Summary> {
    let (base, digits): (String, i16) = sqlx::query_as(
        "SELECT u.base_currency, COALESCE(c.minor_digits, 2)::smallint FROM users u LEFT JOIN currencies c ON c.code = u.base_currency WHERE u.id = $1",
    )
    .bind(user_id)
    .fetch_one(&state.db)
    .await?;
    let (from, to) = month_range(first);
    let prev_first = (first - chrono::Duration::days(1))
        .with_day(1)
        .expect("valid date");
    let (pfrom, pto) = month_range(prev_first);

    let totals = |f: NaiveDate, t: NaiveDate| {
        let db = state.db.clone();
        let base = base.clone();
        async move {
            sqlx::query_as::<_, (i64, i64, i64)>(
                "SELECT COALESCE(SUM(convert_minor(amount_minor, currency, $4)) FILTER (WHERE kind = 'income'), 0)::bigint,
                        COALESCE(SUM(convert_minor(amount_minor, currency, $4)) FILTER (WHERE kind = 'expense'), 0)::bigint,
                        count(*)::bigint
                 FROM txn_flow WHERE user_id = $1 AND deleted_at IS NULL AND kind IN ('income','expense')
                   AND occurred_on BETWEEN $2 AND $3",
            )
            .bind(user_id)
            .bind(f)
            .bind(t)
            .bind(base)
            .fetch_one(&db)
            .await
        }
    };
    let (income, expense, count) = totals(from, to).await?;
    let (p_income, p_expense, _) = totals(pfrom, pto).await?;

    let top_categories = sqlx::query_as::<_, CategoryLine>(
        "SELECT COALESCE(p.id, c.id) AS category_id, COALESCE(p.name, c.name, 'Uncategorized') AS name,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $4)) FILTER (WHERE t.occurred_on BETWEEN $2 AND $3), 0)::bigint AS total_minor,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $4)) FILTER (WHERE t.occurred_on BETWEEN $5 AND $6), 0)::bigint AS previous_minor
         FROM txn_cat t LEFT JOIN categories c ON c.id = t.category_id LEFT JOIN categories p ON p.id = c.parent_id
         WHERE t.user_id = $1 AND t.kind = 'expense' AND t.deleted_at IS NULL
           AND (t.occurred_on BETWEEN $2 AND $3 OR t.occurred_on BETWEEN $5 AND $6)
         GROUP BY 1, 2 HAVING SUM(t.amount_minor) FILTER (WHERE t.occurred_on BETWEEN $2 AND $3) > 0
         ORDER BY total_minor DESC LIMIT 5",
    )
    .bind(user_id)
    .bind(from)
    .bind(to)
    .bind(&base)
    .bind(pfrom)
    .bind(pto)
    .fetch_all(&state.db)
    .await?;

    let largest_expenses = sqlx::query_as::<_, Largest>(
        "SELECT t.id, t.payee, c.name AS category_name, t.occurred_on,
                convert_minor(t.amount_minor, t.currency, $4)::bigint AS amount_minor
         FROM transactions t LEFT JOIN categories c ON c.id = t.category_id
         WHERE t.user_id = $1 AND t.kind = 'expense' AND t.deleted_at IS NULL AND t.occurred_on BETWEEN $2 AND $3
           AND convert_minor(t.amount_minor, t.currency, $4) IS NOT NULL
         ORDER BY 5 DESC LIMIT 3",
    )
    .bind(user_id)
    .bind(from)
    .bind(to)
    .bind(&base)
    .fetch_all(&state.db)
    .await?;

    // Monthly budgets, measured for this month.
    let budgets: Vec<_> = crate::budgets::statuses(&state.db, user_id, to)
        .await?
        .into_iter()
        .filter(|b| b.period == "monthly")
        .collect();
    let budgets_over = budgets
        .iter()
        .filter(|b| b.spent_minor > b.amount_minor + b.carried_minor)
        .count() as i64;

    let subs = crate::reports::subscription_monthly_total(state, user_id).await?;

    Ok(Summary {
        month: first.format("%Y-%m").to_string(),
        base_currency: base,
        income_minor: income,
        expense_minor: expense,
        net_minor: income - expense,
        savings_rate_pct: (income > 0)
            .then(|| ((income - expense) as i128 * 100 / income as i128).min(100) as i64),
        previous_income_minor: p_income,
        previous_expense_minor: p_expense,
        transactions: count,
        top_categories,
        largest_expenses,
        budgets_total: budgets.len() as i64,
        budgets_over,
        subscription_monthly_minor: subs,
        minor_digits: digits.clamp(0, 6) as u32,
    })
}

#[derive(Deserialize)]
struct Q {
    month: Option<String>,
}

async fn get_summary(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<Q>,
) -> AppResult<Json<Summary>> {
    let first = match q.month {
        Some(m) => NaiveDate::parse_from_str(&format!("{m}-01"), "%Y-%m-%d")
            .ok()
            .filter(|d| (1970..=2100).contains(&d.year()))
            .ok_or_else(|| AppError::BadRequest("month must be YYYY-MM".into()))?,
        None => crate::insights::today_for(&state, user.id)
            .await?
            .0
            .with_day(1)
            .expect("valid date"),
    };
    Ok(Json(build(&state, user.id, first).await?))
}

fn money(minor: i64, cur: &str, digits: u32) -> String {
    let div = 10i64.pow(digits);
    let (whole, frac) = (
        minor.unsigned_abs() as i128 / div as i128,
        minor.unsigned_abs() as i128 % div as i128,
    );
    let mut w = whole.to_string();
    let mut i = w.len() as i32 - 3;
    while i > 0 {
        w.insert(i as usize, ',');
        i -= 3;
    }
    let sign = if minor < 0 { "-" } else { "" };
    if digits == 0 {
        format!("{sign}{w} {cur}")
    } else {
        format!("{sign}{w}.{frac:0width$} {cur}", width = digits as usize)
    }
}

/// The plain-text email for a finished month.
pub fn email_body(name: &str, s: &Summary, base_url: &str) -> String {
    let cur = &s.base_currency;
    let d = s.minor_digits;
    let mut out = format!(
        "Hi {name},\n\nHere's how {} went.\n\n  Income    {}\n  Spent     {}\n  Left over {}\n",
        s.month,
        money(s.income_minor, cur, d),
        money(s.expense_minor, cur, d),
        money(s.net_minor, cur, d)
    );
    if let Some(r) = s.savings_rate_pct {
        out.push_str(&format!("  You kept {r}% of what came in.\n"));
    }
    if s.previous_expense_minor > 0 {
        let delta = s.expense_minor - s.previous_expense_minor;
        let pct = delta as i128 * 100 / s.previous_expense_minor as i128;
        out.push_str(&format!(
            "\nSpending was {} {}% ({}) compared with the month before.\n",
            if delta >= 0 { "up" } else { "down" },
            pct.abs(),
            money(delta.abs(), cur, d)
        ));
    }
    if !s.top_categories.is_empty() {
        out.push_str("\nWhere it went:\n");
        for c in &s.top_categories {
            out.push_str(&format!(
                "  • {}: {}\n",
                c.name,
                money(c.total_minor, cur, d)
            ));
        }
    }
    if s.budgets_total > 0 {
        out.push_str(&format!(
            "\nBudgets: {} of {} went over.\n",
            s.budgets_over, s.budgets_total
        ));
    }
    out.push_str(&format!("\nOpen the full report: {base_url}/summary?month={}\n\nTurn these emails off in Settings.\n", s.month));
    out
}

/// Sends last month's summary once to everyone with a confirmed address who hasn't opted out.
pub async fn send_monthly_emails(state: &AppState) -> AppResult<()> {
    let Some(mail) = state.config.mail.clone() else {
        return Ok(());
    };
    let users: Vec<(Uuid, String, String, NaiveDate)> = sqlx::query_as(
        "SELECT id, email, display_name, (now() AT TIME ZONE timezone)::date FROM users
         WHERE email_verified AND email_notifications AND disabled_at IS NULL",
    )
    .fetch_all(&state.db)
    .await?;
    let base = state.config.public_url.trim_end_matches('/').to_string();
    for (id, email, name, today) in users {
        // One person's trouble never stops the others.
        if let Err(e) = send_one(state, &mail, &base, id, &email, &name, today).await {
            tracing::error!("monthly summary for one user failed: {e:?}");
        }
    }
    Ok(())
}

/// A month's email is attempted at most this many times per person.
const MAX_ATTEMPTS: i32 = 3;

async fn send_one(
    state: &AppState,
    mail: &crate::mailer::MailConfig,
    base: &str,
    id: Uuid,
    email: &str,
    name: &str,
    today: NaiveDate,
) -> AppResult<()> {
    let Some(prev) = today
        .with_day(1)
        .and_then(|d| d.pred_opt())
        .and_then(|d| d.with_day(1))
    else {
        return Ok(());
    };
    let key = prev.format("%Y-%m").to_string();
    let attempts: i32 = sqlx::query_scalar(
        "SELECT COALESCE((SELECT attempts FROM summary_failures WHERE user_id = $1 AND month = $2), 0)",
    )
    .bind(id)
    .bind(&key)
    .fetch_one(&state.db)
    .await?;
    if attempts >= MAX_ATTEMPTS {
        return Ok(());
    }
    // Claim the month first so a slow send can't be repeated by the next run.
    let claimed = sqlx::query(
        "INSERT INTO summary_sent (user_id, month) VALUES ($1,$2) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(&key)
    .execute(&state.db)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        return Ok(());
    }
    let release = |reason: String| async move {
        tracing::error!("monthly summary for {key} not sent: {reason}");
        let _ = sqlx::query("DELETE FROM summary_sent WHERE user_id = $1 AND month = $2")
            .bind(id)
            .bind(&key)
            .execute(&state.db)
            .await;
        let _ = sqlx::query(
            "INSERT INTO summary_failures (user_id, month, attempts) VALUES ($1,$2,1)
             ON CONFLICT (user_id, month) DO UPDATE SET attempts = summary_failures.attempts + 1",
        )
        .bind(id)
        .bind(&key)
        .execute(&state.db)
        .await;
    };
    let s = match build(state, id, prev).await {
        Ok(s) => s,
        Err(e) => {
            release(format!("{e:?}")).await;
            return Ok(());
        }
    };
    if s.transactions == 0 {
        return Ok(());
    }
    let body = email_body(name, &s, base);
    if let Err(e) = mail
        .send(email, &format!("Your {} summary", s.month), body)
        .await
    {
        release(e.to_string()).await;
    }
    Ok(())
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/reports/monthly-summary", get(get_summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_formats_with_separators() {
        assert_eq!(money(123456789, "USD", 2), "1,234,567.89 USD");
        assert_eq!(money(-5, "USD", 2), "-0.05 USD");
        assert_eq!(money(1500, "JPY", 0), "1,500 JPY");
        assert_eq!(money(1234567, "KWD", 3), "1,234.567 KWD");
    }
}
