//! Budget periods and rollover (BUD-3, BUD-4): the one place that works out what a budget has available and used.

use chrono::{Datelike, Duration, NaiveDate};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

pub const PERIODS: [&str; 4] = ["weekly", "monthly", "quarterly", "yearly"];

/// First and last day of the period containing `d`. Weeks start on `first_day` (0 = Sunday … 6 = Saturday).
pub fn bounds(period: &str, d: NaiveDate, first_day: i16) -> (NaiveDate, NaiveDate) {
    let ymd = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap_or(d);
    let month_end = |y: i32, m: u32| {
        let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        ymd(ny, nm, 1) - Duration::days(1)
    };
    match period {
        "weekly" => {
            let off = (d.weekday().num_days_from_sunday() as i64 + 7 - first_day as i64) % 7;
            let s = d - Duration::days(off);
            (s, s + Duration::days(6))
        }
        "quarterly" => {
            let qm = (d.month() - 1) / 3 * 3 + 1;
            (ymd(d.year(), qm, 1), month_end(d.year(), qm + 2))
        }
        "yearly" => (ymd(d.year(), 1, 1), ymd(d.year(), 12, 31)),
        _ => (ymd(d.year(), d.month(), 1), month_end(d.year(), d.month())),
    }
}

#[derive(Serialize, Clone)]
pub struct Status {
    pub id: Uuid,
    pub category_id: Option<Uuid>,
    pub category_name: Option<String>,
    pub amount_minor: i64,
    pub period: String,
    pub rollover: bool,
    /// Unused money brought forward from earlier periods (only for rollover budgets).
    pub carried_minor: i64,
    pub spent_minor: i64,
    /// Part of spent_minor that came from recurring rules (committed spending, REC-9).
    pub recurring_spent_minor: i64,
    /// Recurring charges still due before the period ends (filled in by the budgets endpoint).
    pub upcoming_committed_minor: i64,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
}

async fn spent(
    pool: &PgPool,
    user_id: Uuid,
    category: Option<Uuid>,
    base: &str,
    from: NaiveDate,
    to: NaiveDate,
    only_recurring: bool,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)), 0)::bigint FROM txn_cat t
         WHERE t.user_id = $1 AND t.kind = 'expense' AND t.deleted_at IS NULL AND t.occurred_on BETWEEN $3 AND $4
           AND (NOT $6 OR t.recurring_rule_id IS NOT NULL)
           AND ($5::uuid IS NULL OR t.category_id = $5
                OR t.category_id IN (SELECT id FROM categories WHERE parent_id = $5))",
    )
    .bind(user_id)
    .bind(base)
    .bind(from)
    .bind(to)
    .bind(category)
    .bind(only_recurring)
    .fetch_one(pool)
    .await
}

/// How many earlier periods a rollover can reach back through.
const MAX_CARRY_PERIODS: usize = 24;

/// Every budget of the user, measured over the period containing `on`.
pub async fn statuses(
    pool: &PgPool,
    user_id: Uuid,
    on: NaiveDate,
) -> Result<Vec<Status>, sqlx::Error> {
    let (base, first_day): (String, i16) =
        sqlx::query_as("SELECT base_currency, first_day_of_week FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(pool)
            .await?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(Uuid, Option<Uuid>, Option<String>, i64, String, bool, NaiveDate)> = sqlx::query_as(
        "SELECT b.id, b.category_id, c.name, b.amount_minor, b.period, b.rollover, b.created_at::date
         FROM budgets b LEFT JOIN categories c ON c.id = b.category_id
         WHERE b.user_id = $1 ORDER BY b.category_id IS NOT NULL, c.name",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, category_id, category_name, amount, period, rollover, created) in rows {
        let (start, end) = bounds(&period, on, first_day);
        let mut carried = 0i64;
        if rollover {
            // Walk forward from the first period the budget existed in (at most MAX_CARRY_PERIODS back).
            let mut earlier = vec![];
            let mut s = start;
            for _ in 0..MAX_CARRY_PERIODS {
                let (ps, pe) = bounds(&period, s - Duration::days(1), first_day);
                if pe < created {
                    break;
                }
                earlier.push((ps, pe));
                s = ps;
            }
            for (ps, pe) in earlier.into_iter().rev() {
                let used = spent(pool, user_id, category_id, &base, ps, pe, false).await?;
                carried = (amount + carried - used).max(0);
            }
        }
        let spent_now = spent(pool, user_id, category_id, &base, start, end, false).await?;
        let recurring_now = spent(pool, user_id, category_id, &base, start, end, true).await?;
        out.push(Status {
            id,
            category_id,
            category_name,
            amount_minor: amount,
            period,
            rollover,
            carried_minor: carried,
            spent_minor: spent_now,
            recurring_spent_minor: recurring_now,
            upcoming_committed_minor: 0,
            period_start: start,
            period_end: end,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn period_bounds() {
        assert_eq!(
            bounds("monthly", d(2026, 2, 10), 1),
            (d(2026, 2, 1), d(2026, 2, 28))
        );
        assert_eq!(
            bounds("monthly", d(2028, 2, 10), 1),
            (d(2028, 2, 1), d(2028, 2, 29))
        );
        assert_eq!(
            bounds("quarterly", d(2026, 5, 20), 1),
            (d(2026, 4, 1), d(2026, 6, 30))
        );
        assert_eq!(
            bounds("quarterly", d(2026, 11, 2), 1),
            (d(2026, 10, 1), d(2026, 12, 31))
        );
        assert_eq!(
            bounds("yearly", d(2026, 8, 8), 1),
            (d(2026, 1, 1), d(2026, 12, 31))
        );
        // 2026-12-16 is a Wednesday.
        assert_eq!(
            bounds("weekly", d(2026, 12, 16), 1),
            (d(2026, 12, 14), d(2026, 12, 20))
        );
        assert_eq!(
            bounds("weekly", d(2026, 12, 16), 0),
            (d(2026, 12, 13), d(2026, 12, 19))
        );
        assert_eq!(
            bounds("weekly", d(2026, 12, 14), 1),
            (d(2026, 12, 14), d(2026, 12, 20))
        );
    }
}
