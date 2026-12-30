import { uuid } from "./id";

export class ApiError extends Error {
  status: number;
  constructor(message: string, status: number) {
    super(message);
    this.status = status;
  }
}

/** Last GET results per path, so revisiting a page paints instantly while fresh data loads. Cleared on login/logout. */
export const apiCache = new Map<string, unknown>();

const OFFLINE_MSG = "Can't reach the server. Check your connection and try again.";
const LATE_MSG = "The server is taking too long to answer. Please try again in a moment.";
const SERVER_MSG = "The server tripped over its own shoelaces. Give it a moment and try again.";
const GARBLED_MSG = "The server sent back something we couldn't read. Try again in a moment.";

/** Best-effort message for any thrown value, for use in catch blocks. */
export function errMsg(e: unknown, fallback = "Something went wrong. Please try again."): string {
  return e instanceof Error && e.message ? e.message : fallback;
}

/** Sends the browser to sign-in. Hard navigation on purpose: drops all in-memory state for the signed-out user. */
function redirectToLogin(): never {
  // Only claim the session "ended" if this browser had one; a first visit just gets the plain sign-in page.
  let had = false;
  try { had = localStorage.getItem("fin.signedin") === "1"; localStorage.removeItem("fin.signedin"); } catch { /* storage blocked */ }
  window.location.href = had ? "/login?expired=1" : "/login";
  throw new ApiError("Please sign in", 401);
}

/** Keys of changes whose outcome never reached us, by what was sent. */
const unsettled = new Map<string, { key: string; at: number }>();
/** After this, the same details again are more likely a second entry than a second try. */
const SAME_TRY = 10 * 60_000;

/** How long to wait for an answer to begin: a little longer than the server gives itself, so its own message comes first. */
const PATIENCE = 70_000;
/** For files going up or statements being read. */
const LONG_PATIENCE = 190_000;
class Late extends Error {}

async function within(ms: number, url: string, init: RequestInit): Promise<Response> {
  const stop = new AbortController();
  const timer = setTimeout(() => stop.abort(new Late()), ms);
  const cancel = () => stop.abort(init.signal?.reason);
  init.signal?.addEventListener("abort", cancel);
  try {
    return await fetch(url, { ...init, signal: stop.signal });
  } finally {
    clearTimeout(timer);
  }
}

const pause = (ms: number) => new Promise((done) => setTimeout(done, ms));

/**
 * fetch(), sent again when the connection drops or the server is briefly away. Changes carry an Idempotency-Key, so the
 * API makes them once however often they arrive. If it still fails, pressing Save again with the same details reuses the
 * key, in case the first one did get through.
 */
async function send(path: string, init: RequestInit): Promise<Response> {
  const url = `/api/v1${path}`;
  const method = (init.method ?? "GET").toUpperCase();
  const read = method === "GET" || method === "HEAD";
  const headers = new Headers(init.headers);
  // These aren't covered by keys (their answers can hold secrets), so they are only ever sent once.
  const once = !read && /^\/(?:auth|admin|me)\//.test(path);
  const what = `${method} ${path} ${init.body instanceof File ? `${init.body.name} ${init.body.size} ${init.body.lastModified}` : String(init.body ?? "")}`;
  if (!read && !once && !headers.has("Idempotency-Key")) {
    const before = unsettled.get(what);
    headers.set("Idempotency-Key", before && Date.now() - before.at < SAME_TRY ? before.key : uuid());
  }
  const key = headers.get("Idempotency-Key");
  const patience = init.body instanceof Blob || /^\/imports\//.test(path) ? LONG_PATIENCE : PATIENCE;
  const waits = once ? [] : [400, 1200];
  for (let i = 0; ; i++) {
    let res: Response | null = null;
    let error: unknown;
    try { res = await within(patience, url, { credentials: "same-origin", ...init, headers }); } catch (e) { error = e; }
    const away = !res || [502, 503, 504].includes(res.status);
    // Having waited that long once, trying again is for the person to decide.
    const late = error instanceof Late || res?.status === 504;
    const again = i < waits.length && away && !late && !init.signal?.aborted && navigator.onLine !== false;
    if (again) {
      await pause(waits[i]);
      continue;
    }
    // "Still being saved" leaves it as open as no answer at all.
    const open = away || res?.status === 408 || (res?.status === 409 && (await res.clone().text()).includes('"in_progress"'));
    if (key && open) unsettled.set(what, { key, at: Date.now() });
    else unsettled.delete(what);
    if (!res) throw error;
    return res;
  }
}

