//! Loans. A loan owns an account (created with it) whose balance is what is still owed, below zero. The EMI is a
//! repeating transfer into that account, which is one entry on the bank's side, as on its statement. The interest of each
//! month is an expense on the loan account. So only the interest is spending, and the rest of an EMI pays the loan off.
//!
//! A loan starts here from what is owed today. EMIs paid before that stay what they were.

use axum::{
    extract::{Path, Query, State},
    routing::{get, patch, post},
    Json, Router,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    accounts::{check_opening, SIGNED_AMOUNT},
    auth::AuthUser,
    corrections::{change_rule, undo_rule, RuleChange},
    error::{AppError, AppResult},
    recurring::{add_months, adopt_past_transfers, double_opt, insert_rule, run_due, NewRule},
    reminders::written,
    txns::{create_txn, NewTxn},
    AppState,
};

const MAX_MINOR: i64 = 100_000_000_000_000;
/// A loan that takes longer than this is never paid off.
const LONGEST: usize = 1200;

/// One month's interest on what is owed.
fn interest(owed: i64, rate_milli: i32) -> i64 {
    ((owed as i128 * rate_milli as i128 + 600_000) / 1_200_000) as i64
}

#[derive(Serialize, Clone, PartialEq, Debug)]
struct Instalment {
    on: NaiveDate,
    pays_minor: i64,
    interest_minor: i64,
    principal_minor: i64,
    /// Still owed after it.
    left_minor: i64,
}

/// The EMIs still to come. None if the EMI doesn't cover the interest, so that the loan would never end.
fn schedule(owed: i64, rate_milli: i32, emi: i64, next: NaiveDate) -> Option<Vec<Instalment>> {
    use chrono::Datelike;
    let (mut left, mut out) = (owed, vec![]);
    while left > 0 {
        let i = interest(left, rate_milli);
        if emi <= i || out.len() >= LONGEST {
            return None;
        }
        let pays = emi.min(left + i);
        left = left + i - pays;
        out.push(Instalment {
            on: add_months(next, out.len() as i32, next.day(), false),
            pays_minor: pays,
            interest_minor: i,
            principal_minor: pays - i,
            left_minor: left,
        });
    }
    Some(out)
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    name: String,
    account_id: Uuid,
    rule_id: Option<Uuid>,
    currency: String,
    digits: i32,
    rate_milli: i32,
    borrowed_minor: Option<i64>,
    notes: Option<String>,
    closed: bool,
    owed: i64,
    interest_paid: i64,
    emi: Option<i64>,
    next_on: Option<NaiveDate>,
    from_account_id: Option<Uuid>,
    from_account_name: Option<String>,
    today: NaiveDate,
}

