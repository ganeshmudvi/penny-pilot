//! Changing a repeating item (a recurring rule, a subscription or an investment plan) after it was set up. A change
//! applies to the payments still to come, or to all of them, as if it had been entered that way from the start.
//!
//! Payments on record come in two sorts. Those this app added from the schedule follow it: they move, change amount or
//! go when it says so. Those that really happened (they are on a statement, or the user had already entered them) are
//! never moved, re-priced or deleted. One that no longer belongs goes back to being the ordinary entry it was.

use std::collections::BTreeSet;

use chrono::{Datelike, Duration, NaiveDate};
use serde::Deserialize;
use sqlx::{Acquire, FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    error::{AppError, AppResult},
    recurring::{
        adopt_existing, billing_cycle, catch_up, double_opt, first_run_on, match_window,
        post_occurrence, Rule, RULE_SELECT,
    },
    series,
    txns::{create_txn, own_life, record_history, restore_half, NewTxn},
};

const MAX_MINOR: i64 = 100_000_000_000_000;

#[derive(Deserialize, Default, Clone)]
pub(crate) struct RuleChange {
    /// "future" (default): the payments still to come. "all": as if it had been entered this way from the start.
    pub scope: Option<String>,
    pub status: Option<String>,
    /// It has ended, and this was the day of its last payment. Everything after that day is taken back.
    pub closed_on: Option<NaiveDate>,
    pub mode: Option<String>,
    pub kind: Option<String>,
    pub amount_minor: Option<i64>,
    pub account_id: Option<Uuid>,
    pub to_account_id: Option<Uuid>,
    /// Omit to keep, null to clear. The same goes for every doubled option here.
    #[serde(default, deserialize_with = "double_opt")]
    pub category_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "double_opt")]
    pub payee: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_opt")]
    pub note: Option<Option<String>>,
    pub frequency: Option<String>,
    pub interval_n: Option<i32>,
    pub last_day_of_month: Option<bool>,
    /// The first payment. Changing it corrects the whole history, so it needs scope "all".
    pub start_on: Option<NaiveDate>,
    /// The next payment, with scope "future".
    pub next_run_on: Option<NaiveDate>,
    #[serde(default, deserialize_with = "double_opt")]
    pub end_on: Option<Option<NaiveDate>>,
    #[serde(default, deserialize_with = "double_opt")]
    pub max_occurrences: Option<Option<i32>>,
    pub variable: Option<bool>,
    pub remind_days: Option<i32>,
}

fn bad<T>(m: impl Into<String>) -> AppResult<T> {
    Err(AppError::BadRequest(m.into()))
}

