//! Tells people in time about what is coming: bills, payments waiting for an answer, card bills, plans that mature and
//! balances that run low. Each is announced once, which its `dedupe_key` sees to.

use chrono::{Datelike, Duration, NaiveDate};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{accounts::SIGNED_AMOUNT, error::AppResult, summary::money, AppState};

/// "₹1,23,456.00", or "1,234.00 USD".
pub(crate) fn written(minor: i64, currency: &str, digits: i32) -> String {
    if currency != "INR" {
        return money(minor, currency, digits.max(0) as u32);
    }
    let whole = (minor.unsigned_abs() / 100).to_string();
    let (head, tail) = whole.split_at(whole.len().saturating_sub(3));
    let mut out = String::new();
    for (i, c) in head.chars().enumerate() {
        out.push(c);
        if (head.len() - i) % 2 == 1 {
            out.push(',');
        }
    }
    let sign = if minor < 0 { "-" } else { "" };
    format!("{sign}₹{out}{tail}.{:02}", minor.unsigned_abs() % 100)
}

/// "today", "tomorrow" or "on 5 Jan 2027".
fn when(d: NaiveDate, today: NaiveDate) -> String {
    match (d - today).num_days() {
        0 => "today".into(),
        1 => "tomorrow".into(),
        _ => format!("on {}", d.format("%-d %b %Y")),
    }
}

async fn tell(
    pool: &PgPool,
    user: Uuid,
    kind: &str,
    message: String,
    key: String,
    link: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO notifications (user_id, kind, message, dedupe_key, link) VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (user_id, dedupe_key) DO NOTHING",
    )
    .bind(user)
    .bind(kind)
    .bind(message)
    .bind(key)
    .bind(link)
    .execute(pool)
    .await?;
    Ok(())
}

const TODAY: &str = "(now() AT TIME ZONE u.timezone)::date";

/// Everything that follows from dates and entries on record.
pub async fn run(pool: &PgPool) -> AppResult<()> {
    subscriptions(pool).await?;
    bills(pool).await?;
    waiting(pool).await?;
    cards(pool).await?;
    maturing(pool).await?;
    low(pool).await?;
    Ok(())
}

/// Renewals and the ends of free trials.
async fn subscriptions(pool: &PgPool) -> AppResult<()> {
    type Row = (
        Uuid,
        String,
        Uuid,
        NaiveDate,
        NaiveDate,
        i64,
        String,
        i32,
        String,
    );
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT s.user_id, s.service_name, r.id, r.next_run_on, {TODAY}, COALESCE(o.amount_override, r.amount_minor), a.currency, cu.minor_digits::int, 'renewal'
         FROM subscriptions s JOIN recurring_rules r ON r.id = s.rule_id JOIN users u ON u.id = s.user_id
         JOIN accounts a ON a.id = r.account_id JOIN currencies cu ON cu.code = a.currency
         LEFT JOIN recurring_occurrences o ON o.rule_id = r.id AND o.due_on = r.next_run_on
         WHERE s.cancelled_at IS NULL AND r.status = 'active' AND o.status IS DISTINCT FROM 'skipped'
           AND r.next_run_on BETWEEN {TODAY} AND {TODAY} + s.remind_days_before
         UNION ALL
         SELECT s.user_id, s.service_name, s.id, s.trial_ends_on, {TODAY}, r.amount_minor, a.currency, cu.minor_digits::int, 'trial_end'
         FROM subscriptions s JOIN recurring_rules r ON r.id = s.rule_id JOIN users u ON u.id = s.user_id
         JOIN accounts a ON a.id = r.account_id JOIN currencies cu ON cu.code = a.currency
         WHERE s.cancelled_at IS NULL AND s.trial_ends_on BETWEEN {TODAY} AND {TODAY} + s.remind_days_before"
    ))
    .fetch_all(pool)
    .await?;
    for (user, name, id, on, today, amount, cur, digits, kind) in rows {
        let amount = written(amount, &cur, digits);
        let (message, key) = if kind == "renewal" {
            (
                format!("{name} renews {} for {amount}.", when(on, today)),
                format!("renew:{id}:{on}"),
            )
        } else {
            (
                format!("The free trial of {name} ends {}.", when(on, today)),
                format!("trial:{id}:{on}"),
            )
        };
        tell(pool, user, &kind, message, key, "/subscriptions").await?;
    }
    Ok(())
}