fn select() -> String {
    format!(
        "SELECT l.id, a.name, l.account_id, l.rule_id, a.currency, cu.minor_digits::int AS digits, l.rate_milli, l.borrowed_minor, l.notes,
                l.closed_at IS NOT NULL AS closed,
                -(a.opening_balance_minor + COALESCE((SELECT sum({SIGNED_AMOUNT}) FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0))::bigint AS owed,
                COALESCE((SELECT sum(i.amount_minor) FROM transactions i WHERE i.account_id = a.id AND i.deleted_at IS NULL AND i.kind = 'expense'), 0)::bigint AS interest_paid,
                r.amount_minor AS emi, CASE WHEN r.status = 'active' THEN r.next_run_on END AS next_on,
                r.account_id AS from_account_id, fa.name AS from_account_name, (now() AT TIME ZONE u.timezone)::date AS today
         FROM loans l JOIN accounts a ON a.id = l.account_id JOIN users u ON u.id = l.user_id JOIN currencies cu ON cu.code = a.currency
         LEFT JOIN recurring_rules r ON r.id = l.rule_id LEFT JOIN accounts fa ON fa.id = r.account_id"
    )
}

#[derive(Serialize)]
struct LoanOut {
    id: Uuid,
    name: String,
    account_id: Uuid,
    rule_id: Option<Uuid>,
    currency: String,
    notes: Option<String>,
    /// Percent a year.
    annual_rate: f64,
    borrowed_minor: Option<i64>,
    owed_minor: i64,
    /// Interest recorded here since the loan was added.
    interest_paid_minor: i64,
    emi_minor: Option<i64>,
    next_emi_on: Option<NaiveDate>,
    from_account_id: Option<Uuid>,
    from_account_name: Option<String>,
    /// EMIs left, the day of the last one, and the interest still to pay. None when the EMI doesn't cover the interest.
    emis_left: Option<usize>,
    ends_on: Option<NaiveDate>,
    interest_left_minor: Option<i64>,
    /// active | closed
    status: &'static str,
}

impl From<Row> for LoanOut {
    fn from(r: Row) -> Self {
        let plan = match (r.emi, r.next_on) {
            (Some(emi), Some(next)) => schedule(r.owed, r.rate_milli, emi, next),
            _ => None,
        };
        LoanOut {
            emis_left: plan.as_ref().map(Vec::len),
            ends_on: plan.as_ref().and_then(|p| p.last()).map(|i| i.on),
            interest_left_minor: plan
                .as_ref()
                .map(|p| p.iter().map(|i| i.interest_minor).sum()),
            id: r.id,
            name: r.name,
            account_id: r.account_id,
            rule_id: r.rule_id,
            currency: r.currency,
            notes: r.notes,
            annual_rate: r.rate_milli as f64 / 1000.0,
            borrowed_minor: r.borrowed_minor,
            owed_minor: r.owed,
            interest_paid_minor: r.interest_paid,
            emi_minor: r.emi,
            next_emi_on: r.next_on,
            from_account_id: r.from_account_id,
            from_account_name: r.from_account_name,
            status: if r.closed { "closed" } else { "active" },
        }
    }
}

async fn load(db: &PgPool, user: Uuid, id: Uuid) -> AppResult<Row> {
    sqlx::query_as(&format!("{} WHERE l.user_id = $1 AND l.id = $2", select()))
        .bind(user)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(AppError::NotFound)
}

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<LoanOut>>> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "{} WHERE l.user_id = $1 ORDER BY l.closed_at IS NOT NULL, l.created_at",
        select()
    ))
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows.into_iter().map(LoanOut::from).collect()))
}

/// Adds the interest of every EMI date that has none yet, for all loans or `only` one, sets the amount of a last, smaller EMI, and
/// closes loans that are paid off.
pub(crate) async fn charge_all(
    pool: &PgPool,
    cache: Option<&crate::cache::Cache>,
    only: Option<Uuid>,
) -> AppResult<()> {
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, user_id FROM loans WHERE closed_at IS NULL AND ($1::uuid IS NULL OR id = $1)",
    )
    .bind(only)
    .fetch_all(pool)
    .await?;
    for (id, user) in due {
        let mut tx = pool.begin().await?;
        let changed = charge(&mut tx, id).await?;
        tx.commit().await?;
        if let (true, Some(c)) = (changed, cache) {
            c.renew_user(user).await;
        }
    }
    Ok(())
}

