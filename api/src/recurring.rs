use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Json, Router,
};
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use sqlx::{Acquire, FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    corrections::{change_rule, forget_rule, RuleChange},
    error::{AppError, AppResult},
    reports::subscription_totals,
    series::{self, LOOK_BACK_DAYS},
    txns::{create_txn, NewTxn},
    AppState,
};

// ---------- Schedule math ----------

fn days_in_month(y: i32, m: u32) -> u32 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .unwrap()
        .pred_opt()
        .unwrap()
        .day()
}

pub(crate) fn add_months(d: NaiveDate, n: i32, anchor_day: u32, last_day: bool) -> NaiveDate {
    let total = d.year() * 12 + (d.month() as i32 - 1) + n;
    let (y, m) = (total.div_euclid(12), (total.rem_euclid(12) + 1) as u32);
    let last = days_in_month(y, m);
    let day = if last_day { last } else { anchor_day.min(last) };
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

/// Next due date after `from`. Months without the anchor day fall back to the month's last day,
/// but the anchor itself is preserved so a 31st rule returns to the 31st afterwards.
pub fn next_date(
    freq: &str,
    interval: i32,
    anchor_day: u32,
    last_day: bool,
    from: NaiveDate,
) -> NaiveDate {
    match freq {
        "daily" => from + Duration::days(interval as i64),
        "weekly" => from + Duration::days(7 * interval as i64),
        "monthly" => add_months(from, interval, anchor_day, last_day),
        _ => add_months(from, 12 * interval, anchor_day, last_day),
    }
}

/// First due date on or after `start`, snapped to the rule's anchor (day of month / last day) for monthly and yearly rules.
pub(crate) fn first_run_on(
    freq: &str,
    anchor_day: u32,
    last_day: bool,
    start: NaiveDate,
) -> NaiveDate {
    if freq != "monthly" && freq != "yearly" {
        return start;
    }
    let cand = add_months(start, 0, anchor_day, last_day);
    if cand >= start {
        cand
    } else if freq == "monthly" {
        add_months(start, 1, anchor_day, last_day)
    } else {
        add_months(start, 12, anchor_day, last_day)
    }
}

/// Distinguishes a missing JSON field (leave alone) from an explicit null (clear it).
pub(crate) fn double_opt<'de, T, D>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<T>::deserialize(d)?))
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Rule {
    pub id: Uuid,
    pub user_id: Uuid,
    pub kind: String,
    pub amount_minor: i64,
    pub account_id: Uuid,
    pub account_name: String,
    pub currency: String,
    pub to_account_id: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub category_name: Option<String>,
    pub payee: Option<String>,
    pub note: Option<String>,
    pub frequency: String,
    pub interval_n: i32,
    pub day_of_month: Option<i32>,
    pub last_day_of_month: bool,
    pub start_on: NaiveDate,
    /// The first payment it covers: earlier than `start_on` for a plan made from payments already recorded.
    pub first_on: NaiveDate,
    /// The day of its latest payment on record.
    pub last_paid_on: Option<NaiveDate>,
    pub end_on: Option<NaiveDate>,
    pub max_occurrences: Option<i32>,
    pub occurrences_generated: i32,
    pub next_run_on: NaiveDate,
    pub mode: String,
    pub status: String,
    pub subscription_id: Option<Uuid>,
    pub service_name: Option<String>,
    /// The amount is an estimate: always confirmed (with the real figure) before it posts.
    pub variable: bool,
    /// How many days before it is due the user is told. 0 is never. A subscription has its own.
    pub remind_days: i32,
}

pub(crate) const RULE_SELECT: &str = "SELECT r.id, r.user_id, r.kind, r.amount_minor, r.account_id, a.name AS account_name, a.currency,
        r.to_account_id, r.category_id, c.name AS category_name, r.payee, r.note, r.frequency, r.interval_n,
        r.day_of_month, r.last_day_of_month, r.start_on,
        LEAST(r.start_on, (SELECT MIN(fo.due_on) FROM recurring_occurrences fo WHERE fo.rule_id = r.id AND fo.transaction_id IS NOT NULL)) AS first_on,
        (SELECT MAX(lt.occurred_on) FROM transactions lt WHERE lt.recurring_rule_id = r.id AND lt.deleted_at IS NULL) AS last_paid_on,
        r.end_on, r.max_occurrences, r.occurrences_generated,
        r.next_run_on, r.mode, r.status, s.id AS subscription_id, s.service_name, r.variable, r.remind_days
     FROM recurring_rules r
     JOIN accounts a ON a.id = r.account_id
     LEFT JOIN categories c ON c.id = r.category_id
     LEFT JOIN subscriptions s ON s.rule_id = r.id";

impl Rule {
    pub(crate) fn anchor(&self) -> u32 {
        self.day_of_month
            .map(|d| d as u32)
            .unwrap_or_else(|| self.start_on.day())
    }
    pub(crate) fn next_after(&self, from: NaiveDate) -> NaiveDate {
        next_date(
            &self.frequency,
            self.interval_n,
            self.anchor(),
            self.last_day_of_month,
            from,
        )
    }
    /// Whether a rule that has just generated `generated` occurrences and has `next` due is finished.
    pub(crate) fn finished(&self, generated: i32, next: NaiveDate) -> bool {
        self.end_on.is_some_and(|e| next > e)
            || self.max_occurrences.is_some_and(|m| generated >= m)
    }
}

// ---------- Worker ----------

pub(crate) async fn post_occurrence(
    conn: &mut PgConnection,
    rule: &Rule,
    occ_id: Uuid,
    due: NaiveDate,
    amount: i64,
) -> AppResult<Uuid> {
    let new = NewTxn {
        kind: rule.kind.clone(),
        amount_minor: amount,
        account_id: rule.account_id,
        to_account_id: rule.to_account_id,
        category_id: rule.category_id,
        occurred_on: due,
        payee: rule.payee.clone(),
        note: rule.note.clone(),
        tags: vec![],
        splits: vec![],
        recurring_rule_id: Some(rule.id),
        idempotency_key: Some(format!("rec:{}:{}", rule.id, due)),
    };
    // REC-14: remember when the charge differs from the one before it (not for estimated bills, which always vary).
    if !rule.variable {
        let prev: Option<i64> = sqlx::query_scalar(
            "SELECT amount_minor FROM transactions WHERE recurring_rule_id = $1 AND deleted_at IS NULL AND occurred_on < $2
             ORDER BY occurred_on DESC LIMIT 1",
        )
        .bind(rule.id)
        .bind(due)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(old) = prev.filter(|o| *o != amount) {
            sqlx::query(
                "INSERT INTO price_changes (user_id, rule_id, changed_on, old_minor, new_minor) VALUES ($1,$2,$3,$4,$5)
                 ON CONFLICT (rule_id, changed_on) DO UPDATE SET new_minor = EXCLUDED.new_minor",
            )
            .bind(rule.user_id)
            .bind(rule.id)
            .bind(due)
            .bind(old)
            .bind(amount)
            .execute(&mut *conn)
            .await?;
        }
    }
    let txn_id = create_txn(conn, rule.user_id, &new).await?;
    sqlx::query(
        "UPDATE recurring_occurrences SET status = 'posted', transaction_id = $2 WHERE id = $1",
    )
    .bind(occ_id)
    .bind(txn_id)
    .execute(&mut *conn)
    .await?;
    crate::unconfirmed::judge(conn, txn_id).await?;
    Ok(txn_id)
}

/// How many days from its due date an entry can be and still count as that payment. Narrow for frequent rules, so one
/// payment can't be mistaken for a neighbouring occurrence.
pub(crate) fn match_window(frequency: &str, interval: i32) -> i32 {
    match (frequency, interval) {
        ("daily", _) => 0,
        ("weekly", 1) => 2,
        _ => 3,
    }
}

/// A transfer's due occurrence when the money already left the source account as an ordinary expense (typically an
/// imported SIP debit): that entry becomes the "out" half and the "in" half is added, rather than a second debit.
async fn adopt_existing_transfer(
    conn: &mut PgConnection,
    rule: &Rule,
    occ_id: Uuid,
    due: NaiveDate,
    amount: i64,
) -> AppResult<bool> {
    let Some(to) = rule.to_account_id else {
        return Ok(false);
    };
    let window = match_window(&rule.frequency, rule.interval_n);
    // It can be a transfer to that account already, such as a statement row the user marked as one.
    let moved: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT t.id, t.transfer_pair_id FROM transactions t
         WHERE t.user_id = $1 AND t.account_id = $2 AND t.kind = 'transfer' AND t.transfer_dir = 'out' AND t.amount_minor = $3
           AND t.deleted_at IS NULL AND t.recurring_rule_id IS NULL
           AND t.occurred_on BETWEEN $4::date - $5::int AND $4::date + $5::int
           AND EXISTS (SELECT 1 FROM transactions i WHERE i.transfer_pair_id = t.transfer_pair_id AND i.account_id = $6
                AND i.transfer_dir = 'in' AND i.deleted_at IS NULL)
           AND NOT EXISTS (SELECT 1 FROM recurring_occurrences o WHERE o.transaction_id = t.id)
         ORDER BY abs(t.occurred_on - $4::date), t.created_at LIMIT 1 FOR UPDATE OF t",
    )
    .bind(rule.user_id)
    .bind(rule.account_id)
    .bind(amount)
    .bind(due)
    .bind(window)
    .bind(to)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((tid, pair)) = moved {
        sqlx::query("UPDATE transactions SET recurring_rule_id = $2, updated_at = now() WHERE transfer_pair_id = $1")
            .bind(pair)
            .bind(rule.id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "UPDATE recurring_occurrences SET status = 'posted', transaction_id = $2 WHERE id = $1",
        )
        .bind(occ_id)
        .bind(tid)
        .execute(&mut *conn)
        .await?;
        return Ok(true);
    }
    let found: Option<(Uuid, String, Option<String>, NaiveDate)> = sqlx::query_as(
        "SELECT t.id, t.currency, t.payee, t.occurred_on FROM transactions t
         WHERE t.user_id = $1 AND t.account_id = $2 AND t.kind = 'expense' AND t.amount_minor = $3
           AND t.deleted_at IS NULL AND t.recurring_rule_id IS NULL
           AND t.occurred_on BETWEEN $4::date - $5::int AND $4::date + $5::int
           AND NOT EXISTS (SELECT 1 FROM recurring_occurrences o WHERE o.transaction_id = t.id)
         ORDER BY abs(t.occurred_on - $4::date), t.created_at LIMIT 1 FOR UPDATE OF t",
    )
    .bind(rule.user_id)
    .bind(rule.account_id)
    .bind(amount)
    .bind(due)
    .bind(window)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((tid, currency, payee, on)) = found else {
        return Ok(false);
    };
    let to = (rule.user_id, rule.id, to);
    expense_to_transfer(conn, to, occ_id, (tid, currency, payee, on), amount).await?;
    Ok(true)
}

