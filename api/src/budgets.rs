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

/// One day's spending in one category, in the base currency.
#[derive(sqlx::FromRow)]
struct DaySpend {
    category_id: Option<Uuid>,
    parent_id: Option<Uuid>,
    day: NaiveDate,
    total: i64,
    /// The part of `total` that came from recurring rules.
    recurring: i64,
}

/// Total and recurring spending between two dates, in a category and its subcategories (None = everything).
/// `days` is sorted by day.
fn spent(days: &[DaySpend], category: Option<Uuid>, from: NaiveDate, to: NaiveDate) -> (i64, i64) {
    let start = days.partition_point(|d| d.day < from);
    days[start..]
        .iter()
        .take_while(|d| d.day <= to)
        .filter(|d| category.is_none() || d.category_id == category || d.parent_id == category)
        .fold((0, 0), |(t, r), d| (t + d.total, r + d.recurring))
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
    // The periods each budget needs: the current one, and for rollover the earlier ones it can carry money from.
    let periods: Vec<_> = rows
        .iter()
        .map(|(_, _, _, _, period, rollover, created)| {
            let current = bounds(period, on, first_day);
            let mut earlier = vec![];
            let mut s = current.0;
            while *rollover && earlier.len() < MAX_CARRY_PERIODS {
                let (ps, pe) = bounds(period, s - Duration::days(1), first_day);
                if pe < *created {
                    break;
                }
                earlier.push((ps, pe));
                s = ps;
            }
            earlier.reverse();
            (current, earlier)
        })
        .collect();
    let first = periods
        .iter()
        .map(|(cur, earlier)| earlier.first().unwrap_or(cur).0)
        .min();
    let last = periods.iter().map(|(cur, _)| cur.1).max();
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(vec![]);
    };
    // All spending behind every budget in one query, however many budgets and periods there are.
    let days: Vec<DaySpend> = sqlx::query_as(
        "SELECT t.category_id, c.parent_id, t.occurred_on AS day,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)), 0)::bigint AS total,
                COALESCE(SUM(convert_minor(t.amount_minor, t.currency, $2)) FILTER (WHERE t.recurring_rule_id IS NOT NULL), 0)::bigint AS recurring
         FROM txn_cat t LEFT JOIN categories c ON c.id = t.category_id
         WHERE t.user_id = $1 AND t.kind = 'expense' AND t.deleted_at IS NULL AND t.occurred_on BETWEEN $3 AND $4
         GROUP BY t.category_id, c.parent_id, t.occurred_on ORDER BY t.occurred_on",
    )
    .bind(user_id)
    .bind(&base)
    .bind(first)
    .bind(last)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for ((id, category_id, category_name, amount, period, rollover, _), ((start, end), earlier)) in
        rows.into_iter().zip(periods)
    {
        let carried = earlier.into_iter().fold(0i64, |carried, (ps, pe)| {
            (amount + carried - spent(&days, category_id, ps, pe).0).max(0)
        });
        let (spent_minor, recurring_spent_minor) = spent(&days, category_id, start, end);
        out.push(Status {
            id,
            category_id,
            category_name,
            amount_minor: amount,
            period,
            rollover,
            carried_minor: carried,
            spent_minor,
            recurring_spent_minor,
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
    fn spending_by_category_and_dates() {
        let (food, snacks, rent) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let row = |category, parent_id, day, total, recurring| DaySpend {
            category_id: category,
            parent_id,
            day,
            total,
            recurring,
        };
        let days = [
            row(Some(food), None, d(2026, 1, 31), 100, 0),
            row(Some(food), None, d(2026, 2, 1), 200, 0),
            row(Some(snacks), Some(food), d(2026, 2, 14), 30, 0),
            row(Some(rent), None, d(2026, 2, 28), 900, 900),
            row(None, None, d(2026, 2, 28), 5, 0),
            row(Some(food), None, d(2026, 3, 1), 400, 0),
        ];
        let feb = |c| spent(&days, c, d(2026, 2, 1), d(2026, 2, 28));
        assert_eq!(feb(Some(food)), (230, 0));
        assert_eq!(feb(Some(snacks)), (30, 0));
        assert_eq!(feb(Some(rent)), (900, 900));
        assert_eq!(feb(None), (1135, 900));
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