/// Rent, instalments and other bills that repeat. Daily and weekly ones would only be noise.
async fn bills(pool: &PgPool) -> AppResult<()> {
    type Row = (
        Uuid,
        Uuid,
        Option<String>,
        NaiveDate,
        NaiveDate,
        i64,
        String,
        i32,
        String,
        bool,
    );
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT r.user_id, r.id, COALESCE(NULLIF(btrim(r.payee), ''), c.name), r.next_run_on, {TODAY},
                COALESCE(o.amount_override, r.amount_minor), a.currency, cu.minor_digits::int, a.name, r.variable
         FROM recurring_rules r JOIN users u ON u.id = r.user_id JOIN accounts a ON a.id = r.account_id
         JOIN currencies cu ON cu.code = a.currency LEFT JOIN categories c ON c.id = r.category_id
         LEFT JOIN recurring_occurrences o ON o.rule_id = r.id AND o.due_on = r.next_run_on
         WHERE r.status = 'active' AND r.kind <> 'income' AND r.frequency IN ('monthly','yearly') AND r.remind_days > 0
           AND o.status IS DISTINCT FROM 'skipped'
           AND NOT EXISTS (SELECT 1 FROM subscriptions s WHERE s.rule_id = r.id)
           AND r.next_run_on BETWEEN {TODAY} AND {TODAY} + r.remind_days"
    ))
    .fetch_all(pool)
    .await?;
    for (user, id, name, on, today, amount, cur, digits, account, estimate) in rows {
        let name = name.unwrap_or_else(|| "A payment".into());
        let about = if estimate { "about " } else { "" };
        let message = format!(
            "{name}: {about}{} is due {} from {account}.",
            written(amount, &cur, digits),
            when(on, today)
        );
        tell(
            pool,
            user,
            "bill",
            message,
            format!("due:{id}:{on}"),
            "/recurring",
        )
        .await?;
    }
    Ok(())
}

/// A reminder to confirm something is done with once that was confirmed, skipped or found on a statement.
pub(crate) async fn settle(conn: &mut PgConnection, user: Option<Uuid>) -> AppResult<()> {
    sqlx::query(
        "UPDATE notifications n SET read_at = now(), emailed_at = COALESCE(n.emailed_at, now())
         FROM recurring_occurrences o
         WHERE n.kind = 'confirm' AND n.read_at IS NULL AND n.user_id = o.user_id AND n.dedupe_key = 'confirm:' || o.id
           AND o.status <> 'pending' AND ($1::uuid IS NULL OR n.user_id = $1)",
    )
    .bind(user)
    .execute(conn)
    .await?;
    Ok(())
}