/// Turns an expense that was really money moved into the "out" half of a transfer to `to` (user, rule, account), adds
/// the "in" half, and records it as the rule's occurrence.
async fn expense_to_transfer(
    conn: &mut PgConnection,
    (user_id, rule_id, to): (Uuid, Uuid, Uuid),
    occ_id: Uuid,
    (tid, currency, payee, on): (Uuid, String, Option<String>, NaiveDate),
    amount: i64,
) -> AppResult<()> {
    let pair = Uuid::new_v4();
    crate::txns::keep_before(conn, tid).await?;
    sqlx::query(
        "UPDATE transactions SET kind = 'transfer', category_id = NULL, transfer_pair_id = $2, transfer_dir = 'out',
                recurring_rule_id = $3, updated_at = now() WHERE id = $1",
    )
    .bind(tid)
    .bind(pair)
    .bind(rule_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO transactions (user_id, account_id, kind, amount_minor, currency, occurred_on, payee, transfer_pair_id, transfer_dir, recurring_rule_id)
         VALUES ($1,$2,'transfer',$3,$4,$5,$6,$7,'in',$8)",
    )
    .bind(user_id)
    .bind(to)
    .bind(amount)
    .bind(currency)
    .bind(on)
    .bind(payee)
    .bind(pair)
    .bind(rule_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE recurring_occurrences SET status = 'posted', transaction_id = $2 WHERE id = $1",
    )
    .bind(occ_id)
    .bind(tid)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Moves the payments behind a suggestion into the plan made from it: every expense of this amount on this account
/// dated before `before`, one a day. Only payments that exist are used, so a month without one stays without one.
pub(crate) async fn adopt_past_transfers(
    conn: &mut PgConnection,
    (user_id, rule_id, to): (Uuid, Uuid, Uuid),
    from: Uuid,
    amount: i64,
    before: NaiveDate,
    only: Option<&[Uuid]>,
) -> AppResult<usize> {
    let past: Vec<(Uuid, String, Option<String>, NaiveDate)> = sqlx::query_as(
        "SELECT t.id, t.currency, t.payee, t.occurred_on FROM transactions t
         WHERE t.id IN (SELECT DISTINCT ON (x.occurred_on) x.id FROM transactions x
             WHERE x.user_id = $1 AND x.account_id = $2 AND x.kind = 'expense' AND x.amount_minor = $3
               AND x.deleted_at IS NULL AND x.recurring_rule_id IS NULL
               AND (x.id = ANY($6) OR ($6 IS NULL AND x.payee IS NOT NULL AND btrim(x.payee) <> ''
                    AND x.occurred_on >= CURRENT_DATE - $5::int))
               AND x.occurred_on < $4
             ORDER BY x.occurred_on, x.created_at)
         ORDER BY t.occurred_on FOR UPDATE OF t",
    )
    .bind(user_id)
    .bind(from)
    .bind(amount)
    .bind(before)
    .bind(LOOK_BACK_DAYS)
    .bind(only)
    .fetch_all(&mut *conn)
    .await?;
    let n = past.len();
    for txn in past {
        let occ_id: Uuid = sqlx::query_scalar(
            "INSERT INTO recurring_occurrences (rule_id, user_id, due_on) VALUES ($1,$2,$3) RETURNING id",
        )
        .bind(rule_id)
        .bind(user_id)
        .bind(txn.3)
        .fetch_one(&mut *conn)
        .await?;
        expense_to_transfer(conn, (user_id, rule_id, to), occ_id, txn, amount).await?;
    }
    Ok(n)
}

/// A charge the user already has (typically imported from a statement) that matches a due occurrence: same account,
/// kind and amount, dated within a few days. It is adopted as that occurrence instead of posting a duplicate.
pub(crate) async fn adopt_existing(
    conn: &mut PgConnection,
    rule: &Rule,
    occ_id: Uuid,
    due: NaiveDate,
    amount: i64,
) -> AppResult<bool> {
    if rule.kind == "transfer" {
        return adopt_existing_transfer(conn, rule, occ_id, due, amount).await;
    }
    let window = match_window(&rule.frequency, rule.interval_n);
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM transactions t
         WHERE t.user_id = $1 AND t.account_id = $2 AND t.kind = $3 AND t.amount_minor = $4
           AND t.deleted_at IS NULL AND t.recurring_rule_id IS NULL
           AND t.occurred_on BETWEEN $5::date - $6::int AND $5::date + $6::int
           AND NOT EXISTS (SELECT 1 FROM recurring_occurrences o WHERE o.transaction_id = t.id)
         ORDER BY abs(t.occurred_on - $5::date), t.created_at LIMIT 1 FOR UPDATE OF t",
    )
    .bind(rule.user_id)
    .bind(rule.account_id)
    .bind(&rule.kind)
    .bind(amount)
    .bind(due)
    .bind(window)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(tid) = found else {
        return Ok(false);
    };
    sqlx::query(
        "UPDATE transactions SET recurring_rule_id = $2, category_id = COALESCE(category_id, $3), updated_at = now() WHERE id = $1",
    )
    .bind(tid)
    .bind(rule.id)
    .bind(rule.category_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE recurring_occurrences SET status = 'posted', transaction_id = $2 WHERE id = $1",
    )
    .bind(occ_id)
    .bind(tid)
    .execute(&mut *conn)
    .await?;
    Ok(true)
}

