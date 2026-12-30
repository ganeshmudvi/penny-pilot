"use client";
import { useState } from "react";
import { inUse, type Account, type Category, type Kind, type Rule } from "@/lib/api";
import { minorDigits, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { categoryOptions } from "./txn-form";
import { DateField } from "./date-field";
import { AmountInput, Field, Input, Segmented, Select } from "./ui";

/** Whether a change is for the payments still to come, or corrects all of them from the first one. */
export type Scope = "future" | "all";

/** The first date on its rhythm that hasn’t passed. */
function nextFrom(rule: Rule): string {
  const today = todayStr();
  const [y, m, d] = rule.next_run_on.split("-").map(Number);
  let at = rule.next_run_on;
  for (let i = 1; at < today && i < 20000; i++) {
    const n = i * rule.interval_n;
    const months = rule.frequency === "monthly" ? n : rule.frequency === "yearly" ? 12 * n : 0;
    const days = rule.frequency === "weekly" ? 7 * n : rule.frequency === "daily" ? n : 0;
    const last = new Date(Date.UTC(y, m + months, 0)).getUTCDate();
    at = new Date(Date.UTC(y, m - 1 + months, (rule.last_day_of_month && months ? last : Math.min(d, months ? last : d)) + days)).toISOString().slice(0, 10);
  }
  return at;
}

export function useSchedule(rule: Rule) {
  const ended = rule.status === "ended";
  const [v, setV] = useState({
    life: (ended ? "ended" : "running") as "running" | "ended",
    lastPaid: (ended ? rule.end_on : null) ?? rule.last_paid_on ?? "",
    kind: rule.kind as Kind,
    amount: minorToInput(rule.amount_minor, rule.currency),
    accountId: rule.account_id,
    toAccountId: rule.to_account_id ?? "",
    categoryId: rule.category_id ?? "",
    frequency: rule.frequency,
    interval: String(rule.interval_n),
    lastDay: rule.last_day_of_month,
    first: rule.first_on,
    next: ended ? nextFrom(rule) : rule.next_run_on,
    // An end that has passed doesn’t carry over to one that is started again.
    endMode: (ended ? "never" : rule.max_occurrences ? "count" : rule.end_on ? "date" : "never") as "never" | "date" | "count",
    endOn: ended ? "" : rule.end_on ?? "",
    count: String(rule.max_occurrences ?? 12),
  });
  return { v, set: (p: Partial<typeof v>) => setV((old) => ({ ...old, ...p })) };
}
type Schedule = ReturnType<typeof useSchedule>;

/** What to send for the schedule, or the reason it can't be sent. Only what changed goes, so nothing else is touched. */
export function scheduleBody(rule: Rule, { v }: Schedule, scope: Scope, currency: string, once = false): { body: Record<string, unknown> } | { problem: string } {
  const minor = parseAmount(v.amount, currency);
  if (minor === null) return { problem: "That doesn’t look like a number. Use digits and one decimal point, for example 649.00." };
  if (minor <= 0) return { problem: "A payment of zero won’t ever move a balance. Enter the amount you actually pay." };
  if (v.kind === "transfer" && (!v.toAccountId || v.toAccountId === v.accountId)) return { problem: "A transfer needs two different accounts. Pick where the money goes." };
  const ended = rule.status === "ended";
  const closing = !once && v.life === "ended";
  const reopening = !once && ended && !closing;
  if (closing && v.lastPaid > todayStr()) return { problem: "The last payment can’t be in the future. Pick the day it was last paid, or keep it running and set when it ends." };
  if (closing && !v.lastPaid && !ended) return { problem: "Choose the day of the last payment." };
  if (reopening && v.next < todayStr()) return { problem: "The next payment can’t be in the past. Pick today or later." };
  if (closing) scope = "all";
  if (reopening) scope = "future";
  const from = scope === "all" ? v.first : v.next;
  if (!once && !closing && v.endMode === "date" && v.endOn && v.endOn < from) return { problem: "The end date is before the payment it should follow. Pick a later end date, or choose “Never”." };
  const body: Record<string, unknown> = { scope };
  const put = (key: string, now: unknown, was: unknown) => { if (now !== was) body[key] = now; };
  put("kind", v.kind, rule.kind);
  put("amount_minor", minor, rule.amount_minor);
  put("account_id", v.accountId, rule.account_id);
  if (v.kind === "transfer") put("to_account_id", v.toAccountId, rule.to_account_id);
  else put("category_id", v.categoryId || null, rule.category_id);
  if (closing) {
    if (v.lastPaid && !(ended && v.lastPaid === rule.end_on)) body.closed_on = v.lastPaid;
  } else if (reopening) Object.assign(body, { status: "active", next_run_on: v.next, end_on: null, max_occurrences: null });
  else if (scope === "all") put("start_on", v.first, rule.first_on);
  else if (!ended) put("next_run_on", v.next, rule.next_run_on);
  if (!once) {
    put("frequency", v.frequency, rule.frequency);
    put("interval_n", Number(v.interval) || 1, rule.interval_n);
    put("last_day_of_month", v.frequency === "monthly" && v.lastDay, rule.last_day_of_month);
  }
  if (!once && !closing) {
    put("end_on", v.endMode === "date" ? v.endOn || null : null, rule.end_on);
    put("max_occurrences", v.endMode === "count" ? Number(v.count) || 1 : null, rule.max_occurrences);
  }
  return { body };
}

const SCOPE_HELP: Record<Scope, string> = {
  future: "Applies to the next payment and every one after it. Payments already recorded stay as they are.",
  all: "Corrects it as if you had entered it this way from the start. Payments the app added move or change to match. Ones from your statements, or that you entered yourself, are never moved or deleted. Any that no longer fit go back to being ordinary entries.",
};
export function ScopeNote({ scope }: { scope: Scope }) {
  return <p className="text-xs text-muted">{SCOPE_HELP[scope]}</p>;
}

/** Whether it still runs or has ended, and on which day it was last paid. */
export function LifeFields({ s, question }: { s: Schedule; question: string }) {
  const { v, set } = s;
  return (
    <>
      <Field group label={question}>
        <Segmented label={question} value={v.life} onChange={(life) => set({ life })} options={[{ value: "running", label: "Yes, still running" }, { value: "ended", label: "No, it ended" }]} />
      </Field>
      {v.life === "ended" && (
        <Field label="Last payment on" hint="Nothing is scheduled after this day. Payments the app added after it are removed. Ones from your statements stay as ordinary transactions.">
          <DateField data-missing="Choose the day of the last payment." value={v.lastPaid} onChange={(lastPaid) => set({ lastPaid })} />
        </Field>
      )}
    </>
  );
}

/** How long before a bill is due the user is told. */
export function RemindField({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <Field label="Remind me (days before)" hint="A message appears under the bell. Use 0 for no reminder.">
      <Input type="number" inputMode="numeric" min={0} max={60} data-range="Enter 0 to 60 days." data-mismatch="Enter a whole number of days, from 0 to 60." value={value} onChange={(e) => onChange(e.target.value)} />
    </Field>
  );
}

/** How often it repeats. */
export function RepeatFields({ frequency, interval, onChange, daily }: { frequency: string; interval: string; onChange: (p: { frequency?: string; interval?: string }) => void; daily?: boolean }) {
  const unit: Record<string, string> = { daily: "days", weekly: "weeks", monthly: "months (3 = quarterly)", yearly: "years" };
  return (
    <div className="grid grid-cols-2 gap-3">
      <Field label="Repeats">
        <Select value={frequency} onChange={(e) => onChange({ frequency: e.target.value })}>
          {(daily || frequency === "daily") && <option value="daily">Daily</option>}
          <option value="weekly">Weekly</option>
          <option value="monthly">Monthly</option>
          <option value="yearly">Yearly</option>
        </Select>
      </Field>
      <Field label="Every" hint={unit[frequency]}>
        <Input type="number" inputMode="numeric" required min={1} max={365} data-missing="Enter how often this repeats, for example 1." data-range="Repeat every 1 to 365 units. For example, every 2 weeks or every 3 months." value={interval} onChange={(e) => onChange({ interval: e.target.value })} />
      </Field>
    </div>
  );
}

/** Amount, account, category, rhythm and dates of a repeating item: everything that was chosen when it was made. */
export function ScheduleFields({ rule, s, scope, accounts, categories, currency, plan, once, words }: {
  rule: Rule; s: Schedule; scope: Scope; accounts: Account[]; categories?: Category[]; currency: string;
  /** An investment plan: its type and destination are set by the plan. */
  plan?: boolean;
  /** A single deposit, which doesn't repeat. */
  once?: boolean;
  words?: { amount?: string; first?: string; next?: string };
}) {
  const { v, set } = s;
  const over = !once && v.life === "ended";
  const reopening = !once && rule.status === "ended" && !over;
  const usable = accounts.filter((a) => inUse(a) || a.id === rule.account_id || a.id === rule.to_account_id);
  // Bills aren't paid out of an investment, though money can be moved to and from one.
  const sources = usable.filter((a) => (a.type !== "investment" && a.type !== "loan") || a.id === rule.account_id || (v.kind === "transfer" && !plan));
  const catKind = (accountId: string, kind: Kind) => (kind === "income" && accounts.find((a) => a.id === accountId)?.type !== "credit_card" ? "income" : "expense");
  const groups = categories && v.kind !== "transfer" ? categoryOptions(categories, catKind(v.accountId, v.kind)) : [];
  /** A category of the wrong sort can't be kept when the type or account changes. */
  const place = (p: { kind?: Kind; accountId?: string }) => {
    const same = catKind(p.accountId ?? v.accountId, p.kind ?? v.kind) === catKind(v.accountId, v.kind);
    set({ ...p, ...(same ? {} : { categoryId: "" }) });
  };
  return (
    <>
      {!plan && !rule.subscription_id && (
        <Segmented label="Type" value={v.kind} onChange={(kind) => place({ kind })} options={[{ value: "expense", label: "Expense" }, { value: "income", label: "Income" }, { value: "transfer", label: "Transfer" }]} />
      )}
      <Field label={`${words?.amount ?? "Amount"} (${currency})`}>
        <AmountInput currency={currency} required data-missing="Enter what each payment is." value={v.amount} onChange={(e) => set({ amount: e.target.value })} placeholder={minorDigits(currency) === 0 ? "0" : "0.00"} />
      </Field>
      <Field label={v.kind === "income" ? "Paid into" : v.kind === "transfer" && !plan ? "From account" : "Paid from"}>
        <Select value={v.accountId} onChange={(e) => place({ accountId: e.target.value })}>
          {sources.map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
        </Select>
      </Field>
      {v.kind === "transfer" && !plan && (
        <Field label="To account">
          <Select required data-missing="Pick the account the money goes to." value={v.toAccountId} onChange={(e) => set({ toAccountId: e.target.value })}>
            <option value="">Choose an account</option>
            {usable.filter((a) => a.id !== v.accountId).map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
          </Select>
        </Field>
      )}
      {v.kind !== "transfer" && (
        <Field label="Category">
          <Select value={v.categoryId} onChange={(e) => set({ categoryId: e.target.value })}>
            <option value="">Uncategorized</option>
            {groups.map(({ parent, children }) => (children.length === 0 ? (
              <option key={parent.id} value={parent.id}>{parent.name}</option>
            ) : (
              <optgroup key={parent.id} label={parent.name}>
                <option value={parent.id}>{parent.name} (general)</option>
                {children.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
              </optgroup>
            )))}
          </Select>
        </Field>
      )}
      {!once && <RepeatFields daily={!plan} frequency={v.frequency} interval={v.interval} onChange={set} />}
      {over ? null : scope === "all" && !reopening ? (
        <Field label={words?.first ?? "First payment"}><DateField required data-missing="Choose the date of the first one." value={v.first} onChange={(first) => set({ first })} /></Field>
      ) : (
        <Field label={words?.next ?? "Next payment"} hint={reopening ? undefined : "To correct earlier dates, choose “Everything” above."}><DateField required data-missing="Choose the date of the next one." value={v.next} onChange={(next) => set({ next })} /></Field>
      )}
      {!once && v.frequency === "monthly" && (
        <label className="flex min-h-11 items-center gap-3 text-sm"><input type="checkbox" className="size-5" checked={v.lastDay} onChange={(e) => set({ lastDay: e.target.checked })} />Always the last day of the month</label>
      )}
      {!once && !over && (
        <Field label="Ends">
          <Select value={v.endMode} onChange={(e) => set({ endMode: e.target.value as typeof v.endMode })}>
            <option value="never">Never</option>
            <option value="date">On a date</option>
            {(!plan || v.endMode === "count") && <option value="count">After a number of times</option>}
          </Select>
        </Field>
      )}
      {!once && !over && v.endMode === "date" && <Field label="Last date"><DateField required data-missing="Choose the last date, or switch the end option to “Never”." value={v.endOn} onChange={(endOn) => set({ endOn })} /></Field>}
      {!once && !over && v.endMode === "count" && <Field label="Times in all" hint={`${rule.occurrences_generated} so far.`}><Input type="number" inputMode="numeric" required min={1} data-missing="Enter how many times it happens." data-range="Enter at least 1, or switch the end option to “Never”." value={v.count} onChange={(e) => set({ count: e.target.value })} /></Field>}
    </>
  );
}
