//! Budget threshold alerts (BUD-5): an in-app notification the first time a monthly budget passes 80% and 100%.

use sqlx::PgPool;
use uuid::Uuid;

use crate::AppState;

/// Best effort: never fails the request that triggered it.
pub async fn budget_alerts(state: &AppState, user_id: Uuid) {
    let _ = run(&state.db, user_id).await;
}

/// For the background worker, after recurring items post by themselves.
pub async fn budget_alerts_for_all(pool: &PgPool) {
    let users: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT user_id FROM budgets")
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    for u in users {
        let _ = run(pool, u).await;
    }
}

async fn run(pool: &PgPool, user_id: Uuid) -> Result<(), sqlx::Error> {
    let today: chrono::NaiveDate =
        sqlx::query_scalar("SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(pool)
            .await?;
    for b in crate::budgets::statuses(pool, user_id, today).await? {
        let available = b.amount_minor + b.carried_minor;
        if available <= 0 {
            continue;
        }
        let pct = b.spent_minor as i128 * 100 / available as i128;
        let label = b.category_name.clone().unwrap_or_else(|| "Overall".into());
        let (this, key_period) = match b.period.as_str() {
            "weekly" => ("this week", b.period_start.to_string()),
            "quarterly" => ("this quarter", b.period_start.to_string()),
            "yearly" => ("this year", b.period_start.to_string()),
            // Kept as it was so existing alerts aren't repeated.
            _ => ("this month", b.period_start.format("%Y-%m").to_string()),
        };
        for (threshold, msg) in [
            (
                100,
                format!("You've used up your {label} budget for {this}."),
            ),
            (
                80,
                format!("Heads up: {label} is at {pct}% of {this}'s budget."),
            ),
        ] {
            if pct >= threshold {
                sqlx::query(
                    "INSERT INTO notifications (user_id, kind, message, dedupe_key, link) VALUES ($1,'budget',$2,$3,'/budgets') ON CONFLICT DO NOTHING",
                )
                .bind(user_id)
                .bind(msg)
                .bind(format!("budget:{}:{key_period}:{threshold}", b.id))
                .execute(pool)
                .await?;
                break; // the 100% message supersedes the 80% one
            }
        }
    }
    Ok(())
}