/// Creates every occurrence of `rule` due up to `today`, and saves where it has got to.
pub(crate) async fn catch_up(
    conn: &mut PgConnection,
    rule: &mut Rule,
    today: NaiveDate,
) -> AppResult<usize> {
    let mut posted = 0;
    let mut guard = 0;
    while rule.status == "active" && rule.next_run_on <= today && guard < 1000 {
        guard += 1;
        let due_on = rule.next_run_on;
        if rule.end_on.is_some_and(|e| due_on > e) {
            // The end date moved before this date: finish the rule instead of posting past it.
            rule.status = "ended".into();
            break;
        }
        let occ: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO recurring_occurrences (rule_id, user_id, due_on) VALUES ($1,$2,$3)
             ON CONFLICT (rule_id, due_on) DO NOTHING RETURNING id",
        )
        .bind(rule.id)
        .bind(rule.user_id)
        .bind(due_on)
        .fetch_optional(&mut *conn)
        .await?;
        // A date the user already touched ("this occurrence only") exists before the worker gets there:
        // skipped ones stay skipped; pending ones carry their own amount.
        let (occ, amount_for_post) = match occ {
            Some(id) => (Some(id), rule.amount_minor),
            None => {
                let pre: Option<(Uuid, Option<i64>)> = sqlx::query_as(
                    "SELECT id, amount_override FROM recurring_occurrences
                     WHERE rule_id = $1 AND due_on = $2 AND status = 'pending' AND transaction_id IS NULL",
                )
                .bind(rule.id)
                .bind(due_on)
                .fetch_optional(&mut *conn)
                .await?;
                match pre {
                    Some((id, over)) => (Some(id), over.unwrap_or(rule.amount_minor)),
                    None => (None, rule.amount_minor),
                }
            }
        };
        let adopted = match occ {
            Some(occ_id) => adopt_existing(conn, rule, occ_id, due_on, amount_for_post).await?,
            None => false,
        };
        if let (Some(occ_id), false) = (occ, adopted) {
            posted += 1;
            if rule.mode == "auto_post" {
                // Savepoint: if posting fails (e.g. invalid account), leave it pending for review.
                let mut sp = conn.begin().await?;
                match post_occurrence(&mut sp, rule, occ_id, due_on, amount_for_post).await {
                    Ok(_) => sp.commit().await?,
                    Err(e) => {
                        tracing::warn!("auto-post failed for rule {}: {e}", rule.id);
                        sp.rollback().await?;
                    }
                }
            }
        }
        rule.occurrences_generated += 1;
        let next = rule.next_after(due_on);
        rule.next_run_on = next;
        if rule.finished(rule.occurrences_generated, next) {
            rule.status = "ended".into();
        }
    }
    sqlx::query("UPDATE recurring_rules SET next_run_on = $2, occurrences_generated = $3, status = $4 WHERE id = $1")
        .bind(rule.id)
        .bind(rule.next_run_on)
        .bind(rule.occurrences_generated)
        .bind(&rule.status)
        .execute(&mut *conn)
        .await?;
    Ok(posted)
}

/// Generates every due occurrence for every active rule. Safe to run concurrently or repeatedly:
/// rows are claimed with SKIP LOCKED and (rule_id, due_on) is unique. Catches up after downtime.
pub async fn run_due(pool: &PgPool, cache: Option<&crate::cache::Cache>) -> AppResult<usize> {
    let due: Vec<(Uuid, NaiveDate)> = sqlx::query_as(
        "SELECT r.id, (now() AT TIME ZONE u.timezone)::date
         FROM recurring_rules r JOIN users u ON u.id = r.user_id
         WHERE r.status = 'active' AND r.next_run_on <= (now() AT TIME ZONE u.timezone)::date",
    )
    .fetch_all(pool)
    .await?;

    let mut generated_total = 0;
    for (rule_id, today) in due {
        let mut tx = pool.begin().await?;
        let sql = format!("{RULE_SELECT} WHERE r.id = $1 AND r.status = 'active' AND r.next_run_on <= $2 FOR UPDATE OF r SKIP LOCKED");
        let Some(mut rule) = sqlx::query_as::<_, Rule>(&sql)
            .bind(rule_id)
            .bind(today)
            .fetch_optional(&mut *tx)
            .await?
        else {
            continue; // another worker has it, or it changed
        };

        generated_total += catch_up(&mut tx, &mut rule, today).await?;
        tx.commit().await?;
        // Whoever's request or timer brought us here, it is the rule's owner whose figures changed.
        if let Some(c) = cache {
            c.renew_user(rule.user_id).await;
        }
    }
    Ok(generated_total)
}

// ---------- Rules API ----------

#[derive(Deserialize, Clone)]
pub(crate) struct SubscriptionInput {
    service_name: String,
    trial_ends_on: Option<NaiveDate>,
    cancel_url: Option<String>,
    notes: Option<String>,
    remind_days_before: Option<i32>,
}

#[derive(Deserialize, Clone)]
pub(crate) struct NewRule {
    pub(crate) kind: String,
    pub(crate) amount_minor: i64,
    pub(crate) account_id: Uuid,
    pub(crate) to_account_id: Option<Uuid>,
    pub(crate) category_id: Option<Uuid>,
    pub(crate) payee: Option<String>,
    pub(crate) note: Option<String>,
    pub(crate) frequency: String,
    pub(crate) interval_n: Option<i32>,
    pub(crate) day_of_month: Option<i32>,
    #[serde(default)]
    pub(crate) last_day_of_month: bool,
    pub(crate) start_on: NaiveDate,
    pub(crate) end_on: Option<NaiveDate>,
    pub(crate) max_occurrences: Option<i32>,
    pub(crate) mode: Option<String>,
    pub(crate) variable: Option<bool>,
    pub(crate) subscription: Option<SubscriptionInput>,
    /// Made from a payment on record: it and the ones like it before become this item's history, and `start_on` is the
    /// next one to come. Months nobody paid are left as they are.
    #[serde(default)]
    pub(crate) from_transaction: Option<Uuid>,
    /// It has already stopped: the day of its last payment. Nothing is scheduled.
    #[serde(default)]
    pub(crate) ended_on: Option<NaiveDate>,
    /// How many days before it is due to say so (3 if left out). 0 never does.
    #[serde(default)]
    pub(crate) remind_days: Option<i32>,
}

pub(crate) fn billing_cycle(frequency: &str, interval: i32) -> String {
    match (frequency, interval) {
        ("monthly", 1) => "monthly".to_string(),
        ("monthly", 3) => "quarterly".to_string(),
        ("yearly", 1) => "yearly".to_string(),
        ("weekly", 1) => "weekly".to_string(),
        (f, n) => format!("every {n} {f}"),
    }
}