/**
 * fetch() against the API with the shared failure handling: network errors become a friendly ApiError and a 401
 * (outside /auth/) sends the user to sign-in. Use it for anything that needs the raw Response (downloads, uploads).
 */
export async function apiFetch(path: string, init: RequestInit = {}): Promise<Response> {
  let res: Response;
  try {
    res = await send(path, init);
  } catch (e) {
    throw new ApiError(e instanceof Late ? LATE_MSG : OFFLINE_MSG, 0);
  }
  if (res.status === 401 && !path.startsWith("/auth/") && typeof window !== "undefined") redirectToLogin();
  return res;
}

/** Turns a failed Response into an ApiError with the best available message. */
async function failure(res: Response, what?: string): Promise<ApiError> {
  let msg: string | undefined;
  try { msg = JSON.parse(await res.text())?.error?.message; } catch { /* not JSON */ }
  if (typeof msg !== "string" || !msg) msg = res.status >= 500 ? SERVER_MSG : `${what ?? "That request"} didn't go through (error ${res.status}).`;
  return new ApiError(msg, res.status);
}

export async function api<T = unknown>(
  path: string,
  opts: { method?: string; body?: unknown; headers?: Record<string, string> } = {},
): Promise<T> {
  if (path.startsWith("/auth/")) apiCache.clear();
  const res = await apiFetch(path, {
    method: opts.method ?? "GET",
    headers: { ...(opts.body !== undefined ? { "Content-Type": "application/json" } : {}), ...opts.headers },
    body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
  });
  if (!res.ok) throw await failure(res);
  let text: string;
  try { text = await res.text(); } catch { throw new ApiError(OFFLINE_MSG, 0); }
  if (!text) return null as T;
  try {
    return JSON.parse(text) as T;
  } catch {
    throw new ApiError(res.status >= 500 ? SERVER_MSG : GARBLED_MSG, res.status);
  }
}

