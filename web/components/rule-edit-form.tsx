"use client";
import { useState } from "react";
import { api, errMsg, type Account, type Category, type Rule } from "@/lib/api";
import { useApi, useFresh } from "@/lib/hooks";
import { fmtDate, minorDigits, minorToInput, parseAmount } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { FormSkeleton } from "./skeletons";
import { LifeFields, RemindField, ScheduleFields, ScopeNote, scheduleBody, useSchedule, type Scope } from "./schedule-fields";
import { AmountInput, Button, ErrorNote, Field, Input, Segmented, Select } from "./ui";

/** Changes a recurring item: one upcoming date, everything still to come, or all of it from the start. */
export function RuleEditForm({ rule: { id }, onSaved }: { rule: Rule; onSaved: () => void }) {
  const rules = useFresh<Rule[]>("/recurring");
  const rule = rules.data?.find((r) => r.id === id);
  const accounts = useApi<Account[]>("/accounts");
  const categories = useApi<Category[]>("/categories");
  if (rules.error) return <ErrorNote message={rules.error} />;
  if (rules.data && !rule) return <ErrorNote message="This recurring item is no longer here. It may have been removed on another device." />;
  if (!accounts.data || !categories.data || !rule) return <FormSkeleton />;
  return <Loaded rule={rule} onSaved={onSaved} accounts={accounts.data} categories={categories.data} />;
}

function Loaded({ rule, accounts, categories, onSaved }: { rule: Rule; accounts: Account[]; categories: Category[]; onSaved: () => void }) {
  const [scope, setScope] = useState<Scope | "one">("future");
  const s = useSchedule(rule);
  const [payee, setPayee] = useState(rule.payee ?? "");
  const [note, setNote] = useState(rule.note ?? "");
  const [mode, setMode] = useState(rule.mode);
  const [variable, setVariable] = useState(rule.variable);
  const [remind, setRemind] = useState(String(rule.remind_days));
  const dates = rule.coming;
  const [date, setDate] = useState((dates.find((d) => !d.skipped) ?? dates[0])?.date ?? "");
  const chosen = dates.find((d) => d.date === date);
  const [oneAmount, setOneAmount] = useState(minorToInput(chosen?.amount_minor ?? rule.amount_minor, rule.currency));
  function pickDate(d: string) {
    setDate(d);
    setOneAmount(minorToInput(dates.find((x) => x.date === d)?.amount_minor ?? rule.amount_minor, rule.currency));
  }
  const changeOne = (body: Record<string, unknown>) => run(() => api(`/recurring/${rule.id}/occurrences`, { method: "POST", body: { due_on: date, ...body } }));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const currency = accounts.find((a) => a.id === s.v.accountId)?.currency ?? rule.currency;

  async function run(fn: () => Promise<unknown>) {
    setBusy(true);
    try { await fn(); onSaved(); } catch (e) { setError(errMsg(e, "Couldn’t save those changes. Try again.")); } finally { setBusy(false); }
  }

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    if (scope === "one") {
      const minor = parseAmount(oneAmount, rule.currency);
      if (minor === null || minor <= 0) return setError("Enter an amount above zero, using digits and one decimal point, for example 649.00.");
      if (!date) return setError("Pick which upcoming date this change is for.");
      return changeOne({ amount_minor: minor });
    }
    const made = scheduleBody(rule, s, scope, currency);
    if ("problem" in made) return setError(made.problem);
    const estimate = s.v.kind === "expense" && variable;
    return run(() => api(`/recurring/${rule.id}`, {
      method: "PATCH",
      // Explicit null clears a field on the server; omitting it would leave the old value in place.
      body: { ...made.body, payee: payee.trim() || null, note: note.trim() || null, variable: estimate, mode: estimate ? "confirm" : mode, remind_days: Number(remind) || 0 },
    }));
  }

  const only = scope === "one";
  const running = s.v.life === "running";
  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      {!only && rule.max_occurrences !== 1 && <LifeFields s={s} question={s.v.kind === "income" ? "Do you still receive it?" : "Do you still pay it?"} />}
      {running && rule.status !== "ended" && <Segmented
        label="What to change"
        value={scope}
        onChange={setScope}
        options={[{ value: "future", label: "From now on" }, { value: "one", label: "One date" }, { value: "all", label: "Everything" }]}
      />}
      {!running || rule.status === "ended" ? null : scope === "one" ? <p className="text-xs text-muted">Changes or skips a single upcoming date. Every other date keeps the current amount.</p> : <ScopeNote scope={scope} />}
      {scope === "one" ? (
        <>
          {dates.length === 0
            ? <p className="rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">There are no dates still to come.</p>
            : <Field label="Which date"><Select value={date} onChange={(e) => pickDate(e.target.value)}>{dates.map((d) => <option key={d.date} value={d.date}>{fmtDate(d.date, { weekday: "short", day: "numeric", month: "short", year: "numeric" })}{d.skipped ? " (skipped)" : d.amount_minor !== rule.amount_minor ? " (own amount)" : ""}</option>)}</Select></Field>}
          <Field label={`Amount (${rule.currency})`}><AmountInput currency={rule.currency} required data-missing="Enter what this payment is." value={oneAmount} onChange={(e) => setOneAmount(e.target.value)} placeholder={minorDigits(rule.currency) === 0 ? "0" : "0.00"} /></Field>
        </>
      ) : (
        <>
          <Field label="Payee / name"><Input value={payee} onChange={(e) => setPayee(e.target.value)} maxLength={200} placeholder="Optional" /></Field>
          <ScheduleFields rule={rule} s={s} scope={scope} accounts={accounts} categories={categories} currency={currency} />
          {running && !rule.subscription_id && s.v.kind === "expense" && (
            <label className="flex min-h-11 items-start gap-3 text-sm"><input type="checkbox" className="mt-0.5 size-5" checked={variable} onChange={(e) => setVariable(e.target.checked)} /><span>The amount changes each time<span className="block text-xs text-muted">You’ll be asked for the real figure when it’s due.</span></span></label>
          )}
          {running && !(variable && s.v.kind === "expense") && (
            <Field group label="When it comes due"><Segmented label="When due" value={mode} onChange={setMode} options={[{ value: "confirm", label: "Ask me first" }, { value: "auto_post", label: "Post automatically" }]} /></Field>
          )}
          {running && !rule.subscription_id && s.v.kind !== "income" && (s.v.frequency === "monthly" || s.v.frequency === "yearly") && <RemindField value={remind} onChange={setRemind} />}
          <Field label="Note"><Input value={note} onChange={(e) => setNote(e.target.value)} maxLength={1000} placeholder="Optional" /></Field>
        </>
      )}
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy || (only && dates.length === 0)}>{busy ? "Saving…" : only ? (chosen?.skipped ? "Pay this amount after all" : "Save for this date") : "Save changes"}</Button>
      {only && dates.length > 0 && (
        <Button type="button" variant="ghost" className="w-full" disabled={busy || !date}
          onClick={() => changeOne({ skip: !(chosen?.skipped || (chosen && chosen.amount_minor !== rule.amount_minor)) })}>
          {chosen?.skipped ? "Undo the skip" : chosen && chosen.amount_minor !== rule.amount_minor ? "Back to the usual amount" : "Skip this date instead"}
        </Button>
      )}
    </form>
  );
}