pub(crate) async fn insert_rule(
    state: &AppState,
    user_id: Uuid,
    mut req: NewRule,
) -> AppResult<Uuid> {
    if let Some(sub) = &req.subscription {
        req.kind = "expense".into();
        // Generated transactions carry the service name as payee unless one was given.
        if req.payee.as_deref().map(str::trim).unwrap_or("").is_empty() {
            req.payee = Some(sub.service_name.trim().to_string());
        }
    }
    if !["income", "expense", "transfer"].contains(&req.kind.as_str()) {
        return Err(AppError::BadRequest("invalid kind".into()));
    }
    if !["daily", "weekly", "monthly", "yearly"].contains(&req.frequency.as_str()) {
        return Err(AppError::BadRequest("invalid frequency".into()));
    }
    let (today, _) = crate::insights::today_for(state, user_id).await?;
    if req.from_transaction.is_some() {
        if req.kind == "transfer" {
            return Err(AppError::BadRequest(
                "a transfer can't be made from a payment here. Save it as an investment instead"
                    .into(),
            ));
        }
        if req.ended_on.is_some() {
            // Only its history counts. The next date is kept on the same rhythm, for if it is ever started again.
            let (from, every) = (req.start_on, req.interval_n.unwrap_or(1).max(1) as i64);
            req.day_of_month = req.day_of_month.or(Some(from.day() as i32));
            req.start_on = (0..20_000)
                .map_while(|k| series::step(from, &req.frequency, k * every))
                .find(|d| *d >= today)
                .unwrap_or(today);
        } else if req.start_on < today {
            return Err(AppError::BadRequest(
                "the next payment can't be in the past. If it has stopped, say that it ended"
                    .into(),
            ));
        }
        (req.end_on, req.max_occurrences) = (None, None);
    } else if let Some(e) = req.ended_on {
        req.end_on = Some(e);
        req.max_occurrences = None;
    }
    if req.ended_on.is_some_and(|e| e > today) {
        return Err(AppError::BadRequest(
            "the last payment can't be in the future. Set an end date instead".into(),
        ));
    }
    let interval = req.interval_n.unwrap_or(1);
    if !(1..=365).contains(&interval) {
        return Err(AppError::BadRequest(
            "interval must be between 1 and 365".into(),
        ));
    }
    if req.amount_minor <= 0 || req.amount_minor > 100_000_000_000_000 {
        return Err(AppError::BadRequest(
            "amount must be greater than zero".into(),
        ));
    }
    if req.day_of_month.is_some_and(|d| !(1..=31).contains(&d)) {
        return Err(AppError::BadRequest("day of month must be 1-31".into()));
    }
    if req.max_occurrences.is_some_and(|m| m < 1) || req.end_on.is_some_and(|e| e < req.start_on) {
        return Err(AppError::BadRequest(
            "the end date can't be before the start date".into(),
        ));
    }
    let latest = chrono::Utc::now().date_naive() + Duration::days(3660);
    let earliest = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or(NaiveDate::MIN);
    if req.start_on < earliest || req.start_on > latest {
        return Err(AppError::BadRequest(
            "the start date must be between 1970 and ten years from now".into(),
        ));
    }
    if req.end_on.is_some_and(|e| e > latest) {
        return Err(AppError::BadRequest(
            "the end date must be within ten years from now".into(),
        ));
    }
    let anchor = req
        .day_of_month
        .map(|d| d as u32)
        .unwrap_or_else(|| req.start_on.day());
    let first_run = first_run_on(&req.frequency, anchor, req.last_day_of_month, req.start_on);
    if req.end_on.is_some_and(|e| first_run > e) {
        return Err(AppError::BadRequest(
            "no occurrence falls between the start and end dates".into(),
        ));
    }
    let mode = req.mode.clone().unwrap_or_else(|| {
        if req.kind == "expense" && req.subscription.is_none() {
            "confirm"
        } else {
            "auto_post"
        }
        .to_string()
    });
    let variable = req.variable.unwrap_or(false);
    // An estimate can't post by itself: someone has to enter the real amount.
    let mode = if variable {
        "confirm".to_string()
    } else {
        mode
    };
    if mode != "auto_post" && mode != "confirm" {
        return Err(AppError::BadRequest(
            "mode must be auto_post or confirm".into(),
        ));
    }
    // Validate accounts / categories through the same rules as a real transaction.
    {
        let probe = NewTxn {
            kind: req.kind.clone(),
            amount_minor: req.amount_minor,
            account_id: req.account_id,
            to_account_id: req.to_account_id,
            category_id: req.category_id,
            occurred_on: req.start_on,
            payee: req.payee.clone(),
            note: req.note.clone(),
            tags: vec![],
            splits: vec![],
            recurring_rule_id: None,
            idempotency_key: None,
        };
        let mut tx = state.db.begin().await?;
        create_txn(&mut tx, user_id, &probe).await?;
        tx.rollback().await?;
    }

    let mut tx = state.db.begin().await?;
    let rule_id: Uuid = sqlx::query_scalar(
        "INSERT INTO recurring_rules (user_id, kind, amount_minor, account_id, to_account_id, category_id, payee, note,
            frequency, interval_n, day_of_month, last_day_of_month, start_on, end_on, max_occurrences, next_run_on, mode, variable, remind_days)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$18,$16,$17,$19) RETURNING id",
    )
    .bind(user_id)
    .bind(&req.kind)
    .bind(req.amount_minor)
    .bind(req.account_id)
    .bind(req.to_account_id)
    .bind(req.category_id)
    .bind(req.payee.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(&req.frequency)
    .bind(interval)
    .bind(req.day_of_month)
    .bind(req.last_day_of_month)
    .bind(req.start_on)
    .bind(req.end_on)
    .bind(req.max_occurrences)
    .bind(&mode)
    .bind(variable)
    .bind(first_run)
    .bind(req.remind_days.unwrap_or(3).clamp(0, 60))
    .fetch_one(&mut *tx)
    .await?;
    if let Some(sub) = &req.subscription {
        let name = sub.service_name.trim();
        if name.is_empty() {
            return Err(AppError::BadRequest("service name is required".into()));
        }
        let cycle = billing_cycle(&req.frequency, interval);
        let cancel_url = sub
            .cancel_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(u) = cancel_url {
            let low = u.to_lowercase();
            if u.len() > 500 || !(low.starts_with("https://") || low.starts_with("http://")) {
                return Err(AppError::BadRequest(
                    "the cancel link must be a web address starting with https://".into(),
                ));
            }
        }
        if sub.notes.as_deref().is_some_and(|n| n.len() > 2000) {
            return Err(AppError::BadRequest(
                "notes are too long (max 2000 characters)".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO subscriptions (user_id, rule_id, service_name, billing_cycle, trial_ends_on, cancel_url, notes, remind_days_before)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(user_id)
        .bind(rule_id)
        .bind(name)
        .bind(cycle)
        .bind(sub.trial_ends_on)
        .bind(cancel_url)
        .bind(sub.notes.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .bind(sub.remind_days_before.unwrap_or(3).clamp(0, 60))
        .execute(&mut *tx)
        .await?;
    }
    if let Some(seed) = req.from_transaction {
        let rule = sqlx::query_as::<_, Rule>(&format!("{RULE_SELECT} WHERE r.id = $1"))
            .bind(rule_id)
            .fetch_one(&mut *tx)
            .await?;
        series::link(&mut tx, &rule, seed, req.ended_on.unwrap_or(today)).await?;
        if let Some(e) = req.ended_on {
            let change = RuleChange {
                closed_on: Some(e),
                ..Default::default()
            };
            change_rule(&mut tx, user_id, rule_id, &change, today).await?;
        }
    }
    tx.commit().await?;
    Ok(rule_id)
}

async fn load_rule(state: &AppState, user_id: Uuid, id: Uuid) -> AppResult<Rule> {
    let sql = format!("{RULE_SELECT} WHERE r.id = $1 AND r.user_id = $2");
    Ok(sqlx::query_as::<_, Rule>(&sql)
        .bind(id)
        .bind(user_id)
        .fetch_one(&state.db)
        .await?)
}

/// One date still to come: skipped, or with an amount of its own, if it was changed by itself.
#[derive(Clone, Serialize)]
pub(crate) struct Coming {
    pub date: NaiveDate,
    pub amount_minor: i64,
    pub skipped: bool,
}

/// How many dates ahead can be changed one by one from the list.
const COMING: usize = 12;

/// The next dates of every active rule, in order.
pub(crate) async fn coming(
    state: &AppState,
    user_id: Uuid,
    rules: &[Rule],
) -> AppResult<HashMap<Uuid, Vec<Coming>>> {
    let marks: HashMap<(Uuid, NaiveDate), (String, Option<i64>)> =
        sqlx::query_as::<_, (Uuid, NaiveDate, String, Option<i64>)>(
            "SELECT o.rule_id, o.due_on, o.status, o.amount_override
             FROM recurring_occurrences o JOIN recurring_rules r ON r.id = o.rule_id
             WHERE o.user_id = $1 AND o.due_on >= r.next_run_on AND o.status IN ('pending','skipped')",
        )
        .bind(user_id)
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .map(|(r, d, st, a)| ((r, d), (st, a)))
        .collect();
    Ok(rules
        .iter()
        .filter(|r| r.status == "active")
        .map(|r| {
            let (mut dates, mut d, mut n) = (vec![], r.next_run_on, r.occurrences_generated);
            while dates.len() < COMING && !r.finished(n, d) {
                let mark = marks.get(&(r.id, d));
                dates.push(Coming {
                    date: d,
                    amount_minor: mark.and_then(|m| m.1).unwrap_or(r.amount_minor),
                    skipped: mark.is_some_and(|m| m.0 == "skipped"),
                });
                n += 1;
                d = r.next_after(d);
            }
            (r.id, dates)
        })
        .collect())
}

/// The next date each active rule will really be paid on, leaving out the ones the user skipped.
pub(crate) async fn next_paid(
    state: &AppState,
    user_id: Uuid,
) -> AppResult<HashMap<Uuid, NaiveDate>> {
    let rules = sqlx::query_as::<_, Rule>(&format!(
        "{RULE_SELECT} WHERE r.user_id = $1 AND r.status = 'active'"
    ))
    .bind(user_id)
    .fetch_all(&state.db)
    .await?;
    Ok(coming(state, user_id, &rules)
        .await?
        .into_iter()
        .filter_map(|(id, dates)| Some((id, dates.iter().find(|c| !c.skipped)?.date)))
        .collect())
}

#[derive(Serialize)]
struct Listed {
    #[serde(flatten)]
    rule: Rule,
    coming: Vec<Coming>,
    /// It pays into an investment plan, which is where it is started again or removed.
    plan: bool,
    /// It is the EMI of a loan, which is where it is removed.
    loan: bool,
}

async fn list_rules(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<Listed>>> {
    let sql =
        format!("{RULE_SELECT} WHERE r.user_id = $1 ORDER BY r.status = 'ended', r.next_run_on");
    let rules = sqlx::query_as::<_, Rule>(&sql)
        .bind(user.id)
        .fetch_all(&state.db)
        .await?;
    let plans: Vec<Uuid> = sqlx::query_scalar(
        "SELECT rule_id FROM investment_plans WHERE user_id = $1 AND rule_id IS NOT NULL",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let loans: Vec<Uuid> =
        sqlx::query_scalar("SELECT rule_id FROM loans WHERE user_id = $1 AND rule_id IS NOT NULL")
            .bind(user.id)
            .fetch_all(&state.db)
            .await?;
    let mut dates = coming(&state, user.id, &rules).await?;
    Ok(Json(
        rules
            .into_iter()
            .map(|rule| Listed {
                coming: dates.remove(&rule.id).unwrap_or_default(),
                plan: plans.contains(&rule.id),
                loan: loans.contains(&rule.id),
                rule,
            })
            .collect(),
    ))
}

async fn create_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<NewRule>,
) -> AppResult<Json<Rule>> {
    let id = insert_rule(&state, user.id, req).await?;
    // Run the generator now so a rule starting today/in the past takes effect immediately.
    run_due(&state.db, state.cache.as_deref()).await?;
    Ok(Json(load_rule(&state, user.id, id).await?))
}

/// Changes a rule, for the payments still to come or (scope "all") as if it had been entered this way from the start.
async fn update_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<RuleChange>,
) -> AppResult<Json<Rule>> {
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let mut tx = state.db.begin().await?;
    let plan: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM investment_plans WHERE rule_id = $1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if plan && (req.kind.is_some() || req.to_account_id.is_some()) {
        return Err(AppError::BadRequest(
            "this belongs to an investment plan, so change its type under Investments".into(),
        ));
    }
    change_rule(&mut tx, user.id, id, &req, today).await?;
    tx.commit().await?;
    run_due(&state.db, state.cache.as_deref()).await?;
    Ok(Json(load_rule(&state, user.id, id).await?))
}

#[derive(Deserialize)]
struct OccurrenceEdit {
    due_on: NaiveDate,
    /// New amount for just this date.
    amount_minor: Option<i64>,
    /// Skip just this date. False without an amount puts it back to normal.
    skip: Option<bool>,
}

/// "This occurrence only" for a date that has not been generated yet: skip it or give it its own amount.
async fn edit_occurrence(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<OccurrenceEdit>,
) -> AppResult<axum::http::StatusCode> {
    let rule = load_rule(&state, user.id, id).await?;
    if rule.status != "active" {
        return Err(AppError::BadRequest(
            "only active rules can be edited per date".into(),
        ));
    }
    let skip = req.skip.unwrap_or(false);
    let normal = req.skip == Some(false) && req.amount_minor.is_none();
    if !skip
        && !normal
        && req
            .amount_minor
            .is_none_or(|a| !(1..=100_000_000_000_000).contains(&a))
    {
        return Err(AppError::BadRequest(
            "give an amount above zero for that date, or skip it".into(),
        ));
    }
    // The date must be one of this rule's upcoming scheduled dates.
    let mut d = rule.next_run_on;
    let mut found = false;
    for _ in 0..500 {
        if d == req.due_on {
            found = true;
            break;
        }
        if d > req.due_on {
            break;
        }
        d = rule.next_after(d);
    }
    if !found {
        return Err(AppError::BadRequest(
            "that date is not an upcoming occurrence of this rule".into(),
        ));
    }
    if normal {
        sqlx::query("DELETE FROM recurring_occurrences WHERE rule_id = $1 AND due_on = $2 AND transaction_id IS NULL")
            .bind(id)
            .bind(req.due_on)
            .execute(&state.db)
            .await?;
        return Ok(axum::http::StatusCode::NO_CONTENT);
    }
    let changed = sqlx::query(
        "INSERT INTO recurring_occurrences (rule_id, user_id, due_on, status, amount_override)
         VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (rule_id, due_on) DO UPDATE SET status = EXCLUDED.status, amount_override = EXCLUDED.amount_override
         WHERE recurring_occurrences.transaction_id IS NULL",
    )
    .bind(id)
    .bind(user.id)
    .bind(req.due_on)
    .bind(if skip { "skipped" } else { "pending" })
    .bind(if skip { None } else { req.amount_minor })
    .execute(&state.db)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(AppError::Conflict(
            "That occurrence has already been posted, so it can't be changed here. Edit the transaction itself instead.".into(),
        ));
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct EndQuery {
    /// Remove it altogether, for one that was a mistake. Payments already recorded stay.
    #[serde(default)]
    forget: bool,
}

async fn end_rule(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<EndQuery>,
) -> AppResult<Json<serde_json::Value>> {
    if q.forget {
        let mut tx = state.db.begin().await?;
        forget_rule(&mut tx, user.id, id).await?;
        tx.commit().await?;
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    let n =
        sqlx::query("UPDATE recurring_rules SET status = 'ended' WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .execute(&state.db)
            .await?
            .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------- Pending occurrences ----------

#[derive(Serialize, FromRow)]
struct PendingRow {
    id: Uuid,
    rule_id: Uuid,
    due_on: NaiveDate,
    kind: String,
    amount_minor: i64,
    payee: Option<String>,
    account_name: String,
    currency: String,
    category_name: Option<String>,
    variable: bool,
}

async fn list_pending(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<PendingRow>>> {
    Ok(Json(
        sqlx::query_as::<_, PendingRow>(
            "SELECT o.id, o.rule_id, o.due_on, r.kind, COALESCE(o.amount_override, r.amount_minor) AS amount_minor,
                    COALESCE(s.service_name, r.payee) AS payee, a.name AS account_name, a.currency, c.name AS category_name, r.variable
             FROM recurring_occurrences o
             JOIN recurring_rules r ON r.id = o.rule_id
             JOIN accounts a ON a.id = r.account_id
             LEFT JOIN categories c ON c.id = r.category_id
             LEFT JOIN subscriptions s ON s.rule_id = r.id
             JOIN users u ON u.id = o.user_id
             WHERE o.user_id = $1 AND o.status = 'pending'
               AND o.due_on <= (now() AT TIME ZONE u.timezone)::date
             ORDER BY o.due_on",
        )
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

#[derive(Deserialize, Default)]
struct ConfirmReq {
    amount_minor: Option<i64>,
}

async fn confirm_occurrence(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    body: Option<Json<ConfirmReq>>,
) -> AppResult<Json<serde_json::Value>> {
    let amount_override = body.and_then(|b| b.0.amount_minor);
    if amount_override.is_some_and(|a| a <= 0) {
        return Err(AppError::BadRequest(
            "amount must be greater than zero".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    let (rule_id, due, occ_amount): (Uuid, NaiveDate, Option<i64>) = sqlx::query_as(
        "SELECT rule_id, due_on, amount_override FROM recurring_occurrences WHERE id = $1 AND user_id = $2 AND status = 'pending' FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    let sql = format!("{RULE_SELECT} WHERE r.id = $1");
    let rule = sqlx::query_as::<_, Rule>(&sql)
        .bind(rule_id)
        .fetch_one(&mut *tx)
        .await?;
    // The amount typed now wins, then any amount set for this date alone, then the rule's.
    let amount = amount_override.or(occ_amount).unwrap_or(rule.amount_minor);
    // The charge may have arrived with a statement since this was generated: link it instead of adding a second one.
    if !adopt_existing(&mut tx, &rule, id, due, amount).await? {
        post_occurrence(&mut tx, &rule, id, due, amount).await?;
    }
    crate::reminders::settle(&mut tx, Some(user.id)).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn skip_occurrence(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let n = sqlx::query("UPDATE recurring_occurrences SET status = 'skipped' WHERE id = $1 AND user_id = $2 AND status = 'pending'")
        .bind(id)
        .bind(user.id)
        .execute(&state.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    crate::reminders::settle(&mut *state.db.acquire().await?, Some(user.id)).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------- Upcoming (projection) ----------

#[derive(Deserialize)]
struct UpcomingQuery {
    days: Option<i64>,
}

#[derive(Serialize)]
pub struct UpcomingItem {
    pub date: NaiveDate,
    /// None for what follows from an account or a plan instead of a rule.
    pub rule_id: Option<Uuid>,
    pub occurrence_id: Option<Uuid>,
    /// income | expense | transfer | card_bill | maturity
    pub kind: String,
    pub amount_minor: i64,
    pub label: String,
    pub account_id: Uuid,
    pub to_account_id: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub account_name: String,
    pub currency: String,
    pub pending: bool,
    /// Worked out from usual spending, for a card bill after the next one.
    pub estimate: bool,
    /// Projected balance of `account_id` right after this item.
    pub projected_balance_minor: i64,
}

async fn upcoming(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<UpcomingQuery>,
) -> AppResult<Json<Vec<UpcomingItem>>> {
    let days = q.days.unwrap_or(30).clamp(1, 366);
    let mut out = project(&state, user.id, days).await?;
    out.extend(foreseen(&state, user.id, days).await?);
    out.sort_by_key(|i| i.date);
    take_bills_off(&state, user.id, &mut out).await?;
    Ok(Json(out))
}

/// A card bill is paid from the bank, so what follows it there has that much less. Which bank follows from the last bill,
/// or from there being only one account it can come from.
async fn take_bills_off(state: &AppState, user: Uuid, items: &mut [UpcomingItem]) -> AppResult<()> {
    if items.iter().all(|i| i.kind != "card_bill") {
        return Ok(());
    }
    let payers: HashMap<Uuid, Uuid> = sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
        "SELECT c.id, COALESCE(
            (SELECT o.account_id FROM transactions t
                JOIN transactions o ON o.transfer_pair_id = t.transfer_pair_id AND o.id <> t.id AND o.deleted_at IS NULL
                JOIN accounts oa ON oa.id = o.account_id AND NOT oa.archived AND oa.currency = c.currency
             WHERE t.account_id = c.id AND t.deleted_at IS NULL AND t.transfer_dir = 'in' ORDER BY t.occurred_on DESC, t.created_at DESC LIMIT 1),
            (SELECT CASE WHEN count(*) = 1 THEN (array_agg(b.id))[1] END FROM accounts b
             WHERE b.user_id = c.user_id AND NOT b.archived AND b.type IN ('bank', 'savings') AND b.currency = c.currency))
         FROM accounts c WHERE c.user_id = $1 AND c.type = 'credit_card'",
    )
    .bind(user)
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .filter_map(|(card, bank)| Some((card, bank?)))
    .collect();
    let mut change: HashMap<Uuid, i64> = HashMap::new();
    for i in items {
        if i.kind == "card_bill" {
            if let Some(bank) = payers.get(&i.account_id) {
                *change.entry(*bank).or_default() -= i.amount_minor;
            }
            // The purchases behind an estimate are not in the card's balance.
            if !i.estimate {
                *change.entry(i.account_id).or_default() += i.amount_minor;
            }
        } else if i.kind != "maturity" {
            i.projected_balance_minor += change.get(&i.account_id).copied().unwrap_or(0);
        }
    }
    Ok(())
}

/// What is known to come without a rule: the bill of each card with a due day, and deposits that mature.
async fn foreseen(state: &AppState, user: Uuid, days: i64) -> AppResult<Vec<UpcomingItem>> {
    let (today, _) = crate::insights::today_for(state, user).await?;
    let mut out: Vec<UpcomingItem> = card_bills(state, user, today, days)
        .await?
        .into_iter()
        .map(|b| UpcomingItem {
            date: b.date,
            rule_id: None,
            occurrence_id: None,
            kind: "card_bill".into(),
            amount_minor: b.amount_minor,
            label: format!("{} bill", b.name),
            estimate: b.estimate,
            account_id: b.account_id,
            to_account_id: None,
            category_id: None,
            account_name: b.name,
            currency: b.currency,
            pending: false,
            projected_balance_minor: 0,
        })
        .collect();
    let plans: Vec<(Uuid, String, NaiveDate, String, i64)> = sqlx::query_as(&format!(
        "SELECT p.account_id, p.name, p.maturity_on, a.currency,
                (a.opening_balance_minor + COALESCE((SELECT sum({}) FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0))::bigint
         FROM investment_plans p JOIN accounts a ON a.id = p.account_id
         WHERE p.user_id = $1 AND p.closed_at IS NULL AND p.maturity_on BETWEEN $2 AND $3",
        crate::accounts::SIGNED_AMOUNT
    ))
    .bind(user)
    .bind(today)
    .bind(today + Duration::days(days))
    .fetch_all(&state.db)
    .await?;
    out.extend(plans.into_iter().filter(|p| p.4 > 0).map(
        |(account_id, name, date, currency, held)| UpcomingItem {
            date,
            rule_id: None,
            occurrence_id: None,
            kind: "maturity".into(),
            amount_minor: held,
            label: name.clone(),
            estimate: false,
            account_id,
            to_account_id: None,
            category_id: None,
            account_name: name,
            currency,
            pending: false,
            projected_balance_minor: held,
        },
    ));
    Ok(out)
}

pub(crate) struct CardBill {
    pub(crate) date: NaiveDate,
    pub(crate) account_id: Uuid,
    pub(crate) name: String,
    pub(crate) currency: String,
    pub(crate) amount_minor: i64,
    /// A bill after the next one: a month of usual spending on the card.
    pub(crate) estimate: bool,
}

/// The bills of each credit card that has a due day, for the next `days` days. A card that a repeating transfer pays is
/// left out, since that is already planned.
pub(crate) async fn card_bills(
    state: &AppState,
    user: Uuid,
    today: NaiveDate,
    days: i64,
) -> AppResult<Vec<CardBill>> {
    let cards: Vec<(Uuid, String, String, i32, i64, i64)> = sqlx::query_as(&format!(
        "SELECT a.id, a.name, a.currency, a.due_day::int,
                -(a.opening_balance_minor + COALESCE((SELECT sum({}) FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL
                    AND t.occurred_on <= $2), 0))::bigint,
                GREATEST(COALESCE((SELECT sum(CASE t.kind WHEN 'expense' THEN t.amount_minor ELSE -t.amount_minor END)
                        / LEAST(3, GREATEST(1, ($2 - min(t.occurred_on)) / 30.0))
                    FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.kind <> 'transfer'
                      AND t.occurred_on > $2 - 90 AND t.occurred_on <= $2), 0), 0)::bigint
         FROM accounts a WHERE a.user_id = $1 AND a.type = 'credit_card' AND NOT a.archived AND a.due_day IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM recurring_rules r WHERE r.to_account_id = a.id AND r.status = 'active')
         ORDER BY a.created_at",
        crate::accounts::SIGNED_AMOUNT
    ))
    .bind(user)
    .bind(today)
    .fetch_all(&state.db)
    .await?;
    let mut out = vec![];
    for (account_id, name, currency, day, owed, usual) in cards {
        let first = crate::reminders::next_day(day as u32, today);
        for n in 0..=(days / 28) as i32 {
            let date = add_months(first, n, day as u32, false);
            let amount_minor = if n == 0 { owed } else { usual };
            if date > today + Duration::days(days) || amount_minor <= 0 {
                continue;
            }
            out.push(CardBill {
                date,
                account_id,
                name: name.clone(),
                currency: currency.clone(),
                amount_minor,
                estimate: n > 0,
            });
        }
    }
    Ok(out)
}

/// Everything the user's active rules (plus pending and pre-edited dates) will do in the next `days` days.
pub async fn project(state: &AppState, user_id: Uuid, days: i64) -> AppResult<Vec<UpcomingItem>> {
    let today: NaiveDate =
        sqlx::query_scalar("SELECT (now() AT TIME ZONE timezone)::date FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.db)
            .await?;
    let horizon = today + Duration::days(days);

    let sql = format!("{RULE_SELECT} WHERE r.user_id = $1 AND r.status = 'active'");
    let rules = sqlx::query_as::<_, Rule>(&sql)
        .bind(user_id)
        .fetch_all(&state.db)
        .await?;
    let labels: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT rule_id, service_name FROM subscriptions WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .collect();
    let account_names: HashMap<Uuid, String> =
        sqlx::query_as::<_, (Uuid, String)>("SELECT id, name FROM accounts WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(&state.db)
            .await?
            .into_iter()
            .collect();

    struct Raw {
        date: NaiveDate,
        rule: Rule,
        occurrence_id: Option<Uuid>,
        amount: i64,
        pending: bool,
    }
    let mut raw: Vec<Raw> = Vec::new();

    // Already-generated items awaiting confirmation.
    let pending: Vec<(Uuid, Uuid, NaiveDate, Option<i64>)> = sqlx::query_as(
        "SELECT id, rule_id, due_on, amount_override FROM recurring_occurrences
         WHERE user_id = $1 AND status = 'pending' AND due_on <= $2",
    )
    .bind(user_id)
    .bind(today)
    .fetch_all(&state.db)
    .await?;
    // Dates edited in advance ("this occurrence only"): skipped, or carrying their own amount.
    let marks: HashMap<(Uuid, NaiveDate), (String, Option<i64>)> =
        sqlx::query_as::<_, (Uuid, NaiveDate, String, Option<i64>)>(
            "SELECT rule_id, due_on, status, amount_override FROM recurring_occurrences
         WHERE user_id = $1 AND due_on > $2 AND status IN ('pending','skipped')",
        )
        .bind(user_id)
        .bind(today)
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .map(|(r, d, st, a)| ((r, d), (st, a)))
        .collect();
    // Money already recorded for a due date (paid early, or imported) isn't still to come. The same matching as the worker
    // uses to adopt an entry, each entry standing in for one date only.
    let since = pending
        .iter()
        .map(|p| p.2)
        .chain(rules.iter().map(|r| r.next_run_on))
        .min()
        .unwrap_or(today);
    let mut paid: Vec<(Uuid, String, i64, NaiveDate)> = sqlx::query_as(
        "SELECT account_id, kind, amount_minor, occurred_on FROM transactions
         WHERE user_id = $1 AND deleted_at IS NULL AND recurring_rule_id IS NULL AND kind <> 'transfer'
           AND occurred_on BETWEEN $2::date - 3 AND $3::date + 3",
    )
    .bind(user_id)
    .bind(since)
    .bind(horizon)
    .fetch_all(&state.db)
    .await?;
    let mut already_paid = |rule: &Rule, due: NaiveDate, amount: i64| -> bool {
        let window = match_window(&rule.frequency, rule.interval_n) as i64;
        let kind = if rule.kind == "transfer" {
            "expense"
        } else {
            rule.kind.as_str()
        };
        let hit = paid
            .iter()
            .enumerate()
            .filter(|(_, p)| p.0 == rule.account_id && p.1 == kind && p.2 == amount)
            .map(|(i, p)| (i, (p.3 - due).num_days().abs()))
            .filter(|(_, gap)| *gap <= window)
            .min_by_key(|(_, gap)| *gap);
        hit.map(|(i, _)| paid.swap_remove(i)).is_some()
    };
    // Items still waiting can belong to rules that have since been paused or have ended.
    let inactive: Vec<Uuid> = pending
        .iter()
        .map(|p| p.1)
        .filter(|id| !rules.iter().any(|r| r.id == *id))
        .collect();
    let inactive = if inactive.is_empty() {
        vec![]
    } else {
        sqlx::query_as::<_, Rule>(&format!(
            "{RULE_SELECT} WHERE r.user_id = $1 AND r.id = ANY($2)"
        ))
        .bind(user_id)
        .bind(&inactive)
        .fetch_all(&state.db)
        .await?
    };
    for (occ_id, rule_id, due, over) in pending {
        let Some(rule) = rules
            .iter()
            .chain(&inactive)
            .find(|r| r.id == rule_id)
            .cloned()
        else {
            continue;
        };
        let amount = over.unwrap_or(rule.amount_minor);
        if already_paid(&rule, due, amount) {
            continue;
        }
        raw.push(Raw {
            date: due.max(today),
            rule,
            occurrence_id: Some(occ_id),
            amount,
            pending: true,
        });
    }

    // Future occurrences projected from each active rule's schedule.
    for rule in &rules {
        let mut d = rule.next_run_on;
        let mut generated = rule.occurrences_generated;
        let mut guard = 0;
        while d <= horizon
            && guard < 400
            && !rule.max_occurrences.is_some_and(|m| generated >= m)
            && !rule.end_on.is_some_and(|e| d > e)
        {
            guard += 1;
            let mark = marks.get(&(rule.id, d));
            let amount = mark.and_then(|m| m.1).unwrap_or(rule.amount_minor);
            if d >= today
                && !mark.is_some_and(|m| m.0 == "skipped")
                && !already_paid(rule, d, amount)
            {
                raw.push(Raw {
                    date: d,
                    rule: rule.clone(),
                    occurrence_id: None,
                    amount,
                    pending: false,
                });
            }
            generated += 1;
            d = rule.next_after(d);
        }
    }
    raw.sort_by_key(|r| r.date);

    let mut balances: HashMap<Uuid, i64> = crate::accounts::fetch_accounts(state, user_id, None)
        .await?
        .into_iter()
        .map(|a| (a.id, a.balance_minor))
        .collect();
    let mut out = Vec::new();
    for r in raw {
        let rule = &r.rule;
        let (delta, to_delta) = match rule.kind.as_str() {
            "income" => (r.amount, None),
            "expense" => (-r.amount, None),
            _ => (-r.amount, rule.to_account_id.map(|t| (t, r.amount))),
        };
        *balances.entry(rule.account_id).or_insert(0) += delta;
        if let Some((to, amt)) = to_delta {
            *balances.entry(to).or_insert(0) += amt;
        }
        let label = labels
            .get(&rule.id)
            .cloned()
            .or_else(|| rule.payee.clone())
            .or_else(|| rule.category_name.clone())
            .unwrap_or_else(|| match (rule.kind.as_str(), rule.to_account_id) {
                ("transfer", Some(t)) => format!(
                    "Transfer to {}",
                    account_names.get(&t).cloned().unwrap_or_default()
                ),
                (k, _) => format!("Unnamed {k}"),
            });
        out.push(UpcomingItem {
            estimate: false,
            date: r.date,
            rule_id: Some(rule.id),
            occurrence_id: r.occurrence_id,
            kind: rule.kind.clone(),
            amount_minor: r.amount,
            label,
            account_id: rule.account_id,
            to_account_id: rule.to_account_id,
            category_id: rule.category_id,
            account_name: rule.account_name.clone(),
            currency: rule.currency.clone(),
            pending: r.pending,
            projected_balance_minor: balances[&rule.account_id],
        });
    }
    Ok(out)
}

// ---------- Subscriptions ----------

#[derive(Serialize, FromRow)]
struct SubRow {
    id: Uuid,
    rule_id: Uuid,
    service_name: String,
    billing_cycle: String,
    amount_minor: i64,
    monthly_equivalent_minor: i64,
    yearly_equivalent_minor: i64,
    next_renewal_on: NaiveDate,
    trial_ends_on: Option<NaiveDate>,
    cancel_url: Option<String>,
    notes: Option<String>,
    account_name: String,
    currency: String,
    category_name: Option<String>,
    status: String,
    remind_days_before: i32,
    cancelled_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The first and last payments on record that belong to it, and how many there are.
    first_paid_on: Option<NaiveDate>,
    last_paid_on: Option<NaiveDate>,
    payments: i64,
    /// The day it stopped, for one that has ended.
    ended_on: Option<NaiveDate>,
    /// Another subscription to the same service took over, so ending this one saved nothing.
    replaced: bool,
    /// The most recent price change (REC-14).
    last_change_old_minor: Option<i64>,
    last_change_new_minor: Option<i64>,
    last_change_on: Option<NaiveDate>,
}

#[derive(Serialize)]
struct SubsResp {
    items: Vec<SubRow>,
    monthly_total_minor: i64,
    yearly_total_minor: i64,
    /// Yearly cost of the subscriptions you cancelled, in the base currency (REC-16).
    saved_yearly_total_minor: i64,
}

/// True for an ended subscription (`s`) that another one to the same service took over from, such as after a new plan.
const REPLACED: &str = "(r.status = 'ended' AND EXISTS (SELECT 1 FROM subscriptions n JOIN recurring_rules nr ON nr.id = n.rule_id
    WHERE n.user_id = s.user_id AND n.id <> s.id AND (nr.status <> 'ended' OR nr.start_on > r.start_on) AND lower(btrim(n.service_name)) = lower(btrim(s.service_name))))";

async fn list_subscriptions(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<SubsResp>> {
    let mut items = sqlx::query_as::<_, SubRow>(
        &format!("SELECT s.id, s.rule_id, s.service_name, s.billing_cycle, r.amount_minor,
            ROUND(r.amount_minor::float8 * CASE r.frequency
                WHEN 'daily' THEN 30.4375 / r.interval_n WHEN 'weekly' THEN 4.348125 / r.interval_n
                WHEN 'monthly' THEN 1.0 / r.interval_n ELSE 1.0 / (12.0 * r.interval_n) END)::bigint AS monthly_equivalent_minor,
            ROUND(r.amount_minor::float8 * CASE r.frequency
                WHEN 'daily' THEN 365.25 / r.interval_n WHEN 'weekly' THEN 52.1775 / r.interval_n
                WHEN 'monthly' THEN 12.0 / r.interval_n ELSE 1.0 / r.interval_n END)::bigint AS yearly_equivalent_minor,
            r.next_run_on AS next_renewal_on, s.trial_ends_on, s.cancel_url, s.notes, a.name AS account_name, a.currency,
            c.name AS category_name, r.status, s.remind_days_before, s.cancelled_at,
            pd.first_paid_on, pd.last_paid_on, pd.payments,
            CASE WHEN r.status = 'ended' THEN COALESCE(r.end_on, pd.last_paid_on, s.cancelled_at::date) END AS ended_on,
            {REPLACED} AS replaced,
            pc.old_minor AS last_change_old_minor, pc.new_minor AS last_change_new_minor, pc.changed_on AS last_change_on
         FROM subscriptions s
         JOIN recurring_rules r ON r.id = s.rule_id
         JOIN accounts a ON a.id = r.account_id
         LEFT JOIN categories c ON c.id = r.category_id
         LEFT JOIN LATERAL (SELECT old_minor, new_minor, changed_on FROM price_changes p WHERE p.rule_id = r.id ORDER BY changed_on DESC LIMIT 1) pc ON TRUE
         LEFT JOIN LATERAL (SELECT MIN(t.occurred_on) AS first_paid_on, MAX(t.occurred_on) AS last_paid_on, COUNT(*) AS payments
             FROM transactions t WHERE t.recurring_rule_id = r.id AND t.deleted_at IS NULL) pd ON TRUE
         WHERE s.user_id = $1 ORDER BY r.status = 'ended', r.next_run_on"),
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let next = next_paid(&state, user.id).await?;
    for s in &mut items {
        if let Some(d) = next.get(&s.rule_id) {
            s.next_renewal_on = *d;
        }
    }
    // Each rounded once from the exact figure, so a yearly plan's yearly total is its real price.
    let (monthly_total_minor, yearly_total_minor) = subscription_totals(&state, user.id).await?;
    let saved_yearly_total_minor: i64 = sqlx::query_scalar(&format!(
        "SELECT COALESCE(SUM(convert_minor(ROUND(r.amount_minor::float8 * CASE r.frequency
                WHEN 'daily' THEN 365.25 / r.interval_n WHEN 'weekly' THEN 52.1775 / r.interval_n
                WHEN 'monthly' THEN 12.0 / r.interval_n ELSE 1.0 / r.interval_n END)::bigint, a.currency, u.base_currency)), 0)::bigint
         FROM subscriptions s JOIN recurring_rules r ON r.id = s.rule_id
         JOIN accounts a ON a.id = r.account_id JOIN users u ON u.id = s.user_id
         WHERE s.user_id = $1 AND r.status = 'ended' AND NOT {REPLACED}",
    ))
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(SubsResp {
        items,
        monthly_total_minor,
        yearly_total_minor,
        saved_yearly_total_minor,
    }))
}

async fn create_subscription(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<NewRule>,
) -> AppResult<Json<Rule>> {
    if req.subscription.is_none() {
        return Err(AppError::BadRequest(
            "subscription details are required".into(),
        ));
    }
    let id = insert_rule(&state, user.id, req).await?;
    run_due(&state.db, state.cache.as_deref()).await?;
    crate::reminders::run(&state.db).await?;
    Ok(Json(load_rule(&state, user.id, id).await?))
}

#[derive(Deserialize)]
struct SubscriptionPatch {
    service_name: String,
    /// Always the full value: null clears the trial date.
    trial_ends_on: Option<NaiveDate>,
    cancel_url: Option<String>,
    notes: Option<String>,
    remind_days_before: Option<i32>,
}

/// Edits the subscription's own details. The price, schedule and account belong to its recurring item (PATCH /recurring/{rule_id}).
async fn update_subscription(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<SubscriptionPatch>,
) -> AppResult<Json<serde_json::Value>> {
    let name = req.service_name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(AppError::BadRequest(
            "give the service a name of up to 120 characters".into(),
        ));
    }
    let cancel_url = req
        .cancel_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(u) = cancel_url {
        let low = u.to_lowercase();
        if u.len() > 500 || !(low.starts_with("https://") || low.starts_with("http://")) {
            return Err(AppError::BadRequest(
                "the cancel link must be a web address starting with https://".into(),
            ));
        }
    }
    if req.notes.as_deref().is_some_and(|n| n.len() > 2000) {
        return Err(AppError::BadRequest(
            "notes are too long (max 2000 characters)".into(),
        ));
    }
    let notes = req
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let n = sqlx::query(
        "UPDATE subscriptions SET service_name = $3, trial_ends_on = $4, cancel_url = $5, notes = $6, remind_days_before = $7
         WHERE id = $1 AND user_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .bind(name)
    .bind(req.trial_ends_on)
    .bind(cancel_url)
    .bind(notes)
    .bind(req.remind_days_before.unwrap_or(3).clamp(0, 60))
    .execute(&state.db)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn cancel_subscription(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let rule_id: Uuid = sqlx::query_scalar(
        "UPDATE subscriptions SET cancelled_at = now() WHERE id = $1 AND user_id = $2 AND cancelled_at IS NULL RETURNING rule_id",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE recurring_rules SET status = 'ended' WHERE id = $1")
        .bind(rule_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Undoes a cancellation. It renews again from its next date; nothing is added for the time it was off.
async fn resume_subscription(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let mut tx = state.db.begin().await?;
    let rule_id: Uuid =
        sqlx::query_scalar("SELECT rule_id FROM subscriptions WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_one(&mut *tx)
            .await?;
    let change = RuleChange {
        status: Some("active".into()),
        ..Default::default()
    };
    change_rule(&mut tx, user.id, rule_id, &change, today).await?;
    tx.commit().await?;
    run_due(&state.db, state.cache.as_deref()).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------- Notifications ----------

#[derive(Serialize, FromRow)]
struct Notification {
    id: Uuid,
    kind: String,
    message: String,
    /// Where it leads in the app, if anywhere.
    link: Option<String>,
    read_at: Option<chrono::DateTime<chrono::Utc>>,
    created_at: chrono::DateTime<chrono::Utc>,
}

async fn list_notifications(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<Notification>>> {
    Ok(Json(
        sqlx::query_as::<_, Notification>(
            "SELECT id, kind, message, link, read_at, created_at FROM notifications WHERE user_id = $1
             ORDER BY read_at IS NOT NULL, created_at DESC LIMIT 50",
        )
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

async fn read_notification(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    sqlx::query("UPDATE notifications SET read_at = now() WHERE id = $1 AND user_id = $2 AND read_at IS NULL")
        .bind(id)
        .bind(user.id)
        .execute(&state.db)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn read_all_notifications(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    sqlx::query("UPDATE notifications SET read_at = now() WHERE user_id = $1 AND read_at IS NULL")
        .bind(user.id)
        .execute(&state.db)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/recurring", get(list_rules).post(create_rule))
        .route(
            "/recurring/{id}",
            axum::routing::patch(update_rule).delete(end_rule),
        )
        .route("/recurring/{id}/occurrences", post(edit_occurrence))
        .route("/recurring/pending", get(list_pending))
        .route("/recurring/upcoming", get(upcoming))
        .route(
            "/recurring/occurrences/{id}/confirm",
            post(confirm_occurrence),
        )
        .route("/recurring/occurrences/{id}/skip", post(skip_occurrence))
        .route(
            "/subscriptions",
            get(list_subscriptions).post(create_subscription),
        )
        .route(
            "/subscriptions/{id}",
            axum::routing::patch(update_subscription),
        )
        .route("/subscriptions/{id}/cancel", post(cancel_subscription))
        .route("/subscriptions/{id}/resume", post(resume_subscription))
        .route("/subscriptions/{id}/price-history", get(price_history))
        .route("/notifications", get(list_notifications))
        .route("/notifications/read-all", post(read_all_notifications))
        .route("/notifications/{id}/read", post(read_notification))
}

// ---------- Price history (REC-14) ----------

#[derive(Serialize, FromRow)]
struct PriceChange {
    changed_on: NaiveDate,
    old_minor: i64,
    new_minor: i64,
}

async fn price_history(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Vec<PriceChange>>> {
    Ok(Json(
        sqlx::query_as::<_, PriceChange>(
            "SELECT p.changed_on, p.old_minor, p.new_minor FROM price_changes p
             JOIN subscriptions s ON s.rule_id = p.rule_id
             WHERE s.id = $1 AND s.user_id = $2 ORDER BY p.changed_on DESC",
        )
        .bind(id)
        .bind(user.id)
        .fetch_all(&state.db)
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_run_snaps_to_anchor() {
        use super::*;
        let d = |y, m, dd| NaiveDate::from_ymd_opt(y, m, dd).unwrap();
        // Start on the 20th, due on the 5th: first run is the 5th of next month.
        assert_eq!(
            first_run_on("monthly", 5, false, d(2026, 1, 20)),
            d(2026, 2, 5)
        );
        // Start before the anchor in the same month.
        assert_eq!(
            first_run_on("monthly", 25, false, d(2026, 1, 20)),
            d(2026, 1, 25)
        );
        // Last day of month.
        assert_eq!(
            first_run_on("monthly", 1, true, d(2026, 2, 10)),
            d(2026, 2, 28)
        );
        assert_eq!(
            first_run_on("weekly", 1, false, d(2026, 2, 10)),
            d(2026, 2, 10)
        );
        assert_eq!(
            first_run_on("yearly", 15, false, d(2026, 3, 20)),
            d(2027, 3, 15)
        );
    }

    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn monthly_31st_falls_back_then_returns() {
        let feb = next_date("monthly", 1, 31, false, d(2027, 1, 31));
        assert_eq!(feb, d(2027, 2, 28));
        assert_eq!(next_date("monthly", 1, 31, false, feb), d(2027, 3, 31));
    }

    #[test]
    fn last_day_and_leap_year() {
        assert_eq!(
            next_date("monthly", 1, 1, true, d(2028, 1, 31)),
            d(2028, 2, 29)
        );
        assert_eq!(
            next_date("yearly", 1, 29, false, d(2028, 2, 29)),
            d(2029, 2, 28)
        );
    }

    #[test]
    fn weekly_and_quarterly() {
        assert_eq!(
            next_date("weekly", 2, 1, false, d(2027, 1, 1)),
            d(2027, 1, 15)
        );
        assert_eq!(
            next_date("monthly", 3, 15, false, d(2027, 11, 15)),
            d(2028, 2, 15)
        );
    }
}