fn text(v: &Option<Option<String>>, old: &Option<String>) -> Option<String> {
    match v {
        None => old.clone(),
        Some(t) => t
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

/// Days between payments, roughly.
fn period(r: &Rule) -> i64 {
    let unit = match r.frequency.as_str() {
        "daily" => 1,
        "weekly" => 7,
        "monthly" => 30,
        _ => 365,
    };
    unit * r.interval_n as i64
}

fn check(old: &Rule, new: &Rule) -> AppResult<()> {
    if !["income", "expense", "transfer"].contains(&new.kind.as_str()) {
        return bad("invalid kind");
    }
    if new.kind != "expense" && new.subscription_id.is_some() {
        return bad("a subscription is always an expense");
    }
    if !(1..=MAX_MINOR).contains(&new.amount_minor) {
        return bad("amount must be greater than zero");
    }
    if new.mode != "auto_post" && new.mode != "confirm" {
        return bad("invalid mode");
    }
    if !["daily", "weekly", "monthly", "yearly"].contains(&new.frequency.as_str()) {
        return bad("invalid frequency");
    }
    if !(1..=365).contains(&new.interval_n) {
        return bad("interval must be between 1 and 365");
    }
    if new.max_occurrences.is_some_and(|m| m < 1) {
        return bad("it has to happen at least once");
    }
    let latest = chrono::Utc::now().date_naive() + Duration::days(3660);
    let earliest = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or(NaiveDate::MIN);
    if new.start_on != old.start_on && !(earliest..=latest).contains(&new.start_on) {
        return bad("the start date must be between 1970 and ten years from now");
    }
    if new.end_on != old.end_on {
        if new
            .end_on
            .is_some_and(|e| e < new.start_on.min(new.first_on))
        {
            return bad("the end date can't be before the start date");
        }
        if new.end_on.is_some_and(|e| e > latest) {
            return bad("the end date must be within ten years from now");
        }
    }
    Ok(())
}

/// The accounts and category must be ones a real entry could use.
async fn check_entry(conn: &mut PgConnection, user_id: Uuid, r: &Rule) -> AppResult<()> {
    let mut sp = conn.begin().await?;
    let probe = NewTxn {
        kind: r.kind.clone(),
        amount_minor: r.amount_minor,
        account_id: r.account_id,
        to_account_id: r.to_account_id,
        category_id: r.category_id,
        occurred_on: r.start_on,
        payee: r.payee.clone(),
        note: r.note.clone(),
        tags: vec![],
        splits: vec![],
        recurring_rule_id: None,
        idempotency_key: None,
    };
    create_txn(&mut sp, user_id, &probe).await?;
    sp.rollback().await?;
    Ok(())
}

async fn save(conn: &mut PgConnection, r: &Rule) -> AppResult<()> {
    sqlx::query(
        "UPDATE recurring_rules SET kind = $2, amount_minor = $3, account_id = $4, to_account_id = $5, category_id = $6,
            payee = $7, note = $8, frequency = $9, interval_n = $10, day_of_month = $11, last_day_of_month = $12,
            start_on = $13, end_on = $14, max_occurrences = $15, occurrences_generated = $16, next_run_on = $17,
            mode = $18, status = $19, variable = $20, remind_days = $21 WHERE id = $1",
    )
    .bind(r.id)
    .bind(&r.kind)
    .bind(r.amount_minor)
    .bind(r.account_id)
    .bind(r.to_account_id)
    .bind(r.category_id)
    .bind(&r.payee)
    .bind(&r.note)
    .bind(&r.frequency)
    .bind(r.interval_n)
    .bind(r.day_of_month)
    .bind(r.last_day_of_month)
    .bind(r.start_on)
    .bind(r.end_on)
    .bind(r.max_occurrences)
    .bind(r.occurrences_generated)
    .bind(r.next_run_on)
    .bind(&r.mode)
    .bind(&r.status)
    .bind(r.variable)
    .bind(r.remind_days)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE subscriptions SET billing_cycle = $2 WHERE rule_id = $1")
        .bind(r.id)
        .bind(billing_cycle(&r.frequency, r.interval_n))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn lock(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> AppResult<Rule> {
    sqlx::query_as::<_, Rule>(&format!(
        "{RULE_SELECT} WHERE r.id = $1 AND r.user_id = $2 FOR UPDATE OF r"
    ))
    .bind(id)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)
}

/// Applies a change to a rule. Everything is checked before the first write, and the caller commits.
pub(crate) async fn change_rule(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
    ch: &RuleChange,
    today: NaiveDate,
) -> AppResult<()> {
    let mut old = lock(conn, user_id, id).await?;
    if let Some(last) = ch.closed_on {
        if last > today {
            return bad("the last payment can't be in the future. Set an end date instead");
        }
        // One set up from its next payment on may have payments on record that it doesn't know of.
        series::gather(conn, &old, last).await?;
        old = lock(conn, user_id, id).await?;
        if last < old.first_on && ch.start_on.is_none_or(|s| s > last) {
            // None at all, so its life is as long as the user says.
            old.start_on = last;
            old.first_on = last;
        }
    }
    let all = ch.closed_on.is_some()
        || match ch.scope.as_deref() {
            None | Some("future") => false,
            Some("all") => true,
            _ => return bad("scope must be future or all"),
        };
    let old = old;
    let mut new = old.clone();
    if let Some(k) = &ch.kind {
        new.kind = k.clone();
    }
    new.amount_minor = ch.amount_minor.unwrap_or(old.amount_minor);
    new.account_id = ch.account_id.unwrap_or(old.account_id);
    new.to_account_id = if new.kind == "transfer" {
        ch.to_account_id.or(old.to_account_id)
    } else {
        None
    };
    new.category_id = if new.kind == "transfer" {
        None
    } else {
        ch.category_id.unwrap_or(old.category_id)
    };
    new.payee = text(&ch.payee, &old.payee);
    new.note = text(&ch.note, &old.note);
    new.variable = ch.variable.unwrap_or(old.variable);
    new.remind_days = ch.remind_days.unwrap_or(old.remind_days).clamp(0, 60);
    // An estimate can't post by itself: someone has to enter the real amount.
    new.mode = if new.variable {
        "confirm".into()
    } else {
        ch.mode.clone().unwrap_or_else(|| old.mode.clone())
    };
    if let Some(f) = &ch.frequency {
        new.frequency = f.clone();
    }
    new.interval_n = ch.interval_n.unwrap_or(old.interval_n);
    new.last_day_of_month = ch.last_day_of_month.unwrap_or(old.last_day_of_month);
    new.end_on = ch.end_on.unwrap_or(old.end_on);
    new.max_occurrences = ch.max_occurrences.unwrap_or(old.max_occurrences);
    if ch.closed_on.is_some() {
        (new.end_on, new.max_occurrences) = (ch.closed_on, None);
    }

    let rhythm = new.frequency != old.frequency
        || new.interval_n != old.interval_n
        || new.last_day_of_month != old.last_day_of_month;
    let moved = ch.start_on.filter(|s| *s != old.first_on);
    let next = ch.next_run_on.filter(|n| *n != old.next_run_on);
    if moved.is_some() && !all {
        return bad("changing the first date corrects every payment, so choose “Everything”");
    }
    if next.is_some() && all {
        return bad("with “Everything”, the next date follows from the first one");
    }
    let relayout = all && (moved.is_some() || rhythm);
    if let Some(s) = moved {
        new.start_on = s;
        new.first_on = s;
        new.day_of_month = None;
    } else if relayout {
        new.day_of_month = Some(old.anchor() as i32);
        new.start_on = old.first_on;
    }
    check(&old, &new)?;
    if next.is_some_and(|n| n < today) {
        return bad(
            "the next date can't be in the past. To correct earlier payments, choose “Everything”",
        );
    }
    if next.is_some_and(|n| n > today + Duration::days(3660)) {
        return bad("the next date must be within ten years from now");
    }
    if (new.kind != old.kind)
        || new.account_id != old.account_id
        || new.to_account_id != old.to_account_id
        || (new.category_id != old.category_id && new.category_id.is_some())
    {
        check_entry(conn, user_id, &new).await?;
    }
    new.currency = sqlx::query_scalar("SELECT currency FROM accounts WHERE id = $1")
        .bind(new.account_id)
        .fetch_one(&mut *conn)
        .await?;

    // Ended because it ran its course, rather than because the user stopped it.
    let ran_out = old.status == "ended" && old.finished(old.occurrences_generated, old.next_run_on);
    if all {
        rewrite_labels(conn, user_id, &old, &new).await?;
        correct(conn, user_id, &old, &mut new, relayout, ran_out, today).await?;
        if let Some(last) = ch.closed_on {
            while new.next_run_on <= last {
                new.next_run_on = new.next_after(new.next_run_on);
            }
            new.status = "ended".into();
            save(conn, &new).await?;
            sqlx::query(
                "UPDATE subscriptions SET cancelled_at = $2::date::timestamptz WHERE rule_id = $1",
            )
            .bind(id)
            .bind(last)
            .execute(&mut *conn)
            .await?;
        }
    } else {
        if next.is_some() || rhythm {
            let from = next.unwrap_or(old.next_run_on);
            new.day_of_month = Some(from.day() as i32);
            new.next_run_on = first_run_on(&new.frequency, from.day(), new.last_day_of_month, from);
            // Dates set aside one by one belonged to the old schedule.
            sqlx::query(
                "DELETE FROM recurring_occurrences WHERE rule_id = $1 AND due_on >= $2 AND transaction_id IS NULL",
            )
            .bind(id)
            .bind(old.next_run_on)
            .execute(&mut *conn)
            .await?;
        }
        let done = new.finished(new.occurrences_generated, new.next_run_on);
        if ran_out && !done {
            // Its end was moved on, so it carries on from where it stopped.
            new.status = "active".into();
        } else if done && old.status != "ended" {
            new.status = "ended".into();
        }
        save(conn, &new).await?;
    }
    if old.status == "ended" && new.status == "active" {
        reopen(conn, id).await?;
    }
    if let Some(s) = &ch.status {
        set_status(conn, id, s, today).await?;
    }
    Ok(())
}

/// It runs again, so it is no longer cancelled or closed.
async fn reopen(conn: &mut PgConnection, id: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE subscriptions SET cancelled_at = NULL WHERE rule_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("UPDATE investment_plans SET closed_at = NULL WHERE rule_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Pauses, resumes or ends. Resuming skips what was missed instead of filling it in.
async fn set_status(
    conn: &mut PgConnection,
    id: Uuid,
    to: &str,
    today: NaiveDate,
) -> AppResult<()> {
    let mut r = sqlx::query_as::<_, Rule>(&format!("{RULE_SELECT} WHERE r.id = $1"))
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
    match (r.status.as_str(), to) {
        (cur, new) if cur == new => return Ok(()),
        ("active", "paused") | (_, "ended") => {}
        (_, "active") => {
            // Starting it again means its old end no longer holds.
            r.end_on = r.end_on.filter(|e| *e >= today);
            let mut guard = 0;
            while r.next_run_on < today && guard < 20_000 {
                r.next_run_on = r.next_after(r.next_run_on);
                guard += 1;
            }
            if r.finished(r.occurrences_generated, r.next_run_on) {
                return bad(
                    "it has already reached its end. Change when it ends, then start it again",
                );
            }
            reopen(conn, id).await?;
        }
        _ => return bad("invalid status change"),
    }
    r.status = to.into();
    save(conn, &r).await
}

/// The name, note and category of payments already recorded, where they changed.
async fn rewrite_labels(
    conn: &mut PgConnection,
    user_id: Uuid,
    old: &Rule,
    new: &Rule,
) -> AppResult<()> {
    let (payee, note, category) = (
        new.payee != old.payee,
        new.note != old.note,
        new.category_id != old.category_id && new.kind == old.kind,
    );
    if !(payee || note || category) {
        return Ok(());
    }
    // Keep the audit trail: snapshot each entry before it is rewritten.
    sqlx::query(
        "INSERT INTO transaction_history (transaction_id, user_id, action, snapshot)
         SELECT id, user_id, 'rule_edit', to_jsonb(t) FROM transactions t
         WHERE recurring_rule_id = $1 AND user_id = $2 AND deleted_at IS NULL",
    )
    .bind(old.id)
    .bind(user_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE transactions t SET payee = CASE WHEN $3 THEN $4 ELSE payee END, note = CASE WHEN $5 THEN $6 ELSE note END,
            category_id = CASE WHEN $7 AND kind <> 'transfer'
                AND NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id) THEN $8 ELSE category_id END,
            updated_at = now()
         WHERE recurring_rule_id = $1 AND user_id = $2 AND deleted_at IS NULL",
    )
    .bind(old.id)
    .bind(user_id)
    .bind(payee)
    .bind(&new.payee)
    .bind(note)
    .bind(&new.note)
    .bind(category)
    .bind(new.category_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[derive(FromRow, Clone)]
struct Occ {
    id: Uuid,
    due_on: NaiveDate,
    txn: Option<Uuid>,
    occurred_on: Option<NaiveDate>,
    amount: Option<i64>,
    account: Option<Uuid>,
    /// Added by this app from the schedule, and not seen on any statement since.
    made_here: Option<bool>,
    /// Nothing was paid that time, as opposed to a payment the user deleted.
    passed: bool,
}

impl Occ {
    fn real(&self) -> bool {
        self.txn.is_some() && self.made_here == Some(false)
    }
    /// The day it stands for: when the money moved, for a payment that really happened.
    fn day(&self) -> NaiveDate {
        match self.occurred_on {
            Some(d) if self.real() => d,
            _ => self.due_on,
        }
    }
}

async fn occurrences(conn: &mut PgConnection, rule: Uuid) -> AppResult<Vec<Occ>> {
    Ok(sqlx::query_as(
        "SELECT o.id, o.due_on, t.id AS txn, t.occurred_on, t.amount_minor AS amount, t.account_id AS account,
                (COALESCE(t.idempotency_key LIKE 'rec:%', FALSE) AND NOT EXISTS (
                    SELECT 1 FROM transactions h
                    JOIN import_rows ir ON h.id IN (ir.matched_txn_id, ir.linked_txn_id)
                    JOIN import_batches b ON b.id = ir.batch_id AND b.status = 'committed'
                    WHERE h.id = t.id OR h.transfer_pair_id = t.transfer_pair_id)) AS made_here,
                (o.status = 'skipped' AND NOT EXISTS (SELECT 1 FROM transactions d WHERE d.deleted_at IS NOT NULL
                    AND d.user_id = o.user_id AND d.idempotency_key = 'rec:' || o.rule_id || ':' || o.due_on)) AS passed
         FROM recurring_occurrences o
         LEFT JOIN transactions t ON t.id = o.transaction_id AND t.deleted_at IS NULL
         WHERE o.rule_id = $1 ORDER BY o.due_on",
    )
    .bind(rule)
    .fetch_all(&mut *conn)
    .await?)
}

/// Takes a payment out of its rule. A real one becomes the ordinary entry it was; one made from the schedule goes.
async fn take_out(conn: &mut PgConnection, txn: Uuid, made_here: bool) -> AppResult<()> {
    let halves: Vec<(Uuid, bool, bool)> = sqlx::query_as(&format!(
        "SELECT h.id, h.transfer_pair_id IS NOT NULL, {} FROM transactions h
         WHERE h.deleted_at IS NULL AND (h.id = $1 OR h.transfer_pair_id = (SELECT transfer_pair_id FROM transactions WHERE id = $1))",
        own_life("h")
    ))
    .bind(txn)
    .fetch_all(&mut *conn)
    .await?;
    for (id, transfer, own) in halves {
        let stays = if transfer { own } else { !made_here };
        if stays {
            if transfer {
                restore_half(conn, id).await?;
            }
            sqlx::query("UPDATE transactions SET recurring_rule_id = NULL, idempotency_key = NULL WHERE id = $1")
                .bind(id)
                .execute(&mut *conn)
                .await?;
        } else {
            sqlx::query("UPDATE transactions SET deleted_at = now(), updated_at = now(), idempotency_key = NULL WHERE id = $1")
                .bind(id)
                .execute(&mut *conn)
                .await?;
            // Not something the user deleted, so it isn't offered for restoring.
            record_history(conn, id, "rule_delete").await?;
        }
    }
    Ok(())
}

/// The new schedule's dates up to `until`.
fn dates(r: &Rule, until: NaiveDate) -> Vec<NaiveDate> {
    let mut d = first_run_on(&r.frequency, r.anchor(), r.last_day_of_month, r.start_on);
    let mut out = vec![];
    while d <= until
        && r.end_on.is_none_or(|e| d <= e)
        && r.max_occurrences.is_none_or(|m| (out.len() as i32) < m)
        && out.len() < 20_000
    {
        out.push(d);
        d = r.next_after(d);
    }
    out
}

/// Gives each occurrence its date on the new schedule: the same one if it is there, or else the nearest free one.
fn pair(
    occs: &[Occ],
    wanted: &[NaiveDate],
    reach: i64,
    until: NaiveDate,
) -> Vec<Option<NaiveDate>> {
    let mut free: BTreeSet<NaiveDate> = wanted.iter().copied().collect();
    let mut out: Vec<Option<NaiveDate>> = occs
        .iter()
        .map(|o| free.remove(&o.due_on).then_some(o.due_on))
        .collect();
    // Payments first, then the times nothing was paid. One still waiting for an answer is asked about afresh.
    for paid in [true, false] {
        for (o, slot) in occs.iter().zip(out.iter_mut()) {
            if slot.is_some() || o.txn.is_some() != paid || !(paid || o.passed) {
                continue;
            }
            let day = o.day();
            let (from, to) = (
                day - Duration::days(reach),
                until.min(day + Duration::days(reach)),
            );
            if from > to {
                continue;
            }
            let near = free
                .range(from..=to)
                .min_by_key(|d| (**d - day).num_days().abs())
                .copied();
            if let Some(d) = near {
                free.remove(&d);
                *slot = Some(d);
            }
        }
    }
    out
}

/// Makes the payments on record what they would have been had `new` been the rule all along.
async fn correct(
    conn: &mut PgConnection,
    user_id: Uuid,
    old: &Rule,
    new: &mut Rule,
    relayout: bool,
    ran_out: bool,
    today: NaiveDate,
) -> AppResult<()> {
    let occs = occurrences(conn, old.id).await?;
    let running = old.status == "active" || ran_out;
    // A stopped or paused one is corrected up to where it stopped.
    let until = if running {
        today
    } else {
        today.min(old.next_run_on - Duration::days(1))
    };
    let last_known = occs.iter().map(|o| o.due_on).max().unwrap_or(until);
    let wanted: Vec<NaiveDate> = if relayout {
        dates(new, until.max(last_known))
    } else {
        let mut d: Vec<NaiveDate> = occs
            .iter()
            // One due by the end but paid after it isn't part of it.
            .filter(|o| !o.real() || new.end_on.is_none_or(|e| o.day() <= e))
            .map(|o| o.due_on)
            .filter(|d| new.end_on.is_none_or(|e| *d <= e))
            .collect();
        // A payment that really happened counts by its own day, which can be a little before the day it was due.
        d.extend(
            occs.iter()
                .filter(|o| o.real() && new.end_on.is_some_and(|e| o.due_on > e && o.day() <= e))
                .map(|o| o.due_on),
        );
        d.sort_unstable();
        if let Some(m) = new.max_occurrences {
            d.truncate(m as usize);
        }
        d
    };
    let window = Duration::days(match_window(&new.frequency, new.interval_n) as i64);
    let mut slots = pair(&occs, &wanted, period(old).min(period(new)) / 2, until);
    let changed_place = new.kind != old.kind
        || new.account_id != old.account_id
        || new.to_account_id != old.to_account_id;
    if relayout {
        for (o, slot) in occs.iter().zip(slots.iter_mut()) {
            // The user says it began after this one.
            if o.real() && o.day() < new.start_on - window {
                *slot = None;
            }
        }
    }

    // Free the keys first: a payment may take a date another one had. They still show who made the entry.
    sqlx::query("UPDATE transactions SET idempotency_key = 'rec:moving:' || id WHERE recurring_rule_id = $1 AND idempotency_key LIKE 'rec:%'")
        .bind(old.id)
        .execute(&mut *conn)
        .await?;
    let (mut keep, mut trimmed) = (vec![], vec![]);
    for (o, slot) in occs.iter().zip(&slots) {
        if let Some(d) = slot {
            keep.push((o.clone(), *d));
            continue;
        }
        // Real payments off the rhythm (an extra one, say) stay, as long as they are within its life.
        let belongs = o.real()
            && relayout
            && !changed_place
            && o.day() >= new.start_on
            && new.end_on.is_none_or(|e| o.day() <= e)
            && new.max_occurrences.is_none();
        if belongs {
            continue;
        }
        if let Some(t) = o.txn {
            take_out(conn, t, !o.real()).await?;
        }
        sqlx::query("DELETE FROM recurring_occurrences WHERE id = $1")
            .bind(o.id)
            .execute(&mut *conn)
            .await?;
        trimmed.push(o.due_on);
    }
    // In two steps, since two of them can swap dates.
    for step in 0..2 {
        for (o, d) in keep.iter().filter(|(o, d)| o.due_on != *d) {
            let to = if step == 0 {
                *d - Duration::days(1_000_000)
            } else {
                *d
            };
            sqlx::query("UPDATE recurring_occurrences SET due_on = $2 WHERE id = $1")
                .bind(o.id)
                .bind(to)
                .execute(&mut *conn)
                .await?;
        }
    }

    // A plan made from payments already recorded has none for a month nobody paid, and none is made up now.
    let quiet = |d: NaiveDate| d >= old.first_on && d < old.start_on;
    for (o, d) in &keep {
        let Some(t) = o.txn else { continue };
        let misplaced = changed_place
            && (o.account != Some(new.account_id)
                || new.kind != old.kind
                || new.to_account_id != old.to_account_id);
        if o.real() {
            let far = (o.day() - *d).abs() > window;
            if misplaced {
                take_out(conn, t, false).await?;
                fill(conn, new, o.id, *d, quiet(*d)).await?;
            } else if far && o.due_on != *d {
                // Another recorded payment may fit the corrected date better.
                if adopt_existing(conn, new, o.id, *d, new.amount_minor).await? {
                    take_out(conn, t, false).await?;
                }
            }
            continue;
        }
        let amount = if new.amount_minor != old.amount_minor || new.currency != old.currency {
            new.amount_minor
        } else {
            o.amount.unwrap_or(new.amount_minor)
        };
        let same = !changed_place && o.due_on == *d && o.amount == Some(amount);
        if !same {
            // What it stood in for may be on record by now, at the right date or amount.
            if adopt_existing(conn, new, o.id, *d, amount).await? {
                take_out(conn, t, true).await?;
                continue;
            }
            if (new.kind == "transfer") != (old.kind == "transfer") {
                take_out(conn, t, true).await?;
                post_occurrence(conn, new, o.id, *d, amount).await?;
                continue;
            }
        }
        // One whose date the user set by hand keeps it.
        let on = match o.occurred_on {
            Some(x) if x != o.due_on => x,
            _ => *d,
        };
        rewrite(conn, new, t, on, amount, same).await?;
        sqlx::query("UPDATE transactions SET idempotency_key = $2 WHERE id = $1")
            .bind(t)
            .bind(format!("rec:{}:{}", new.id, d))
            .execute(&mut *conn)
            .await?;
    }
    sqlx::query("UPDATE transactions SET idempotency_key = NULL WHERE recurring_rule_id = $1 AND idempotency_key LIKE 'rec:moving:%'")
        .bind(old.id)
        .execute(&mut *conn)
        .await?;
    if relayout {
        let have: BTreeSet<NaiveDate> = keep.iter().map(|k| k.1).collect();
        for d in wanted.iter().filter(|d| quiet(**d) && !have.contains(d)) {
            let occ: Option<Uuid> = sqlx::query_scalar(
                "INSERT INTO recurring_occurrences (rule_id, user_id, due_on) VALUES ($1,$2,$3)
                 ON CONFLICT (rule_id, due_on) DO NOTHING RETURNING id",
            )
            .bind(new.id)
            .bind(user_id)
            .bind(d)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(occ) = occ {
                fill(conn, new, occ, *d, true).await?;
            }
        }
        new.next_run_on = first_run_on(
            &new.frequency,
            new.anchor(),
            new.last_day_of_month,
            new.start_on,
        );
        new.occurrences_generated = 0;
    } else if let Some(first) = trimmed.iter().min() {
        // It would carry on from here if its end were moved again.
        new.next_run_on = *first;
        new.occurrences_generated = (new.occurrences_generated - trimmed.len() as i32).max(0);
    }
    if new.amount_minor != old.amount_minor {
        sqlx::query("SELECT rebalance_splits($1)")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
    }

    let stopped = new.status.clone();
    new.status = if new.finished(new.occurrences_generated, new.next_run_on) {
        "ended".into()
    } else {
        "active".into()
    };
    save(conn, new).await?;
    let mut left = 0;
    while new.status == "active" && new.next_run_on <= until && left < 20 {
        catch_up(conn, new, until).await?;
        left += 1;
    }
    if !running && new.status == "active" {
        new.status = stopped;
    }
    save(conn, new).await?;
    if new.amount_minor != old.amount_minor || relayout {
        // It cost this all along, so there was no price change.
        sqlx::query("DELETE FROM price_changes WHERE rule_id = $1")
            .bind(new.id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Finds the payment for a date that has none, or records one unless only real ones count.
async fn fill(
    conn: &mut PgConnection,
    rule: &Rule,
    occ: Uuid,
    due: NaiveDate,
    only_real: bool,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE recurring_occurrences SET status = 'pending', transaction_id = NULL WHERE id = $1",
    )
    .bind(occ)
    .execute(&mut *conn)
    .await?;
    if adopt_existing(conn, rule, occ, due, rule.amount_minor).await? {
        return Ok(());
    }
    if only_real {
        sqlx::query("UPDATE recurring_occurrences SET status = 'skipped' WHERE id = $1")
            .bind(occ)
            .execute(&mut *conn)
            .await?;
    } else if rule.mode == "auto_post" {
        post_occurrence(conn, rule, occ, due, rule.amount_minor).await?;
    }
    Ok(())
}

/// Moves a payment made from the schedule to where the corrected rule puts it, keeping its tags, notes and so on.
async fn rewrite(
    conn: &mut PgConnection,
    r: &Rule,
    txn: Uuid,
    on: NaiveDate,
    amount: i64,
    same: bool,
) -> AppResult<()> {
    if same {
        return Ok(());
    }
    let (was_on, was_at): (NaiveDate, Uuid) =
        sqlx::query_as("SELECT occurred_on, account_id FROM transactions WHERE id = $1")
            .bind(txn)
            .fetch_one(&mut *conn)
            .await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE transactions t SET occurred_on = $2, amount_minor = $3, currency = $4, updated_at = now(),
            kind = CASE WHEN t.kind = 'transfer' THEN t.kind ELSE $5 END,
            category_id = CASE WHEN t.kind = 'transfer' OR t.kind = $5 THEN t.category_id ELSE $6 END,
            account_id = CASE WHEN t.transfer_dir = 'in' THEN COALESCE($8, t.account_id) ELSE $7 END
         WHERE t.deleted_at IS NULL AND (t.id = $1 OR t.transfer_pair_id = (SELECT transfer_pair_id FROM transactions WHERE id = $1))
         RETURNING t.id",
    )
    .bind(txn)
    .bind(on)
    .bind(amount)
    .bind(&r.currency)
    .bind(&r.kind)
    .bind(r.category_id)
    .bind(r.account_id)
    .bind(r.to_account_id)
    .fetch_all(&mut *conn)
    .await?;
    for id in ids {
        record_history(conn, id, "rule_edit").await?;
    }
    if (was_on, was_at) != (on, r.account_id) {
        crate::unconfirmed::judge(conn, txn).await?;
    }
    Ok(())
}

/// Removes a rule that was a mistake, with its subscription. Payments already recorded stay, on their own.
pub(crate) async fn forget_rule(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> AppResult<()> {
    lock(conn, user_id, id).await?;
    let plan: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM investment_plans WHERE rule_id = $1)")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    if plan {
        return Err(AppError::Conflict(
            "This belongs to an investment plan. Delete the plan under Investments instead.".into(),
        ));
    }
    let loan: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM loans WHERE rule_id = $1)")
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
    if loan {
        return Err(AppError::Conflict(
            "This is the EMI of a loan. Delete the loan under Loans instead.".into(),
        ));
    }
    sqlx::query("UPDATE transactions SET recurring_rule_id = NULL, idempotency_key = NULL WHERE recurring_rule_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM recurring_rules WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Takes back everything a plan's rule recorded: what it added goes, what really happened is ordinary spending again.
pub(crate) async fn undo_rule(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> AppResult<()> {
    lock(conn, user_id, id).await?;
    for o in occurrences(conn, id).await? {
        if let Some(t) = o.txn {
            take_out(conn, t, !o.real()).await?;
        }
    }
    sqlx::query("DELETE FROM recurring_rules WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
