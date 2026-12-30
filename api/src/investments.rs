//! Investment plans: SIPs, RDs, FDs and the like. A plan owns an investment account (created with it) that holds what
//! has been put in, plus the recurring transfer feeding it. Money moved there is a transfer, never spending, and the
//! balance carries no interest or growth: it is the user's total contribution.

use axum::{
    extract::{Path, State},
    routing::{get, patch, post},
    Json, Router,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    accounts::SIGNED_AMOUNT,
    auth::AuthUser,
    corrections::{change_rule, undo_rule, RuleChange},
    error::{AppError, AppResult},
    recurring::{adopt_past_transfers, double_opt, insert_rule, run_due, NewRule},
    txns::{add_half, create_txn, NewTxn},
    AppState,
};

const KINDS: &[&str] = &["sip", "rd", "fd", "other"];

#[derive(Serialize, FromRow)]
struct PlanOut {
    id: Uuid,
    kind: String,
    name: String,
    notes: Option<String>,
    account_id: Uuid,
    rule_id: Option<Uuid>,
    currency: String,
    /// What has been put in so far (the plan account's balance).
    invested_minor: i64,
    /// All that was ever put in, whether or not it has come back.
    put_in_minor: i64,
    /// What it earned, or lost (below zero), as recorded when the money came back.
    earned_minor: i64,
    /// What had been put in before the first instalment here (the account's opening balance).
    already_invested_minor: i64,
    /// One instalment (the recurring transfer's amount), if the plan repeats.
    instalment_minor: Option<i64>,
    frequency: Option<String>,
    interval_n: Option<i32>,
    next_instalment_on: Option<NaiveDate>,
    from_account_id: Option<Uuid>,
    from_account_name: Option<String>,
    maturity_on: Option<NaiveDate>,
    /// active | ended (no more instalments are due) | closed (stopped by the user)
    status: String,
    monthly_equivalent_minor: i64,
    /// Instalments that nothing confirms, and what they add up to: put in, but not taken off the paying account's balance.
    not_found_count: i64,
    not_found_minor: i64,
}

#[derive(Serialize)]
struct PlansResp {
    items: Vec<PlanOut>,
    /// Totals in the user's base currency: active and ended plans, and investment accounts without a plan.
    invested_total_minor: i64,
    monthly_total_minor: i64,
}