/// Payments that came due and are only recorded once the user confirms them.
async fn waiting(pool: &PgPool) -> AppResult<()> {
    settle(&mut *pool.acquire().await?, None).await?;
    type Row = (
        Uuid,
        Uuid,
        Option<String>,
        String,
        NaiveDate,
        NaiveDate,
        i64,
        String,
        i32,
    );
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT o.user_id, o.id, COALESCE(NULLIF(btrim(r.payee), ''), c.name), r.kind, o.due_on, {TODAY},
                COALESCE(o.amount_override, r.amount_minor), a.currency, cu.minor_digits::int
         FROM recurring_occurrences o JOIN recurring_rules r ON r.id = o.rule_id JOIN users u ON u.id = o.user_id
         JOIN accounts a ON a.id = r.account_id JOIN currencies cu ON cu.code = a.currency
         LEFT JOIN categories c ON c.id = r.category_id
         WHERE o.status = 'pending' AND o.transaction_id IS NULL AND r.mode = 'confirm'
           AND o.due_on BETWEEN {TODAY} - 7 AND {TODAY}"
    ))
    .fetch_all(pool)
    .await?;
    for (user, id, name, kind, on, today, amount, cur, digits) in rows {
        let name = name.unwrap_or_else(|| "A payment".into());
        let was = if on == today { "is" } else { "was" };
        let asks = if kind == "income" {
            "Confirm that you received it"
        } else {
            "Confirm that you paid it"
        };
        let message = format!(
            "{name}: {} {was} due {}. {asks}, or skip it.",
            written(amount, &cur, digits),
            when(on, today)
        );
        tell(
            pool,
            user,
            "confirm",
            message,
            format!("confirm:{id}"),
            "/recurring",
        )
        .await?;
    }
    Ok(())
}

/// The next day of the month `day` from `today` on; the last day of a month that is too short.
pub(crate) fn next_day(day: u32, today: NaiveDate) -> NaiveDate {
    let this = crate::recurring::add_months(today, 0, day, false);
    if this >= today {
        this
    } else {
        crate::recurring::add_months(today, 1, day, false)
    }
}

/// Card bills due within three days, unless what the last bill asked for has been paid.
async fn cards(pool: &PgPool) -> AppResult<()> {
    type Row = (
        Uuid,
        Uuid,
        String,
        i32,
        NaiveDate,
        String,
        i32,
        i64,
        Option<i64>,
    );
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT a.user_id, a.id, a.name, a.due_day::int, {TODAY}, a.currency, cu.minor_digits::int,
                -(a.opening_balance_minor + COALESCE((SELECT sum({SIGNED_AMOUNT}) FROM transactions t
                    WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.occurred_on <= {TODAY}), 0))::bigint,
                (SELECT (-b.statement_closing_minor - COALESCE((SELECT sum(t.amount_minor) FROM transactions t
                     WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.occurred_on > b.statement_on
                       AND (t.kind = 'income' OR t.transfer_dir = 'in')), 0))::bigint
                 FROM import_batches b WHERE b.account_id = a.id AND b.status = 'committed' AND b.statement_closing_minor IS NOT NULL
                   AND b.statement_on BETWEEN {TODAY} - 40 AND {TODAY} ORDER BY b.statement_on DESC LIMIT 1)
         FROM accounts a JOIN users u ON u.id = a.user_id JOIN currencies cu ON cu.code = a.currency
         WHERE a.type = 'credit_card' AND NOT a.archived AND a.due_day IS NOT NULL"
    ))
    .fetch_all(pool)
    .await?;
    for (user, id, name, day, today, cur, digits, owed, bill) in rows {
        let due = next_day(day as u32, today);
        let left = bill.unwrap_or(owed);
        if left <= 0 || due - today > Duration::days(3) {
            continue;
        }
        let amount = written(left, &cur, digits);
        let message = if bill.is_some() {
            format!(
                "{name}: {amount} of your last bill is due {}.",
                when(due, today)
            )
        } else {
            format!(
                "{name}: your bill is due {}. You owe {amount} on the card now.",
                when(due, today)
            )
        };
        tell(
            pool,
            user,
            "card_due",
            message,
            format!("card:{id}:{due}"),
            "/accounts",
        )
        .await?;
    }
    Ok(())
}