async fn charge(conn: &mut PgConnection, loan: Uuid) -> AppResult<bool> {
    let row: Option<Row> = sqlx::query_as(&format!(
        "{} WHERE l.id = $1 AND l.closed_at IS NULL FOR UPDATE OF l SKIP LOCKED",
        select()
    ))
    .bind(loan)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(l) = row else { return Ok(false) };
    let (Some(rule), Some(emi)) = (l.rule_id, l.emi) else {
        return Ok(false);
    };
    let user: Uuid = sqlx::query_scalar("SELECT user_id FROM loans WHERE id = $1")
        .bind(loan)
        .fetch_one(&mut *conn)
        .await?;
    let dates: Vec<(NaiveDate, Option<Uuid>)> = sqlx::query_as(
        "SELECT o.due_on, t.transfer_pair_id FROM recurring_occurrences o LEFT JOIN transactions t ON t.id = o.transaction_id
         WHERE o.rule_id = $1 AND o.due_on <= $2
           AND NOT EXISTS (SELECT 1 FROM transactions i WHERE i.user_id = $3 AND i.idempotency_key = 'loan:' || $4::text || ':' || o.due_on)
         ORDER BY o.due_on",
    )
    .bind(rule)
    .bind(l.today)
    .bind(user)
    .bind(loan)
    .fetch_all(&mut *conn)
    .await?;
    let mut changed = false;
    for (due, own) in dates {
        // What was owed when it came due. Its own EMI may have gone out a few days early, and doesn't count.
        let owed: i64 = sqlx::query_scalar(&format!(
            "SELECT -(a.opening_balance_minor + COALESCE((SELECT sum({SIGNED_AMOUNT}) FROM transactions t WHERE t.account_id = a.id
                AND t.deleted_at IS NULL AND t.occurred_on < $2 AND ($3::uuid IS NULL OR t.transfer_pair_id IS DISTINCT FROM $3)), 0))::bigint
             FROM accounts a WHERE a.id = $1"
        ))
        .bind(l.account_id)
        .bind(due)
        .bind(own)
        .fetch_one(&mut *conn)
        .await?;
        let amount = interest(owed.max(0), l.rate_milli);
        if amount == 0 {
            continue;
        }
        let category = interest_category(conn, user).await?;
        create_txn(
            conn,
            user,
            &NewTxn {
                kind: "expense".into(),
                amount_minor: amount,
                account_id: l.account_id,
                to_account_id: None,
                category_id: category,
                occurred_on: due,
                payee: Some(format!("{} interest", l.name).chars().take(200).collect()),
                note: None,
                tags: vec![],
                splits: vec![],
                // Lets it go on an archived account too.
                recurring_rule_id: Some(rule),
                idempotency_key: Some(format!("loan:{loan}:{due}")),
            },
        )
        .await?;
        // It isn't one of the rule's own payments.
        sqlx::query("UPDATE transactions SET recurring_rule_id = NULL WHERE user_id = $1 AND idempotency_key = $2")
            .bind(user)
            .bind(format!("loan:{loan}:{due}"))
            .execute(&mut *conn)
            .await?;
        changed = true;
    }
    let now: Row = sqlx::query_as(&format!("{} WHERE l.id = $1", select()))
        .bind(loan)
        .fetch_one(&mut *conn)
        .await?;
    if now.owed <= 0 {
        sqlx::query("UPDATE loans SET closed_at = now() WHERE id = $1")
            .bind(loan)
            .execute(&mut *conn)
            .await?;
        sqlx::query("UPDATE recurring_rules SET status = 'ended' WHERE id = $1")
            .bind(rule)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT INTO notifications (user_id, kind, message, dedupe_key, link) VALUES ($1,'loan',$2,$3,'/loans') ON CONFLICT DO NOTHING",
        )
        .bind(user)
        .bind(format!("{} is paid off. No more EMIs will be added.", now.name))
        .bind(format!("loan-paid:{loan}"))
        .execute(&mut *conn)
        .await?;
        return Ok(true);
    }
    if let Some(next) = now.next_on {
        let last = now.owed + interest(now.owed, now.rate_milli);
        if last < emi {
            sqlx::query(
                "INSERT INTO recurring_occurrences (rule_id, user_id, due_on, amount_override) VALUES ($1,$2,$3,$4)
                 ON CONFLICT (rule_id, due_on) DO UPDATE SET amount_override = EXCLUDED.amount_override
                 WHERE recurring_occurrences.status = 'pending' AND recurring_occurrences.transaction_id IS NULL",
            )
            .bind(rule)
            .bind(user)
            .bind(next)
            .bind(last)
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(changed)
}

async fn interest_category(conn: &mut PgConnection, user: Uuid) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM categories WHERE user_id = $1 AND kind = 'expense' AND lower(name) IN ('loan interest', 'interest paid', 'loans')
         ORDER BY lower(name) = 'loan interest' DESC, lower(name) = 'interest paid' DESC, parent_id NULLS LAST LIMIT 1",
    )
    .bind(user)
    .fetch_optional(conn)
    .await?)
}

fn clean_name(s: &str) -> AppResult<String> {
    let n = s.trim();
    if n.is_empty() || n.chars().count() > 100 {
        return Err(AppError::BadRequest(
            "give the loan a name of up to 100 characters, for example “Home loan”".into(),
        ));
    }
    Ok(n.to_string())
}

fn clean_notes(s: Option<&str>) -> AppResult<Option<String>> {
    let n = s.map(str::trim).filter(|s| !s.is_empty());
    if n.is_some_and(|n| n.len() > 2000) {
        return Err(AppError::BadRequest(
            "notes are too long (max 2000 characters)".into(),
        ));
    }
    Ok(n.map(str::to_string))
}