/// A deposit (plan `p`, account `a`) that was made and has all come back, whether or not the user said that it is closed.
pub(crate) const CAME_BACK: &str = "p.kind = 'fd' AND EXISTS (SELECT 1 FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.transfer_dir = 'in')
    AND EXISTS (SELECT 1 FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.transfer_dir = 'out')
    AND NOT EXISTS (SELECT 1 FROM recurring_rules fr WHERE fr.id = p.rule_id AND fr.status = 'active')
    AND a.opening_balance_minor + COALESCE((SELECT sum(CASE WHEN t.uncounted THEN 0 WHEN t.kind = 'income' OR t.transfer_dir = 'in' THEN t.amount_minor ELSE -t.amount_minor END)
        FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0) <= 0";

fn select() -> String {
    format!("SELECT p.id, p.kind, p.name, p.notes, p.account_id, p.rule_id, a.currency,
        (a.opening_balance_minor + COALESCE((SELECT SUM({SIGNED_AMOUNT})
            FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0))::bigint AS invested_minor,
        (a.opening_balance_minor + COALESCE((SELECT sum(t.amount_minor) FROM transactions t
            WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.transfer_dir = 'in'), 0))::bigint AS put_in_minor,
        COALESCE((SELECT sum(CASE t.kind WHEN 'income' THEN t.amount_minor ELSE -t.amount_minor END) FROM transactions t
            WHERE t.account_id = a.id AND t.deleted_at IS NULL AND t.kind <> 'transfer'), 0)::bigint AS earned_minor,
        a.opening_balance_minor AS already_invested_minor,
        r.amount_minor AS instalment_minor, r.frequency, r.interval_n,
        CASE WHEN r.status = 'active' THEN r.next_run_on END AS next_instalment_on,
        r.account_id AS from_account_id, fa.name AS from_account_name, p.maturity_on,
        CASE WHEN p.closed_at IS NOT NULL OR ({CAME_BACK}) THEN 'closed' WHEN r.id IS NULL OR r.status = 'ended' THEN 'ended' ELSE 'active' END AS status,
        CASE WHEN p.closed_at IS NOT NULL OR r.id IS NULL OR r.status <> 'active' OR p.kind = 'fd' THEN 0
             ELSE ROUND(r.amount_minor::float8 * CASE r.frequency
                WHEN 'daily' THEN 30.4375 / r.interval_n WHEN 'weekly' THEN 4.348125 / r.interval_n
                WHEN 'monthly' THEN 1.0 / r.interval_n ELSE 1.0 / (12.0 * r.interval_n) END)::bigint END AS monthly_equivalent_minor,
        nf.n AS not_found_count, nf.total AS not_found_minor
     FROM investment_plans p
     JOIN accounts a ON a.id = p.account_id
     LEFT JOIN recurring_rules r ON r.id = p.rule_id
     LEFT JOIN accounts fa ON fa.id = r.account_id
     CROSS JOIN LATERAL (SELECT count(*) AS n, COALESCE(sum(u.amount_minor), 0)::bigint AS total FROM transactions u
         WHERE u.recurring_rule_id = r.id AND u.uncounted AND u.deleted_at IS NULL AND u.transfer_dir = 'out') nf")
}

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<PlansResp>> {
    let mut items = sqlx::query_as::<_, PlanOut>(&format!(
        "{} WHERE p.user_id = $1 ORDER BY (p.closed_at IS NOT NULL), p.created_at",
        select()
    ))
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let next = crate::recurring::next_paid(&state, user.id).await?;
    for p in &mut items {
        if let (Some(due), Some(id)) = (p.next_instalment_on.as_mut(), p.rule_id) {
            *due = next.get(&id).copied().unwrap_or(*due);
        }
    }
    let (invested_total_minor, monthly_total_minor): (i64, i64) = sqlx::query_as(&format!(
        "SELECT COALESCE(SUM(convert_minor(GREATEST(x.invested, 0), x.currency, u.base_currency)), 0)::bigint,
                COALESCE(SUM(convert_minor(x.monthly, x.currency, u.base_currency)), 0)::bigint
         FROM (SELECT a.currency,
                  (a.opening_balance_minor + COALESCE((SELECT SUM({SIGNED_AMOUNT})
                      FROM transactions t WHERE t.account_id = a.id AND t.deleted_at IS NULL), 0))::bigint AS invested,
                  CASE WHEN p.closed_at IS NOT NULL OR r.id IS NULL OR r.status <> 'active' OR p.kind = 'fd' THEN 0
                       ELSE ROUND(r.amount_minor::float8 * CASE r.frequency
                          WHEN 'daily' THEN 30.4375 / r.interval_n WHEN 'weekly' THEN 4.348125 / r.interval_n
                          WHEN 'monthly' THEN 1.0 / r.interval_n ELSE 1.0 / (12.0 * r.interval_n) END)::bigint END AS monthly
               FROM accounts a LEFT JOIN investment_plans p ON p.account_id = a.id LEFT JOIN recurring_rules r ON r.id = p.rule_id
               WHERE a.user_id = $1 AND a.type = 'investment' AND (p.id IS NOT NULL OR NOT a.archived)) x
         CROSS JOIN users u WHERE u.id = $1",
    ))
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(PlansResp {
        items,
        invested_total_minor,
        monthly_total_minor,
    }))
}

/// A fixed deposit seen in the transactions, still recorded as spending.
#[derive(Serialize, FromRow)]
struct FoundDeposit {
    transaction_id: Uuid,
    payee: String,
    account_id: Uuid,
    account_name: String,
    currency: String,
    amount_minor: i64,
    opened_on: NaiveDate,
    /// The credit that looks like this deposit coming back.
    back_minor: Option<i64>,
    back_on: Option<NaiveDate>,
    back_account_id: Option<Uuid>,
}

/// Bank text that names a fixed deposit.
const DEPOSIT_TEXT: &str = r"\m(fd|fdr|tdr|stdr|fixed deposit|term deposit)\M";

#[derive(FromRow)]
struct DepositEntry {
    id: Uuid,
    kind: String,
    payee: String,
    account_id: Uuid,
    account_name: String,
    currency: String,
    amount_minor: i64,
    occurred_on: NaiveDate,
    dismissed: bool,
}

/// Money put in a fixed deposit is not spent, and money that comes back is not income. This finds the ones an import
/// recorded that way, so that the user can make them into a plan.
async fn found(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<FoundDeposit>>> {
    let rows: Vec<DepositEntry> = sqlx::query_as(
        "SELECT t.id, t.kind, COALESCE(NULLIF(btrim(t.payee), ''), t.note, '') AS payee, t.account_id, a.name AS account_name, t.currency,
                t.amount_minor, t.occurred_on,
                EXISTS (SELECT 1 FROM dismissed_suggestions d WHERE d.user_id = t.user_id AND d.payee_key = 'fd:' || t.id) AS dismissed
         FROM transactions t JOIN accounts a ON a.id = t.account_id
         WHERE t.user_id = $1 AND t.kind IN ('expense', 'income') AND t.deleted_at IS NULL AND t.recurring_rule_id IS NULL
           AND NOT a.archived AND a.type NOT IN ('investment', 'loan', 'credit_card')
           AND concat_ws(' ', t.payee, t.note) ~* $2
         ORDER BY t.occurred_on, t.created_at",
    )
    .bind(user.id)
    .bind(DEPOSIT_TEXT)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(pair_deposits(rows)))
}

/// Gives each deposit the first later credit of about its amount or more. Interest that is paid out is far smaller.
fn pair_deposits(rows: Vec<DepositEntry>) -> Vec<FoundDeposit> {
    let (mut back, put): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.kind == "income");
    let mut out = vec![];
    for p in put {
        let at = back.iter().position(|b| {
            b.currency == p.currency
                && b.occurred_on > p.occurred_on
                && b.amount_minor >= p.amount_minor / 100 * 95
                && b.amount_minor <= p.amount_minor.saturating_mul(2)
        });
        let b = at.map(|i| back.remove(i));
        if p.dismissed {
            continue;
        }
        out.push(FoundDeposit {
            transaction_id: p.id,
            payee: p.payee,
            account_id: p.account_id,
            account_name: p.account_name,
            currency: p.currency,
            amount_minor: p.amount_minor,
            opened_on: p.occurred_on,
            back_minor: b.as_ref().map(|b| b.amount_minor),
            back_on: b.as_ref().map(|b| b.occurred_on),
            back_account_id: b.map(|b| b.account_id),
        });
    }
    out.reverse();
    out
}

#[derive(Deserialize)]
struct NewPlan {
    kind: String,
    name: String,
    /// The account the money comes out of.
    from_account_id: Uuid,
    amount_minor: i64,
    /// monthly (default), weekly or yearly. Ignored for an FD, which is a single deposit.
    frequency: Option<String>,
    start_on: NaiveDate,
    /// Last date money goes in (for example an RD's final instalment).
    end_on: Option<NaiveDate>,
    maturity_on: Option<NaiveDate>,
    notes: Option<String>,
    /// Already put in before the first instalment tracked here.
    already_invested_minor: Option<i64>,
    /// An investment account that is there already, for a plan whose payments were recorded as transfers to it.
    account_id: Option<Uuid>,
    /// Every this many months, weeks or years (1 if left out).
    interval_n: Option<i32>,
    /// Made from a suggestion: `start_on` is the next instalment, and the payments already recorded for this amount on
    /// this account move into the plan. Unlike a start date in the past, this never adds a payment nobody made.
    #[serde(default)]
    from_past_payments: bool,
    /// With `from_past_payments`: it has stopped, so keep what was put in and schedule nothing.
    #[serde(default)]
    ended: bool,
    /// With `from_past_payments`: the payment it was made from. Only the ones on its rhythm move, instead of every one of
    /// this amount.
    from_transaction: Option<Uuid>,
    /// With `ended`: the day of the last payment. Later ones stay ordinary spending.
    ended_on: Option<NaiveDate>,
}

fn clean_name(s: &str) -> AppResult<String> {
    let n = s.trim();
    if n.is_empty() || n.chars().count() > 100 {
        return Err(AppError::BadRequest(
            "give the plan a name of up to 100 characters, for example “Axis Bluechip SIP”".into(),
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

async fn create(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<NewPlan>,
) -> AppResult<Json<PlanOut>> {
    if !KINDS.contains(&req.kind.as_str()) {
        return Err(AppError::BadRequest("invalid plan type".into()));
    }
    let name = clean_name(&req.name)?;
    let notes = clean_notes(req.notes.as_deref())?;
    if req.amount_minor <= 0 {
        return Err(AppError::BadRequest(
            "enter the amount you put in each time".into(),
        ));
    }
    let already = req.already_invested_minor.unwrap_or(0);
    if !(0..=100_000_000_000_000).contains(&already) {
        return Err(AppError::BadRequest(
            "the amount already invested is out of range".into(),
        ));
    }
    let frequency = req.frequency.as_deref().unwrap_or("monthly");
    if !["weekly", "monthly", "yearly"].contains(&frequency) {
        return Err(AppError::BadRequest(
            "an investment plan repeats weekly, monthly or yearly".into(),
        ));
    }
    if req.from_past_payments && (req.kind == "fd" || req.end_on.is_some()) {
        return Err(AppError::BadRequest(
            "payments that repeat can be saved as a SIP, an RD or another plan, not as an FD"
                .into(),
        ));
    }
    if req.ended && !req.from_past_payments {
        return Err(AppError::BadRequest(
            "a plan can only be added as ended from payments you already have".into(),
        ));
    }
    if req.end_on.is_some_and(|e| e < req.start_on) {
        return Err(AppError::BadRequest(
            "the last instalment can't be before the first".into(),
        ));
    }
    let from: Option<String> = sqlx::query_scalar(
        "SELECT currency FROM accounts WHERE id = $1 AND user_id = $2 AND NOT archived AND type NOT IN ('investment', 'loan')",
    )
    .bind(req.from_account_id)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await?;
    let currency = from.ok_or_else(|| {
        AppError::BadRequest("pick the bank or cash account the money comes from".into())
    })?;

    let own_account = req.account_id.is_none();
    let account_id: Uuid = if let Some(id) = req.account_id {
        if already > 0 {
            return Err(AppError::BadRequest(
                "this account already has its own opening balance. Leave “already invested” empty"
                    .into(),
            ));
        }
        let same: Option<String> = sqlx::query_scalar(
            "SELECT currency FROM accounts a WHERE id = $1 AND user_id = $2 AND NOT archived AND type = 'investment'
               AND NOT EXISTS (SELECT 1 FROM investment_plans p WHERE p.account_id = a.id)",
        )
        .bind(id)
        .bind(user.id)
        .fetch_optional(&state.db)
        .await?;
        if same.as_deref() != Some(currency.as_str()) {
            return Err(AppError::BadRequest(format!(
                "pick an investment account in {currency} that has no plan yet"
            )));
        }
        // Another date would record the same deposit a second time.
        if req.kind == "fd" {
            let made: Option<NaiveDate> = sqlx::query_scalar(
                "SELECT occurred_on FROM transactions WHERE account_id = $1 AND transfer_dir = 'in' AND amount_minor = $2 AND deleted_at IS NULL
                 ORDER BY abs(occurred_on - $3) LIMIT 1",
            )
            .bind(id)
            .bind(req.amount_minor)
            .bind(req.start_on)
            .fetch_optional(&state.db)
            .await?;
            if let Some(d) = made.filter(|d| (*d - req.start_on).num_days().abs() > 3) {
                return Err(AppError::BadRequest(format!(
                    "This account already has a deposit of this amount, made on {}. Use that date, or leave the account empty for a new deposit.",
                    d.format("%-d %b %Y")
                )));
            }
        }
        id
    } else {
        sqlx::query_scalar(
            "INSERT INTO accounts (user_id, name, type, currency, opening_balance_minor) VALUES ($1,$2,'investment',$3,$4) RETURNING id",
        )
        .bind(user.id)
        .bind(&name)
        .bind(&currency)
        .bind(already)
        .fetch_one(&state.db)
        .await?
    };

    let one_time = req.kind == "fd";
    let rule = NewRule {
        kind: "transfer".into(),
        amount_minor: req.amount_minor,
        account_id: req.from_account_id,
        to_account_id: Some(account_id),
        category_id: None,
        payee: Some(name.clone()),
        note: None,
        frequency: if one_time {
            "monthly".into()
        } else {
            frequency.into()
        },
        interval_n: Some(if one_time {
            1
        } else {
            req.interval_n.unwrap_or(1)
        }),
        day_of_month: None,
        last_day_of_month: false,
        start_on: req.start_on,
        end_on: if one_time { None } else { req.end_on },
        max_occurrences: one_time.then_some(1),
        mode: Some("auto_post".into()),
        variable: None,
        subscription: None,
        from_transaction: None,
        ended_on: None,
        remind_days: None,
    };
    let rule_id = match insert_rule(&state, user.id, rule).await {
        Ok(id) => id,
        Err(e) => {
            // Leave nothing behind: a new account existed only for this plan.
            if own_account {
                let _ = sqlx::query("DELETE FROM accounts WHERE id = $1")
                    .bind(account_id)
                    .execute(&state.db)
                    .await;
            }
            return Err(e);
        }
    };
    let plan_id: Uuid = sqlx::query_scalar(
        "INSERT INTO investment_plans (user_id, account_id, rule_id, kind, name, notes, maturity_on, own_account) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
    )
    .bind(user.id)
    .bind(account_id)
    .bind(rule_id)
    .bind(&req.kind)
    .bind(&name)
    .bind(notes)
    .bind(req.maturity_on)
    .bind(own_account)
    .fetch_one(&state.db)
    .await?;
    if req.from_past_payments {
        if let Err(e) = move_past(&state, user.id, &req, rule_id, account_id).await {
            // As above: a plan without its payments is not what was asked for. The plan goes with its account.
            let _ = sqlx::query("DELETE FROM recurring_rules WHERE id = $1")
                .bind(rule_id)
                .execute(&state.db)
                .await;
            let q = if own_account {
                "DELETE FROM accounts WHERE id = $1"
            } else {
                "DELETE FROM investment_plans WHERE account_id = $1"
            };
            let _ = sqlx::query(q).bind(account_id).execute(&state.db).await;
            return Err(e);
        }
    }
    // Instalments already due (a plan that started earlier) post now, matching entries you imported.
    run_due(&state.db, state.cache.as_deref()).await?;
    Ok(Json(load(&state, user.id, plan_id).await?))
}

/// Moves a suggestion's payments into the new plan, and ends it if it has stopped.
async fn move_past(
    state: &AppState,
    uid: Uuid,
    req: &NewPlan,
    rule_id: Uuid,
    account_id: Uuid,
) -> AppResult<()> {
    let mut tx = state.db.begin().await?;
    let only = match req.from_transaction {
        Some(seed) => Some(
            crate::series::members(
                &mut tx,
                uid,
                seed,
                req.frequency.as_deref().unwrap_or("monthly"),
                req.interval_n.unwrap_or(1),
            )
            .await?,
        ),
        None => None,
    };
    let before = req
        .ended_on
        .filter(|_| req.ended)
        .map_or(req.start_on, |e| {
            req.start_on.min(e + chrono::Duration::days(1))
        });
    let moved = adopt_past_transfers(
        &mut tx,
        (uid, rule_id, account_id),
        req.from_account_id,
        req.amount_minor,
        before,
        only.as_deref(),
    )
    .await?;
    if moved == 0 {
        return Err(AppError::BadRequest(
            "those payments aren't there any more, so refresh the page and try again".into(),
        ));
    }
    if req.ended {
        sqlx::query("UPDATE recurring_rules SET status = 'ended' WHERE id = $1")
            .bind(rule_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn load(state: &AppState, uid: Uuid, id: Uuid) -> AppResult<PlanOut> {
    Ok(
        sqlx::query_as::<_, PlanOut>(&format!("{} WHERE p.id = $1 AND p.user_id = $2", select()))
            .bind(id)
            .bind(uid)
            .fetch_one(&state.db)
            .await?,
    )
}

#[derive(Deserialize)]
struct PlanPatch {
    name: String,
    notes: Option<String>,
    /// Always the full value: null clears the date.
    maturity_on: Option<NaiveDate>,
    kind: Option<String>,
    already_invested_minor: Option<i64>,
    /// The instalments: amount, account, dates and how often, for those to come or (scope "all") from the start.
    #[serde(flatten)]
    change: RuleFields,
}

#[derive(Deserialize)]
struct RuleFields {
    scope: Option<String>,
    amount_minor: Option<i64>,
    from_account_id: Option<Uuid>,
    frequency: Option<String>,
    interval_n: Option<i32>,
    last_day_of_month: Option<bool>,
    start_on: Option<NaiveDate>,
    next_run_on: Option<NaiveDate>,
    #[serde(default, deserialize_with = "double_opt")]
    end_on: Option<Option<NaiveDate>>,
    /// See the fields of the same name on a recurring rule.
    status: Option<String>,
    closed_on: Option<NaiveDate>,
}

/// Changes anything about a plan, running or not.
async fn update(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<PlanPatch>,
) -> AppResult<Json<PlanOut>> {
    let name = clean_name(&req.name)?;
    let notes = clean_notes(req.notes.as_deref())?;
    let f = req.change;
    if f.amount_minor.is_some_and(|a| a <= 0) {
        return Err(AppError::BadRequest(
            "enter the amount you put in each time".into(),
        ));
    }
    if req.kind.as_deref().is_some_and(|k| !KINDS.contains(&k)) {
        return Err(AppError::BadRequest("invalid plan type".into()));
    }
    if req
        .already_invested_minor
        .is_some_and(|a| !(0..=100_000_000_000_000).contains(&a))
    {
        return Err(AppError::BadRequest(
            "the amount already invested is out of range".into(),
        ));
    }
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let mut tx = state.db.begin().await?;
    let (account_id, rule_id, was): (Uuid, Option<Uuid>, String) = sqlx::query_as(
        "SELECT account_id, rule_id, kind FROM investment_plans WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let kind = req.kind.unwrap_or_else(|| was.clone());
    sqlx::query(
        "UPDATE investment_plans SET name = $2, notes = $3, maturity_on = $4, kind = $5 WHERE id = $1",
    )
    .bind(id)
    .bind(&name)
    .bind(notes)
    .bind(req.maturity_on)
    .bind(&kind)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE accounts SET name = $2, opening_balance_minor = COALESCE($3, opening_balance_minor) WHERE id = $1")
        .bind(account_id)
        .bind(&name)
        .bind(req.already_invested_minor)
        .execute(&mut *tx)
        .await?;
    if let Some(from) = f.from_account_id {
        check_source(&mut tx, user.id, from, account_id).await?;
    }
    if let Some(rule_id) = rule_id {
        let mut change = RuleChange {
            scope: f.scope,
            amount_minor: f.amount_minor,
            account_id: f.from_account_id,
            frequency: f.frequency,
            interval_n: f.interval_n,
            last_day_of_month: f.last_day_of_month,
            start_on: f.start_on,
            next_run_on: f.next_run_on,
            end_on: f.end_on,
            status: f.status,
            closed_on: f.closed_on,
            ..Default::default()
        };
        // An FD is one deposit and the others repeat, so going from one to the other was a mistake at the start.
        if (kind == "fd") != (was == "fd") {
            change.scope = Some("all".into());
            change.next_run_on = None;
            change.max_occurrences = Some((kind == "fd").then_some(1));
        }
        if kind == "fd" {
            change.end_on = Some(None);
        }
        // The payments keep the names they have.
        sqlx::query("UPDATE recurring_rules SET payee = $2 WHERE id = $1")
            .bind(rule_id)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
        change_rule(&mut tx, user.id, rule_id, &change, today).await?;
    }
    tx.commit().await?;
    run_due(&state.db, state.cache.as_deref()).await?;
    Ok(Json(load(&state, user.id, id).await?))
}

/// The account money comes from: one of the user's own, in the plan's currency. One already in use may be archived.
async fn check_source(
    conn: &mut sqlx::PgConnection,
    uid: Uuid,
    from: Uuid,
    plan_account: Uuid,
) -> AppResult<()> {
    let found: Option<(String, String)> = sqlx::query_as(
        "SELECT a.currency, p.currency FROM accounts a, accounts p
         WHERE a.id = $1 AND a.user_id = $2 AND a.type NOT IN ('investment', 'loan') AND p.id = $3",
    )
    .bind(from)
    .bind(uid)
    .bind(plan_account)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((theirs, ours)) = found else {
        return Err(AppError::BadRequest(
            "pick the bank or cash account the money comes from".into(),
        ));
    };
    if theirs != ours {
        return Err(AppError::BadRequest(format!(
            "this plan is in {ours} and that account is in {theirs}, so money can't move between them. Pick an account in {ours}, or delete the plan and add it again"
        )));
    }
    Ok(())
}

/// Starts a stopped plan again from its next instalment. The ones missed meanwhile are not made up.
async fn resume(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<PlanOut>> {
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let mut tx = state.db.begin().await?;
    // A deposit has nothing more to pay in, so only the plan opens again.
    let rule_id: Option<Uuid> =
        sqlx::query_scalar("SELECT CASE WHEN kind <> 'fd' THEN rule_id END FROM investment_plans WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    if let Some(rule_id) = rule_id {
        let change = RuleChange {
            status: Some("active".into()),
            ..Default::default()
        };
        change_rule(&mut tx, user.id, rule_id, &change, today).await?;
    }
    sqlx::query("UPDATE investment_plans SET closed_at = NULL WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    run_due(&state.db, state.cache.as_deref()).await?;
    Ok(Json(load(&state, user.id, id).await?))
}

/// Deletes a plan that was a mistake, with its account. Instalments the app added go, and payments that really
/// happened are ordinary spending again.
async fn remove(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let (account_id, rule_id, own): (Uuid, Option<Uuid>, bool) = sqlx::query_as(
        "SELECT account_id, rule_id, own_account FROM investment_plans WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if let Some(rule_id) = rule_id {
        if !own {
            // Transfers to an account that stays are still transfers. Only what the schedule added goes.
            sqlx::query(
                "WITH kept AS (UPDATE recurring_occurrences o SET transaction_id = NULL FROM transactions t
                     WHERE o.rule_id = $1 AND t.id = o.transaction_id AND t.idempotency_key IS DISTINCT FROM 'rec:' || o.rule_id || ':' || o.due_on
                     RETURNING t.transfer_pair_id)
                 UPDATE transactions SET recurring_rule_id = NULL WHERE transfer_pair_id IN (SELECT transfer_pair_id FROM kept)",
            )
            .bind(rule_id)
            .execute(&mut *tx)
            .await?;
        }
        undo_rule(&mut tx, user.id, rule_id).await?;
    }
    let (entries, used): (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM transactions WHERE account_id = $1 AND deleted_at IS NULL),
                EXISTS (SELECT 1 FROM recurring_rules WHERE account_id = $1 OR to_account_id = $1)
                OR EXISTS (SELECT 1 FROM import_batches WHERE account_id = $1)",
    )
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if !own || entries > 0 || used {
        // The account holds more than the plan put there, so it stays, with what is in it.
        sqlx::query("DELETE FROM investment_plans WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(Json(
            serde_json::json!({ "ok": true, "account_kept": true }),
        ));
    }
    // Only halves of transfers that are gone are left in it.
    sqlx::query("DELETE FROM transactions WHERE account_id = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM accounts WHERE id = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct Withdraw {
    to_account_id: Uuid,
    /// What reached the account, with any interest or growth.
    amount_minor: i64,
    on: Option<NaiveDate>,
    /// Nothing is left in it: the difference from what was put in is what it earned or lost.
    #[serde(default)]
    close: bool,
}

/// Records money coming back from a plan. It is one entry on the bank's side, as on its statement, and joins the one
/// that is already there. What the plan earned is income on the plan's own account, and a loss is an expense there.
async fn withdraw(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<Withdraw>,
) -> AppResult<Json<PlanOut>> {
    if !(1..=100_000_000_000_000).contains(&req.amount_minor) {
        return Err(AppError::BadRequest(
            "enter the amount that reached your bank".into(),
        ));
    }
    let (today, _) = crate::insights::today_for(&state, user.id).await?;
    let on = req.on.unwrap_or(today);
    if on > today {
        return Err(AppError::BadRequest(
            "the money can't have arrived in the future. Record it once it is in your bank".into(),
        ));
    }
    let mut tx = state.db.begin().await?;
    let account: Option<Uuid> = sqlx::query_scalar(
        "SELECT account_id FROM investment_plans WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?;
    let account = account.ok_or(AppError::NotFound)?;
    // Read with the plan locked, so that the same click twice doesn't take the same money out twice.
    let plan = load(&state, user.id, id).await?;
    if plan.invested_minor <= 0 {
        return Err(AppError::Conflict(
            "All the money of this plan is already back. Nothing is left to record.".into(),
        ));
    }
    check_source(&mut tx, user.id, req.to_account_id, account).await?;
    let earned = req.amount_minor - plan.invested_minor;
    let entry = |kind: &str, amount: i64, category: Option<Uuid>, payee: String| NewTxn {
        kind: kind.into(),
        amount_minor: amount,
        account_id: account,
        to_account_id: None,
        category_id: category,
        occurred_on: on,
        payee: Some(payee.chars().take(200).collect()),
        note: None,
        tags: vec![],
        splits: vec![],
        recurring_rule_id: None,
        idempotency_key: None,
    };
    let moved = entry("transfer", req.amount_minor, None, plan.name.clone());
    let pair = Uuid::new_v4();
    for (acct, dir) in [(account, "out"), (req.to_account_id, "in")] {
        add_half(
            &mut tx,
            (user.id, pair),
            (acct, dir),
            &moved,
            &plan.currency,
        )
        .await?;
    }
    if earned > 0 {
        let wanted = if ["fd", "rd"].contains(&plan.kind.as_str()) {
            "interest"
        } else {
            "capital gains"
        };
        let category: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM categories WHERE user_id = $1 AND kind = 'income' AND lower(name) = $2 LIMIT 1",
        )
        .bind(user.id)
        .bind(wanted)
        .fetch_optional(&mut *tx)
        .await?;
        let e = entry(
            "income",
            earned,
            category,
            format!("{} earnings", plan.name),
        );
        create_txn(&mut tx, user.id, &e).await?;
    } else if earned < 0 && req.close {
        let e = entry("expense", -earned, None, format!("{} loss", plan.name));
        create_txn(&mut tx, user.id, &e).await?;
    }
    if req.close {
        sqlx::query(
            "UPDATE investment_plans SET closed_at = COALESCE(closed_at, now()) WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if let Some(rule) = plan.rule_id {
            sqlx::query("UPDATE recurring_rules SET status = 'ended' WHERE id = $1")
                .bind(rule)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(Json(load(&state, user.id, id).await?))
}

/// Stops the plan: no more instalments are created. What was put in so far stays in the account and in history.
async fn stop(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let mut tx = state.db.begin().await?;
    let rule_id: Option<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE investment_plans SET closed_at = now() WHERE id = $1 AND user_id = $2 AND closed_at IS NULL RETURNING rule_id",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?;
    let rule_id = rule_id.ok_or(AppError::NotFound)?;
    if let Some(rule_id) = rule_id {
        sqlx::query("UPDATE recurring_rules SET status = 'ended' WHERE id = $1")
            .bind(rule_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/investments", get(list).post(create))
        .route("/investments/{id}", patch(update).delete(remove))
        .route("/investments/{id}/resume", post(resume))
        .route("/investments/{id}/stop", post(stop))
        .route("/investments/found", get(found))
        .route("/investments/{id}/withdraw", post(withdraw))
}