/// Deposits and plans that mature within a week, and again on the day.
async fn maturing(pool: &PgPool) -> AppResult<()> {
    type Row = (Uuid, Uuid, String, NaiveDate, NaiveDate);
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT p.user_id, p.id, p.name, p.maturity_on, {TODAY} FROM investment_plans p JOIN users u ON u.id = p.user_id
         WHERE p.closed_at IS NULL AND p.maturity_on BETWEEN {TODAY} - 7 AND {TODAY} + 7"
    ))
    .fetch_all(pool)
    .await?;
    for (user, id, name, on, today) in rows {
        let (message, key) = if on > today {
            (
                format!("{name} matures {}.", when(on, today)),
                format!("matures:{id}:{on}"),
            )
        } else {
            (
                format!(
                    "{name} matured {}. Record the money when it reaches your bank.",
                    when(on, today)
                ),
                format!("matured:{id}:{on}"),
            )
        };
        tell(pool, user, "maturity", message, key, "/investments").await?;
    }
    Ok(())
}

/// Accounts below the balance their owner chose. At most once a week for each.
async fn low(pool: &PgPool) -> AppResult<()> {
    type Row = (Uuid, Uuid, String, i64, i64, String, i32, NaiveDate);
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT * FROM (SELECT a.user_id, a.id, a.name, a.low_balance_minor AS floor,
                (a.opening_balance_minor + COALESCE((SELECT sum({SIGNED_AMOUNT}) FROM transactions t
                    WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.occurred_on <= {TODAY}), 0))::bigint AS held,
                a.currency, cu.minor_digits::int, {TODAY}
            FROM accounts a JOIN users u ON u.id = a.user_id JOIN currencies cu ON cu.code = a.currency
            WHERE NOT a.archived AND a.low_balance_minor IS NOT NULL AND a.type NOT IN ('credit_card','investment','loan')) x
         WHERE held < floor"
    ))
    .fetch_all(pool)
    .await?;
    for (user, id, name, floor, held, cur, digits, today) in rows {
        let week = today.iso_week();
        tell(
            pool,
            user,
            "low_balance",
            format!(
                "{name} is at {}, below the {} you chose.",
                written(held, &cur, digits),
                written(floor, &cur, digits)
            ),
            format!("low:{id}:{}-{}", week.year(), week.week()),
            &format!("/transactions?account_id={id}"),
        )
        .await?;
    }
    Ok(())
}

/// People whose money is on course to run out within two weeks. Works out a forecast for each, so it runs less often.
pub async fn run_forecasts(state: &AppState) -> AppResult<()> {
    let users: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users u WHERE disabled_at IS NULL AND EXISTS (SELECT 1 FROM recurring_rules r WHERE r.user_id = u.id AND r.status = 'active')",
    )
    .fetch_all(&state.db)
    .await?;
    for user in users {
        let Some((on, balance, currency)) = crate::insights::runs_out(state, user, 14)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("no forecast for a low balance warning: {e}");
                None
            })
        else {
            continue;
        };
        let digits: i32 =
            sqlx::query_scalar("SELECT minor_digits::int FROM currencies WHERE code = $1")
                .bind(&currency)
                .fetch_one(&state.db)
                .await?;
        let week = on.iso_week();
        tell(
            &state.db,
            user,
            "forecast",
            format!(
                "Your balance may go below zero on {}, to about {}. See what is due before then.",
                on.format("%-d %b %Y"),
                written(balance, &currency, digits)
            ),
            format!("short:{}-{}", week.year(), week.week()),
            "/forecast",
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rupees_are_grouped_the_indian_way() {
        assert_eq!(written(1_234_567_890, "INR", 2), "₹1,23,45,678.90");
        assert_eq!(written(10_000_000, "INR", 2), "₹1,00,000.00");
        assert_eq!(written(-99_905, "INR", 2), "-₹999.05");
        assert_eq!(written(5, "INR", 2), "₹0.05");
        assert_eq!(written(123_456, "USD", 2), "1,234.56 USD");
    }

    #[test]
    fn a_due_day_falls_in_every_month() {
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert_eq!(next_day(31, d(2027, 2, 10)), d(2027, 2, 28));
        assert_eq!(next_day(5, d(2026, 12, 30)), d(2027, 1, 5));
        assert_eq!(next_day(30, d(2026, 12, 30)), d(2026, 12, 30));
    }
}