/** Fetches a file from the API and saves it, with the same sign-in and error handling as api(). */
export async function downloadFile(path: string, filename: string, init: RequestInit = {}) {
  const res = await apiFetch(path, init);
  if (!res.ok) throw await failure(res, "That download");
  const url = URL.createObjectURL(await res.blob());
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

// ---- Types (mirror the Rust API) ----
export type Kind = "income" | "expense" | "transfer";

export interface Profile {
  id: string; email: string; display_name: string; is_admin: boolean;
  base_currency: string; locale: string; timezone: string; date_format: string; first_day_of_week: number;
  must_change_password: boolean; onboarded: boolean; has_password: boolean; email_verified: boolean; email_notifications: boolean; totp_enabled: boolean;
}
export interface AuthProvider { id: string; name: string; kind: string }
export interface LinkedIdentity { id: string; provider: string; provider_name: string; email: string | null; created_at: string }
export interface Account {
  id: string; name: string; type: string; currency: string;
  opening_balance_minor: number; balance_minor: number; archived: boolean;
  /** Credit cards only. Available credit = limit + balance (balance is negative when money is owed). */
  credit_limit_minor: number | null;
  /** Credit cards only: the day of the month a bill is due. */
  due_day: number | null;
  /** The user is told when the balance is below this. */
  low_balance_minor: number | null;
  /** The plan or loan that owns it, and where it is changed. */
  belongs_to: "investment" | "loan" | null;
  /** Its loan is paid off or its plan is closed, and nothing is left in it. Kept for its history. */
  finished: boolean;
}
/** Accounts that new entries can go on. */
export const inUse = (a: Account) => !a.archived && !a.finished;
export interface Category {
  id: string; parent_id: string | null; name: string; kind: "income" | "expense";
  icon: string | null; color: string | null;
}
export interface Txn {
  id: string; account_id: string; account_name: string; category_id: string | null; category_name: string | null;
  kind: Kind; amount_minor: number; currency: string; occurred_on: string; payee: string | null; note: string | null;
  transfer_pair_id: string | null; transfer_dir: string | null;
  counterpart_account_id: string | null; counterpart_account_name: string | null;
  recurring_rule_id: string | null; tags: string[];
  /** The repeating item it is a payment of. */
  recurring_type: "subscription" | "investment" | "loan" | "regular" | null; recurring_name: string | null;
  split_category_ids: string[]; split_category_names: string[]; split_amounts: number[];
  /** Money credited to a credit card: a refund reduces spending; a payment isn't linked to the account it came from yet. */
  card_credit: "refund" | "payment" | null;
  /** For a transfer: the account and category of the half that is an entry of its own, which it goes back to. */
  own_account_id: string | null; own_category_id: string | null;
  /** The app added it for a past date and nothing confirms it, so the account’s balance leaves it out. */
  uncounted: boolean;
}
/** An account whose balance includes old payments that nothing confirms. */
export interface UnconfirmedPayments { account_id: string; name: string; currency: string; count: number; effect_minor: number; balance_minor: number; balance_without_minor: number }
/** What a filtered list adds up to, in the currency of the account it is limited to, otherwise the base currency. Card refunds are taken off spending. */
export interface TxnTotals { count: number; currency: string; income_minor: number; expense_minor: number; moved_in_minor: number; moved_out_minor: number; unconverted: number }
export interface TxnList { items: Txn[]; next_cursor: string | null }
export interface Budget {
  id: string; category_id: string | null; category_name: string | null; amount_minor: number; spent_minor: number;
  period: "weekly" | "monthly" | "quarterly" | "yearly"; rollover: boolean; carried_minor: number; period_start: string; period_end: string;
  recurring_spent_minor: number; upcoming_committed_minor: number;
}
export interface Dashboard {
  net_balance_minor: number;
  /** Bank, savings, cash and wallet accounts only, and what is owed on credit cards. */
  available_minor: number; card_debt_minor: number;
  income_minor: number; expense_minor: number; refunds_minor: number;
  by_category: { category_id: string | null; name: string; total_minor: number }[];
  series: { bucket: string; income_minor: number; expense_minor: number }[];
  series_unit: "day" | "month";
  budgets: Budget[]; subscription_monthly_minor: number; recent: Txn[];
}
export interface Rule {
  id: string; kind: Kind; amount_minor: number; account_id: string; account_name: string;
  to_account_id: string | null; category_id: string | null; category_name: string | null;
  payee: string | null; note: string | null; frequency: string; interval_n: number;
  day_of_month: number | null; last_day_of_month: boolean; start_on: string;
  /** The first payment it covers: before start_on for a plan made from payments already recorded. */
  first_on: string; last_paid_on: string | null; end_on: string | null;
  max_occurrences: number | null; occurrences_generated: number; next_run_on: string;
  mode: "auto_post" | "confirm"; status: "active" | "paused" | "ended"; subscription_id: string | null;
  service_name: string | null; currency: string; variable: boolean;
  /** Its next dates, in order, including any the user skipped. Empty unless it is active. */
  coming: { date: string; amount_minor: number; skipped: boolean }[];
  /** How many days before it is due the user is told. 0 is never. */
  remind_days: number;
  /** It pays into an investment plan. */
  plan: boolean;
  /** It is the EMI of a loan. */
  loan: boolean;
}
export interface Pending {
  id: string; rule_id: string; due_on: string; kind: Kind; amount_minor: number;
  payee: string | null; account_name: string; currency: string; category_name: string | null; variable: boolean;
}
export interface UpcomingItem {
  /** A card bill and a deposit that matures follow from the account, not from a rule. */
  date: string; rule_id: string | null; occurrence_id: string | null; kind: Kind | "card_bill" | "maturity"; amount_minor: number;
  label: string; account_id: string; account_name: string; currency: string; pending: boolean; projected_balance_minor: number;
  /** A later card bill, worked out from usual spending. */
  estimate: boolean;
}
export interface Subscription {
  id: string; rule_id: string; service_name: string; billing_cycle: string; amount_minor: number;
  monthly_equivalent_minor: number; yearly_equivalent_minor: number; next_renewal_on: string;
  trial_ends_on: string | null; cancel_url: string | null; notes: string | null; account_name: string; currency: string;
  category_name: string | null; status: string; remind_days_before: number; cancelled_at: string | null;
  last_change_old_minor: number | null; last_change_new_minor: number | null; last_change_on: string | null;
  /** Its payments on record. */
  first_paid_on: string | null; last_paid_on: string | null; payments: number;
  /** The day it stopped, for one that has ended. */
  ended_on: string | null;
  /** Another one to the same service took over, so ending it saved nothing. */
  replaced: boolean;
}
export interface SubsResp { items: Subscription[]; monthly_total_minor: number; yearly_total_minor: number; saved_yearly_total_minor: number }
export interface InvestmentPlan {
  id: string; kind: "sip" | "rd" | "fd" | "other"; name: string; notes: string | null; account_id: string; rule_id: string | null;
  currency: string; invested_minor: number; put_in_minor: number; earned_minor: number; already_invested_minor: number; instalment_minor: number | null; frequency: string | null; interval_n: number | null;
  next_instalment_on: string | null; from_account_id: string | null; from_account_name: string | null; maturity_on: string | null;
  status: "active" | "ended" | "closed"; monthly_equivalent_minor: number;
  /** Instalments that nothing confirms: put in, but not taken off the paying account’s balance. */
  not_found_count: number; not_found_minor: number;
}
/** A fixed deposit seen in the transactions, still recorded as spending, and the credit that looks like it coming back. */
export interface FoundDeposit {
  transaction_id: string; payee: string; account_id: string; account_name: string; currency: string; amount_minor: number; opened_on: string;
  back_minor: number | null; back_on: string | null; back_account_id: string | null;
}
export interface InvestmentsResp { items: InvestmentPlan[]; invested_total_minor: number; monthly_total_minor: number }
export interface Loan {
  id: string; name: string; account_id: string; rule_id: string | null; currency: string; notes: string | null;
  annual_rate: number; borrowed_minor: number | null; owed_minor: number; interest_paid_minor: number;
  emi_minor: number | null; next_emi_on: string | null; from_account_id: string | null; from_account_name: string | null;
  /** Null when no EMI is due, or the EMI doesn’t cover the interest. */
  emis_left: number | null; ends_on: string | null; interest_left_minor: number | null;
  status: "active" | "closed";
}
export interface LoanSchedule {
  currency: string; interest_minor: number; emis_saved: number; interest_saved_minor: number;
  items: { on: string; pays_minor: number; interest_minor: number; principal_minor: number; left_minor: number }[];
}
export interface TagUse { id: string; name: string; count: number }
export interface CategoryRule { id: string; pattern: string; category_id: string; category_name: string; kind: "income" | "expense" }
export interface DeletedTxn {
  id: string; kind: Kind; transfer_dir: string | null; amount_minor: number; currency: string; occurred_on: string;
  payee: string | null; account_name: string; category_name: string | null; deleted_at: string;
}
export interface TxnChange {
  action: string; changed_at: string;
  snapshot: { kind: Kind; amount_minor: number; currency: string; occurred_on: string; payee: string | null; note: string | null; category_id: string | null; account_id: string; deleted_at: string | null };
}
export interface Suggestion {
  key: string; payee: string; frequency: "daily" | "weekly" | "monthly" | "yearly";
  /** The latest of its payments. Sent when it is added, so its payments become the item’s history. */
  transaction_id: string; kind: "expense" | "income"; dates: string[];
  interval_n: number; amount_minor: number; currency: string;
  account_id: string; account_name: string; category_id: string | null; category_name: string | null;
  occurrences: number; first_on: string; last_on: string; next_on: string; yearly_cost_minor: number;
  /** A charge was due and never came: it may have ended, and next_on is only a possible restart date. */
  lapsed: boolean;
  /** What the bank’s text hints at, if anything. */
  investment: "sip" | "rd" | null;
  /** To a service people only pay for by subscription. */
  service: boolean;
  /** Ignored before. Only listed when looking at everything again. */
  dismissed: boolean;
}
/** What one payment looks like as a repeating item, and the same service at the price before or after it. */
export interface Repeats {
  found: Suggestion; related: Suggestion[];
  /** Running items for the same thing: at this amount (its payments belong there), or still at the price from before. */
  existing: { rule_id: string; name: string; amount_minor: number; currency: string; same: boolean; close_on: string }[];
}
export interface Notification { id: string; kind: string; message: string; link: string | null; read_at: string | null; created_at: string }

export interface CurrencyInfo { code: string; name: string; symbol: string | null; minor_digits: number }
export interface CurrenciesResp { items: CurrencyInfo[]; rates_as_of: string | null; fetched_at: string | null }
export interface CurrencyPreview {
  from: string; to: string; rate: number | null; rate_as_of: string | null;
  accounts: { id: string; name: string; currency: string; balance_minor: number; converted_balance_minor: number | null; relabeled_balance_minor: number | null; rate: number | null; rate_as_of: string | null }[];
  transactions: number; recurring_rules: number; budgets: number;
}
export type CurrencyMode = "keep" | "convert" | "relabel";

export interface Holding {
  id: string; name: string; class: string; is_liability: boolean; currency: string; archived: boolean;
  value_minor: number | null; value_as_of: string | null; base_value_minor: number | null;
}
export interface NetWorth {
  currency: string; assets_minor: number; liabilities_minor: number; net_minor: number;
  by_class: { class: string; total_minor: number }[];
  trend: { month: string; assets_minor: number; liabilities_minor: number; net_minor: number }[];
  unconverted: number;
}
export interface Contribution { id: string; amount_minor: number; made_on: string; note: string | null }
export interface HoldingValue { as_of: string; value_minor: number }
export interface Goal {
  id: string; name: string; target_minor: number; currency: string; target_date: string | null;
  account_id: string | null; account_name: string | null; archived: boolean;
  saved_minor: number; pace_minor: number; percent: number; remaining_minor: number;
  kind: "goal" | "sinking"; added_this_month_minor: number; set_aside_minor: number | null; set_aside_left_minor: number | null;
  suggested_monthly_minor: number | null; projected_completion: string | null;
  status: "reached" | "overdue" | "behind" | "on_track" | "in_progress";
}

export interface ForecastItem { date: string; label: string; kind: string; delta_minor: number; rule_id: string | null }
export interface ForecastDay { date: string; committed_minor: number; expected_minor: number }
export interface Forecast {
  currency: string; days: number; start_balance_minor: number; daily_spend_minor: number; min_balance_minor: number;
  series: ForecastDay[]; items: ForecastItem[];
  first_breach: { date: string; balance_minor: number; items: ForecastItem[] } | null;
  lowest: ForecastDay | null;
  safe_to_spend: { week_minor: number; per_day_minor: number; committed_minor: number; goals_minor: number };
}
export interface Insight { id: string; kind: string; tone: "info" | "good" | "watch"; title: string; detail: string; link: string | null }
export interface Compare {
  currency: string;
  current: { label: string; from: string; to: string; income_minor: number; expense_minor: number };
  previous: { label: string; from: string; to: string; income_minor: number; expense_minor: number };
  categories: { category_id: string | null; category: string; current_minor: number; previous_minor: number; delta_minor: number; delta_pct: number | null }[];
}

export interface ImportMapping {
  header_row: number; date_col: number; description_col: number;
  amount_col: number | null; debit_col: number | null; credit_col: number | null; reference_col: number | null; indicator_col?: number | null;
  date_format: "dmy" | "mdy" | "ymd"; decimal: "." | ","; invert: boolean;
}
export interface ImportPreview {
  source_kind?: "csv" | "pdf"; delimiter: string; rows: string[][]; total_rows: number; mapping: ImportMapping | null;
  mapping_source: "saved" | "guessed" | "none"; date_ambiguous: boolean;
  already_imported: { filename: string; account_id: string; account_name: string; committed_at: string | null } | null;
  /** It reads like a credit card bill. */
  card_bill: boolean;
}
export interface ImportBatch {
  id: string; account_id: string; account_name: string; currency: string; filename: string;
  status: "staged" | "committed" | "undone"; row_count: number; added_count: number; created_at: string; committed_at: string | null;
}
export interface ImportRow {
  id: string; idx: number; occurred_on: string; amount_minor: number; description: string; payee: string;
  reference: string | null; category_id: string | null; category_source: string | null;
  flag: "new" | "duplicate" | "possible_duplicate"; skip: boolean;
  transfer_account_id: string | null; looks_like_transfer: boolean;
  /** Where the last transfer with this payee went. */
  usual_transfer_account_id: string | null;
}
/** What a statement means for its account's opening balance. See balances.rs for when each kind applies. */
export interface BalanceCheck {
  kind: "set" | "ask" | "differs" | "unclear"; from: string; to: string; first_entry_on: string | null;
  opening_now_minor: number; statement_opening_minor: number | null; statement_closing_minor: number | null; keep_opening_minor: number;
  balance_with_statement_minor: number | null; balance_with_keep_minor: number; balance_at_end_minor: number; gap: boolean;
  /** How far the account ends up from the statement's closing balance with each answer; null when they agree or it isn't known. */
  off_with_statement_minor: number | null; off_with_keep_minor: number | null;
  adds_up: boolean; checked: boolean;
}
/** What a card bill says is due. The latest bill settles what the card owes on its day. */
export interface BillCheck { due_minor: number; on: string; checked: boolean; latest: boolean; owed_otherwise_minor: number }
/** Another account that gets transfers from before its first entry. Without a first entry, the user is asked. */
export interface OtherBalance { account_id: string; name: string; first_entry_on: string | null; transfers: number; balance_now_minor: number; balance_with_minor: number }
export interface ImportDetail {
  batch: ImportBatch; rows: ImportRow[]; rejected: string[]; balance: BalanceCheck | null; bill: BillCheck | null; other_balances: OtherBalance[];
  summary: { total: number; to_import: number; skipped: number; duplicates: number; possible_duplicates: number; uncategorized: number; money_in_minor: number; money_out_minor: number };
}

export interface Tracking {
  holding_id: string; kind: "mf" | "crypto" | "stock"; symbol: string; units: string;
  last_price: string | null; last_price_currency: string | null; last_checked: string | null; last_error: string | null;
}
export interface Envelope {
  id: string; name: string; category_id: string | null; category_name: string | null; archived: boolean;
  /** Spending counts from this day on. */
  since: string;
  allocated_minor: number; spent_minor: number; remaining_minor: number;
}
export interface EnvelopeOverview {
  currency: string; to_assign_minor: number; income_this_month_minor: number; assigned_this_month_minor: number; envelopes: Envelope[];
}

export interface Anomaly { kind: "duplicate" | "high_charge" | "untracked_recurring"; title: string; detail: string; date: string | null; link: string | null }
export interface ReportSpec {
  dimension: "category" | "account" | "tag" | "payee" | "month"; kind: "expense" | "income";
  range: "30d" | "90d" | "this_month" | "last_month" | "ytd" | "12m" | "custom";
  from?: string | null; to?: string | null; account_id?: string | null; category_id?: string | null; tag_id?: string | null; payee?: string | null;
  chart?: "bar" | "pie" | "line";
}
export interface ReportResult { currency: string; minor_digits: number; from: string; to: string; total_minor: number; rows: { label: string; total_minor: number; count: number }[] }
export interface SavedReport { id: string; name: string; spec: ReportSpec; schedule: "none" | "weekly" | "monthly"; last_sent_on: string | null }
export interface AiStatus { available: boolean; enabled: boolean; model: string | null; local: boolean; disclosure: string }
export interface WhatIfResult {
  baseline: Forecast; scenario: Forecast; end_diff_minor: number; lowest_diff_minor: number; safe_to_spend_diff_minor: number;
}

/** Downloads a custom report as csv, xlsx or pdf. */
export async function downloadReport(spec: ReportSpec, format: "csv" | "xlsx" | "pdf", title?: string) {
  await downloadFile(
    "/reports/custom/export",
    `${(title || "report").replace(/[^\w.-]+/g, "-").toLowerCase()}.${format}`,
    { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ spec, format, title }) },
  );
}