fn rate(percent: f64) -> AppResult<i32> {
    if !(0.0..=100.0).contains(&percent) {
        return Err(AppError::BadRequest(
            "enter the interest rate for a year, from 0 to 100 percent, for example 8.65".into(),
        ));
    }
    Ok((percent * 1000.0).round() as i32)
}

/// The rate at which `n` EMIs pay off what is owed, the last one as near to a full EMI as it gets.
fn rate_from_count(owed: i64, emi: i64, n: usize) -> AppResult<i32> {
    if !(1..=LONGEST).contains(&n) {
        return Err(AppError::BadRequest(
            "enter how many EMIs are left, from 1 to 1200".into(),
        ));
    }
    let in_time =
        |r: i32| schedule(owed, r, emi, NaiveDate::default()).is_some_and(|p| p.len() <= n);
    if !in_time(0) {
        return Err(AppError::BadRequest(format!(
            "{n} EMIs of this amount add up to less than what you owe. Check the amount owed, the EMI and how many are left"
        )));
    }
    let (mut lo, mut hi) = (0, 100_001);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if in_time(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if lo == 100_000 {
        return Err(AppError::BadRequest(format!(
            "{n} EMIs of this amount are far more than what you owe. Check the amount owed, the EMI and how many are left"
        )));
    }
    Ok(lo)
}

fn amount(v: i64, what: &str) -> AppResult<i64> {
    if !(1..=MAX_MINOR).contains(&v) {
        return Err(AppError::BadRequest(format!("enter {what}")));
    }
    Ok(v)
}

/// An EMI has to be more than the interest, or what is owed only grows.
fn check_covers(owed: i64, rate_milli: i32, emi: i64, cur: &str, digits: i32) -> AppResult<()> {
    let i = interest(owed, rate_milli);
    if owed > 0 && emi <= i {
        return Err(AppError::BadRequest(format!(
            "at this rate the interest is {} a month, so this EMI would never pay the loan off. Check the amount owed, the rate and the EMI",
            written(i, cur, digits)
        )));
    }
    Ok(())
}

/// The currency of the account EMIs come from, and its decimals.
async fn source(db: &PgPool, user: Uuid, id: Uuid) -> AppResult<(String, i32)> {
    sqlx::query_as(
        "SELECT a.currency, cu.minor_digits::int FROM accounts a JOIN currencies cu ON cu.code = a.currency
         WHERE a.id = $1 AND a.user_id = $2 AND NOT a.archived AND a.type NOT IN ('investment','loan','credit_card')",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::BadRequest("pick the bank account the EMI is paid from".into()))
}

#[derive(Deserialize)]
struct NewLoan {
    name: String,
    /// What is still owed today, before the next EMI.
    owed_minor: i64,
    /// Percent a year. Without it, `emis_left` gives the rate.
    annual_rate: Option<f64>,
    /// How many EMIs are left, for someone who doesn't know the rate.
    emis_left: Option<usize>,
    emi_minor: i64,
    next_emi_on: NaiveDate,
    from_account_id: Uuid,
    borrowed_minor: Option<i64>,
    notes: Option<String>,
    /// Also use the EMIs before the next one that are recorded as spending: only their interest stays spending.
    #[serde(default)]
    past_emis: bool,
}

#[derive(Deserialize)]
struct PastQuery {
    account_id: Uuid,
    amount_minor: i64,
    next_on: NaiveDate,
}

#[derive(Serialize)]
struct Past {
    count: usize,
    first_on: Option<NaiveDate>,
    last_on: Option<NaiveDate>,
}

/// The EMIs of a loan that is about to be added, as far as they are on record.
async fn past(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<PastQuery>,
) -> AppResult<Json<Past>> {
    let mut conn = state.db.acquire().await?;
    let all = crate::series::months_before(
        &mut conn,
        (user.id, q.account_id),
        q.amount_minor,
        q.next_on,
    )
    .await?;
    Ok(Json(Past {
        count: all.len(),
        first_on: all.first().map(|p| p.1),
        last_on: all.last().map(|p| p.1),
    }))
}

/// What was owed before `n` EMIs that left `owed`.
fn owed_before(owed: i64, rate_milli: i32, emi: i64, n: usize) -> i64 {
    let year = 1_200_000 + rate_milli as i128;
    (0..n).fold(owed as i128, |left, _| {
        ((left + emi as i128) * 1_200_000 + year / 2) / year
    }) as i64
}

/// Makes the EMIs already on record payments of this loan, each with its interest. What is owed today stays as given.
async fn use_past(
    state: &AppState,
    user: Uuid,
    loan: Uuid,
    (from, emi, next): (Uuid, i64, NaiveDate),
) -> AppResult<()> {
    let mut tx = state.db.begin().await?;
    let past = crate::series::months_before(&mut tx, (user, from), emi, next).await?;
    if past.is_empty() {
        return Ok(());
    }
    let l: Row = sqlx::query_as(&format!("{} WHERE l.id = $1", select()))
        .bind(loan)
        .fetch_one(&mut *tx)
        .await?;
    let Some(rule) = l.rule_id else { return Ok(()) };
    let ids: Vec<Uuid> = past.iter().map(|p| p.0).collect();
    let to = (user, rule, l.account_id);
    let n = adopt_past_transfers(&mut tx, to, from, emi, next, Some(&ids)).await?;
    sqlx::query("UPDATE accounts SET opening_balance_minor = $2 WHERE id = $1")
        .bind(l.account_id)
        .bind(-owed_before(l.owed, l.rate_milli, emi, n))
        .execute(&mut *tx)
        .await?;
    charge(&mut tx, loan).await?;
    // Interest is rounded each month, so the start can be a few paise off.
    let now: Row = sqlx::query_as(&format!("{} WHERE l.id = $1", select()))
        .bind(loan)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE accounts SET opening_balance_minor = opening_balance_minor + $2 WHERE id = $1",
    )
    .bind(l.account_id)
    .bind(now.owed - l.owed)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn create(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<NewLoan>,
) -> AppResult<Json<LoanOut>> {
    let name = clean_name(&req.name)?;
    let notes = clean_notes(req.notes.as_deref())?;
    let owed = amount(req.owed_minor, "what you still owe")?;
    let emi = amount(req.emi_minor, "the amount of one EMI")?;
    let rate_milli = match (req.annual_rate, req.emis_left) {
        (Some(r), _) => rate(r)?,
        (None, Some(n)) => rate_from_count(owed, emi, n)?,
        (None, None) => {
            return Err(AppError::BadRequest(
                "enter the interest rate for a year, or how many EMIs are left".into(),
            ))
        }
    };
    check_borrowed(req.borrowed_minor, owed)?;
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    if req.next_emi_on < today {
        return Err(AppError::BadRequest(
            "the next EMI can't be in the past. Enter what you owe today, and the date of the next EMI".into(),
        ));
    }
    let (currency, digits) = source(&state.db, user.id, req.from_account_id).await?;
    check_covers(owed, rate_milli, emi, &currency, digits)?;

    let account_id: Uuid = sqlx::query_scalar(
        "INSERT INTO accounts (user_id, name, type, currency, opening_balance_minor) VALUES ($1,$2,'loan',$3,$4) RETURNING id",
    )
    .bind(user.id)
    .bind(&name)
    .bind(&currency)
    .bind(-owed)
    .fetch_one(&state.db)
    .await?;
    let rule = NewRule {
        kind: "transfer".into(),
        amount_minor: emi,
        account_id: req.from_account_id,
        to_account_id: Some(account_id),
        category_id: None,
        payee: Some(name),
        note: None,
        frequency: "monthly".into(),
        interval_n: Some(1),
        day_of_month: None,
        last_day_of_month: false,
        start_on: req.next_emi_on,
        end_on: None,
        max_occurrences: None,
        mode: Some("auto_post".into()),
        variable: None,
        subscription: None,
        from_transaction: None,
        ended_on: None,
        remind_days: None,
    };
    let made = async {
        let rule_id = insert_rule(&state, user.id, rule).await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO loans (user_id, account_id, rule_id, rate_milli, borrowed_minor, notes) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id",
        )
        .bind(user.id)
        .bind(account_id)
        .bind(rule_id)
        .bind(rate_milli)
        .bind(req.borrowed_minor)
        .bind(notes)
        .fetch_one(&state.db)
        .await?;
        Ok::<Uuid, AppError>(id)
    }
    .await;
    let id = match made {
        Ok(id) => id,
        Err(e) => {
            // Leave nothing behind: the account existed only for this loan.
            for q in [
                "DELETE FROM recurring_rules WHERE to_account_id = $1",
                "DELETE FROM accounts WHERE id = $1",
            ] {
                let _ = sqlx::query(q).bind(account_id).execute(&state.db).await;
            }
            return Err(e);
        }
    };
    if req.past_emis {
        use_past(
            &state,
            user.id,
            id,
            (req.from_account_id, emi, req.next_emi_on),
        )
        .await?;
    }
    run_due(&state.db, state.cache.as_deref()).await?;
    charge_all(&state.db, state.cache.as_deref(), Some(id)).await?;
    Ok(Json(load(&state.db, user.id, id).await?.into()))
}

fn check_borrowed(borrowed: Option<i64>, owed: i64) -> AppResult<()> {
    if borrowed.is_some_and(|b| !(owed.max(1)..=MAX_MINOR).contains(&b)) {
        return Err(AppError::BadRequest(
            "the amount borrowed can't be less than what you still owe".into(),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct LoanPatch {
    name: Option<String>,
    /// Omit to keep, null to clear.
    #[serde(default, deserialize_with = "double_opt")]
    notes: Option<Option<String>>,
    annual_rate: Option<f64>,
    #[serde(default, deserialize_with = "double_opt")]
    borrowed_minor: Option<Option<i64>>,
    /// What the lender says is owed today. The balance the loan started with here follows from it.
    owed_minor: Option<i64>,
    emi_minor: Option<i64>,
    from_account_id: Option<Uuid>,
    next_emi_on: Option<NaiveDate>,
}

/// Changes a loan from now on. Interest already recorded stays.
async fn update(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<LoanPatch>,
) -> AppResult<Json<LoanOut>> {
    let old = load(&state.db, user.id, id).await?;
    let name = match &req.name {
        Some(n) => clean_name(n)?,
        None => old.name.clone(),
    };
    let notes = match &req.notes {
        Some(n) => clean_notes(n.as_deref())?,
        None => old.notes.clone(),
    };
    let rate_milli = req.annual_rate.map_or(Ok(old.rate_milli), rate)?;
    let owed = match req.owed_minor {
        Some(o) if (0..=MAX_MINOR).contains(&o) => o,
        Some(_) => return Err(AppError::BadRequest("enter what you still owe".into())),
        None => old.owed,
    };
    let borrowed = req.borrowed_minor.unwrap_or(old.borrowed_minor);
    if req.borrowed_minor.is_some() {
        check_borrowed(borrowed, owed)?;
    }
    if let Some(a) = req
        .from_account_id
        .filter(|a| Some(*a) != old.from_account_id)
    {
        let (cur, _) = source(&state.db, user.id, a).await?;
        if cur != old.currency {
            return Err(AppError::BadRequest(format!(
                "this loan is in {} and that account is in {cur}. Pick an account in {}",
                old.currency, old.currency
            )));
        }
    }
    let emi = match req.emi_minor {
        Some(e) => amount(e, "the amount of one EMI")?,
        None => old.emi.unwrap_or(0),
    };
    if owed > 0 && old.rule_id.is_some() {
        check_covers(owed, rate_milli, emi, &old.currency, old.digits)?;
    }
    let mut tx = state.db.begin().await?;
    sqlx::query("UPDATE loans SET rate_milli = $2, borrowed_minor = $3, notes = $4 WHERE id = $1")
        .bind(id)
        .bind(rate_milli)
        .bind(borrowed)
        .bind(notes)
        .execute(&mut *tx)
        .await?;
    let opening: i64 = sqlx::query_scalar(
        "UPDATE accounts SET name = $2, opening_balance_minor = opening_balance_minor + $3 WHERE id = $1 RETURNING opening_balance_minor",
    )
    .bind(old.account_id)
    .bind(&name)
    .bind(old.owed - owed)
    .fetch_one(&mut *tx)
    .await?;
    check_opening(Some(opening))?;
    if let Some(rule) = old.rule_id {
        sqlx::query("UPDATE recurring_rules SET payee = $2 WHERE id = $1")
            .bind(rule)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
        // An amount set for the last EMI was worked out from the old figures.
        sqlx::query("DELETE FROM recurring_occurrences WHERE rule_id = $1 AND status = 'pending' AND transaction_id IS NULL AND due_on > $2")
            .bind(rule)
            .bind(old.today)
            .execute(&mut *tx)
            .await?;
        let reopen = old.closed && owed > 0;
        let change = RuleChange {
            amount_minor: req.emi_minor,
            account_id: req.from_account_id,
            next_run_on: req.next_emi_on,
            status: reopen.then(|| "active".into()),
            ..Default::default()
        };
        change_rule(&mut tx, user.id, rule, &change, old.today).await?;
        if reopen {
            sqlx::query("UPDATE loans SET closed_at = NULL WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    run_due(&state.db, state.cache.as_deref()).await?;
    charge_all(&state.db, state.cache.as_deref(), Some(id)).await?;
    Ok(Json(load(&state.db, user.id, id).await?.into()))
}

/// Deletes a loan that was a mistake, with its account and interest. EMIs the app added go. Ones that really happened
/// are ordinary spending again.
async fn remove(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let l = load(&state.db, user.id, id).await?;
    let mut tx = state.db.begin().await?;
    if let Some(rule) = l.rule_id {
        undo_rule(&mut tx, user.id, rule).await?;
    }
    sqlx::query("DELETE FROM transactions WHERE account_id = $1 AND (deleted_at IS NOT NULL OR idempotency_key LIKE 'loan:%')")
        .bind(l.account_id)
        .execute(&mut *tx)
        .await?;
    crate::accounts::delete_empty(&mut tx, l.account_id).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct Payment {
    amount_minor: i64,
    /// Today if left out.
    on: Option<NaiveDate>,
    from_account_id: Uuid,
    /// It closes the loan, so anything above what is owed is interest and charges.
    #[serde(default)]
    close: bool,
}

/// Records a payment on top of the EMIs.
async fn pay(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<Payment>,
) -> AppResult<Json<LoanOut>> {
    let paid = amount(req.amount_minor, "the amount you paid")?;
    let (cur, _) = source(&state.db, user.id, req.from_account_id).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT 1 FROM loans WHERE id = $1 AND user_id = $2 FOR UPDATE")
        .bind(id)
        .bind(user.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    let l = load(&state.db, user.id, id).await?;
    let on = req.on.unwrap_or(l.today);
    if on > l.today {
        return Err(AppError::BadRequest(
            "the payment can't be in the future. Record it on the day you pay".into(),
        ));
    }
    if cur != l.currency {
        return Err(AppError::BadRequest(format!(
            "this loan is in {} and that account is in {cur}. Pick an account in {}",
            l.currency, l.currency
        )));
    }
    if l.owed <= 0 {
        return Err(AppError::Conflict(
            "This loan is already paid off. Nothing is left to pay.".into(),
        ));
    }
    let owed = written(l.owed, &l.currency, l.digits);
    if paid > l.owed && !req.close {
        return Err(AppError::BadRequest(format!(
            "you owe {owed}, which is less than this payment. If the payment closes the loan, choose “It closes the loan”, and the rest counts as interest and charges"
        )));
    }
    if paid < l.owed && req.close {
        return Err(AppError::BadRequest(format!(
            "you still owe {owed}, so this payment doesn't close the loan. If the lender shows a different amount, edit the loan first and enter what you owe"
        )));
    }
    let entry = |kind: &str, amount: i64, account: Uuid, to: Option<Uuid>, payee: String| NewTxn {
        kind: kind.into(),
        amount_minor: amount,
        account_id: account,
        to_account_id: to,
        category_id: None,
        occurred_on: on,
        payee: Some(payee.chars().take(200).collect()),
        note: None,
        tags: vec![],
        splits: vec![],
        recurring_rule_id: None,
        idempotency_key: None,
    };
    if paid > l.owed {
        let mut extra = entry(
            "expense",
            paid - l.owed,
            l.account_id,
            None,
            format!("{} interest and charges", l.name),
        );
        extra.category_id = interest_category(&mut tx, user.id).await?;
        create_txn(&mut tx, user.id, &extra).await?;
    }
    let moved = entry(
        "transfer",
        paid,
        req.from_account_id,
        Some(l.account_id),
        l.name.clone(),
    );
    create_txn(&mut tx, user.id, &moved).await?;
    tx.commit().await?;
    charge_all(&state.db, state.cache.as_deref(), Some(id)).await?;
    Ok(Json(load(&state.db, user.id, id).await?.into()))
}

#[derive(Deserialize)]
struct Extra {
    /// Paid on top of every EMI.
    #[serde(default)]
    extra_minor: i64,
    /// Paid once, now.
    #[serde(default)]
    once_minor: i64,
}

#[derive(Serialize)]
struct ScheduleOut {
    currency: String,
    items: Vec<Instalment>,
    interest_minor: i64,
    /// Compared with paying only the EMI.
    emis_saved: usize,
    interest_saved_minor: i64,
}

/// The EMIs still to come, with how much of each is interest.
async fn plan(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<Extra>,
) -> AppResult<Json<ScheduleOut>> {
    if !(0..=MAX_MINOR).contains(&q.extra_minor) || !(0..=MAX_MINOR).contains(&q.once_minor) {
        return Err(AppError::BadRequest(
            "enter an extra amount of zero or more".into(),
        ));
    }
    let l = load(&state.db, user.id, id).await?;
    let (Some(emi), Some(next)) = (l.emi, l.next_on) else {
        return Ok(Json(ScheduleOut {
            currency: l.currency,
            items: vec![],
            interest_minor: 0,
            emis_saved: 0,
            interest_saved_minor: 0,
        }));
    };
    let sum = |p: &[Instalment]| p.iter().map(|i| i.interest_minor).sum::<i64>();
    let owed = (l.owed - q.once_minor).max(0);
    let items = schedule(owed, l.rate_milli, emi + q.extra_minor, next).ok_or_else(|| {
        AppError::BadRequest(
            "this EMI doesn't cover the interest, so the loan has no end. Edit the loan and check its figures".into(),
        )
    })?;
    let usual = schedule(l.owed, l.rate_milli, emi, next).unwrap_or_default();
    Ok(Json(ScheduleOut {
        currency: l.currency,
        interest_minor: sum(&items),
        emis_saved: usual.len().saturating_sub(items.len()),
        interest_saved_minor: (sum(&usual) - sum(&items)).max(0),
        items,
    }))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/loans", get(list).post(create))
        .route("/loans/past-emis", get(past))
        .route("/loans/{id}", patch(update).delete(remove))
        .route("/loans/{id}/pay", post(pay))
        .route("/loans/{id}/schedule", get(plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schedule_pays_the_loan_off_exactly() {
        let next = NaiveDate::from_ymd_opt(2027, 1, 31).unwrap();
        // 1,00,000 at 12% with 8,884.88 a month is a year.
        let s = schedule(10_000_000, 12_000, 888_488, next).unwrap();
        assert_eq!(s.len(), 12);
        assert_eq!(s[0].interest_minor, 100_000);
        assert_eq!(s[1].on, NaiveDate::from_ymd_opt(2027, 2, 28).unwrap());
        assert_eq!(s[2].on, NaiveDate::from_ymd_opt(2027, 3, 31).unwrap());
        assert_eq!(s.last().unwrap().left_minor, 0);
        assert_eq!(s.iter().map(|i| i.principal_minor).sum::<i64>(), 10_000_000);
        assert_eq!(schedule(10_000_000, 12_000, 100_000, next), None);
        assert_eq!(schedule(1_000, 0, 300, next).unwrap().len(), 4);
    }

    #[test]
    fn the_number_of_emis_left_gives_the_rate() {
        // A year of 8,884.88 on 1,00,000 is 12%.
        let r = rate_from_count(10_000_000, 888_488, 12).unwrap();
        assert!((11_990..=12_010).contains(&r), "{r}");
        assert_eq!(rate_from_count(120_000_000, 10_000_000, 12).unwrap(), 0);
        assert!(rate_from_count(130_000_000, 10_000_000, 12).is_err());
        assert!(rate_from_count(100, 100, 12).is_err());
        assert!(rate_from_count(100, 100, 0).is_err());
    }
}
