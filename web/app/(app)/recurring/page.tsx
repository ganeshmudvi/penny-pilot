"use client";
import { useState } from "react";
import { api, errMsg, type Pending, type Rule, type Suggestion, type UpcomingItem } from "@/lib/api";
import { useAllLoaded, useApi } from "@/lib/hooks";
import { fmtDate, minorToInput, minorDigits, parseAmount } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { AmountInput, Button, Card, CardTitle, ConfirmModal, Empty, ErrorNote, Modal, Money, PageHeader, Segmented, cx } from "@/components/ui";
import { RuleForm } from "@/components/rule-form";
import { DateField } from "@/components/date-field";
import { Field, Input } from "@/components/ui";
import { CardListSkeleton, ListSkeleton } from "@/components/skeletons";

const FREQ: Record<string, string> = { daily: "day", weekly: "week", monthly: "month", yearly: "year" };
const every = (frequency: string, n: number) => {
  const unit = FREQ[frequency] ?? frequency;
  if (n === 1) return `Every ${unit}`;
  if (frequency === "monthly" && n === 3) return "Every quarter";
  return `Every ${n} ${unit}s`;
};
const describe = (r: Rule) => every(r.frequency, r.interval_n);

export default function RecurringPage() {
  const { bump, notify } = useSession();
  const [days, setDays] = useState<"7" | "30" | "90">("30");
  const upcoming = useApi<UpcomingItem[]>(`/recurring/upcoming?days=${days}`);
  const pending = useApi<Pending[]>("/recurring/pending");
  const rules = useApi<Rule[]>("/recurring");
  const suggestions = useApi<Suggestion[]>("/recurring/suggestions");
  const [adding, setAdding] = useState(false);
  const [confirming, setConfirming] = useState<Pending | null>(null);
  const [editingRule, setEditingRule] = useState<Rule | null>(null);
  const [amount, setAmount] = useState("");
  const [ending, setEnding] = useState<Rule | null>(null);
  const [modalError, setModalError] = useState<string | null>(null);

  // bump() makes every list on this page (and the rest of the app) refetch once.
  const refresh = () => bump();
  /** Runs a mutation. Returns whether it worked; on failure the message goes to `report`. */
  const act = async (fn: () => Promise<unknown>, report: (m: string | null) => void): Promise<boolean> => {
    try { await fn(); report(null); refresh(); return true; } catch (e) { report(errMsg(e, "That didn’t go through. Try again in a moment.")); return false; }
  };

  /** For one-tap actions: the list changes at once, and changes back with a message if the server refuses. */
  const quick = (name: string | null, change: Promise<void>) => { change.catch((e) => notify(`${name || "That item"} wasn’t changed. ${errMsg(e, "Try again in a moment.")}`)); };
  const settle = (p: Pending, path: string) => quick(p.payee ?? p.category_name, pending.optimistic((all) => all.filter((x) => x.id !== p.id), () => api(`/recurring/occurrences/${p.id}/${path}`, { method: "POST", body: {} })));
  const dropSuggestion = (s: Suggestion, request: () => Promise<unknown>) => quick(s.payee, suggestions.optimistic((all) => all.filter((x) => x.key !== s.key), request));
  const setStatus = (r: Rule, status: "active" | "paused") => quick(r.service_name ?? r.payee ?? r.category_name, rules.optimistic((all) => all.map((x) => (x.id === r.id ? { ...x, status } : x)), () => api(`/recurring/${r.id}`, { method: "PATCH", body: { status } })));
  const ready = useAllLoaded(pending, suggestions, upcoming, rules);

  async function confirmPending(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setModalError(problem);
    if (problem || !confirming) return;
    const minor = parseAmount(amount, confirming.currency);
    if (minor === null) return setModalError("That doesn’t look like a number. Use digits and one decimal point, for example 649.00.");
    if (minor <= 0) return setModalError("A charge of zero can’t be recorded. Enter the amount that was actually taken.");
    // Stay open (with the error shown in the modal) unless the server accepted it.
    if (await act(() => api(`/recurring/occurrences/${confirming.id}/confirm`, { method: "POST", body: { amount_minor: minor } }), setModalError)) setConfirming(null);
  }

  return (
    <>
      <PageHeader title="Upcoming" action={<Button onClick={() => setAdding(true)}>+ Recurring</Button>} />
      <ErrorNote message={pending.error ?? rules.error ?? upcoming.error} />
      {!ready && <CardListSkeleton rows={6} />}
      {ready && <div className="grid grid-cols-1 gap-4">
        {pending.data && pending.data.length > 0 && (
          <Card className="border-brand/40">
            <CardTitle>Needs your confirmation</CardTitle>
            <ul className="divide-y divide-border">
              {pending.data.map((p) => (
                <li key={p.id} className="flex flex-wrap items-center gap-3 py-3">
                  <div className="min-w-0 flex-1">
                    <p className="truncate font-medium">{p.payee ?? p.category_name ?? p.kind}{p.variable && <span className="ml-2 rounded-full bg-warn/15 px-2 py-0.5 text-xs text-warn">estimate</span>}</p>
                    <p className="text-xs text-muted">Due {fmtDate(p.due_on)} · {p.account_name}</p>
                  </div>
                  <Money minor={p.amount_minor} currency={p.currency} sign={p.kind} className="font-semibold" />
                  <div className="flex gap-2">
                    {p.variable ? (
                      <Button onClick={() => { setConfirming(p); setModalError(null); setAmount(minorToInput(p.amount_minor, p.currency)); }}>Enter actual amount</Button>
                    ) : (
                      <>
                        <Button onClick={() => settle(p, "confirm")}>Confirm</Button>
                        <Button variant="soft" onClick={() => { setConfirming(p); setModalError(null); setAmount(minorToInput(p.amount_minor, p.currency)); }}>Edit amount</Button>
                      </>
                    )}
                    <Button variant="ghost" onClick={() => settle(p, "skip")}>Skip</Button>
                  </div>
                </li>
              ))}
            </ul>
          </Card>
        )}

        {suggestions.data && suggestions.data.length > 0 && (
          <Card>
            <CardTitle>Looks recurring</CardTitle>
            <p className="mb-2 text-sm text-muted">These charges keep showing up at a steady rhythm. Turn them into a recurring item so they’re planned for.</p>
            <ul className="divide-y divide-border">
              {suggestions.data.map((s) => (
                <li key={s.key} className="flex flex-wrap items-center gap-3 py-3">
                  <div className="min-w-0 flex-1">
                    <p className="truncate font-medium">{s.payee}</p>
                    <p className="text-xs text-muted">
                      {s.interval_n === 1 ? ({ weekly: "Weekly", monthly: "Monthly", yearly: "Yearly" }[s.frequency] ?? every(s.frequency, 1)) : every(s.frequency, s.interval_n)} · seen {s.occurrences} times · next around {fmtDate(s.next_on)}
                    </p>
                  </div>
                  <Money minor={s.amount_minor} currency={s.currency} sign="expense" className="font-semibold" />
                  <div className="flex gap-2">
                    <Button variant="soft" onClick={() => dropSuggestion(s, () => api("/recurring", { method: "POST", body: { kind: "expense", amount_minor: s.amount_minor, account_id: s.account_id, category_id: s.category_id, payee: s.payee, frequency: s.frequency, interval_n: s.interval_n, start_on: s.next_on, mode: "confirm" } }))}>Make recurring</Button>
                    <Button variant="ghost" onClick={() => dropSuggestion(s, () => api("/recurring/suggestions/dismiss", { method: "POST", body: { key: s.key } }))}>Not this</Button>
                  </div>
                </li>
              ))}
            </ul>
          </Card>
        )}

        <Card>
          <CardTitle action={<div className="w-44"><Segmented label="Horizon" value={days} onChange={setDays} options={[{ value: "7", label: "7d" }, { value: "30", label: "30d" }, { value: "90", label: "90d" }]} /></div>}>
            Expected income and bills
          </CardTitle>
          {upcoming.loading && !upcoming.data && <ListSkeleton rows={5} />}
          {upcoming.data && upcoming.data.length === 0 && <Empty title="Nothing scheduled" hint="Add recurring rent, salary, bills, or subscriptions to see them here." action={<Button variant="soft" onClick={() => setAdding(true)}>Add recurring</Button>} />}
          <ul className="divide-y divide-border">
            {upcoming.data?.map((u, i) => (
              <li key={`${u.rule_id}-${u.date}-${i}`} className="flex items-center gap-3 py-2.5">
                <div className="w-14 shrink-0 text-center text-xs text-muted">
                  <div className="text-base font-semibold text-fg">{fmtDate(u.date, { day: "numeric" })}</div>
                  {fmtDate(u.date, { month: "short" })}
                </div>
                <div className="min-w-0 flex-1">
                  <p className="truncate font-medium">{u.label}{u.pending && <span className="ml-2 rounded-full bg-warn/15 px-2 py-0.5 text-xs text-warn">awaiting confirmation</span>}</p>
                  <p className="text-xs text-muted">{u.account_name} · balance after <Money minor={u.projected_balance_minor} currency={u.currency} className={cx(u.projected_balance_minor < 0 && "text-expense")} /></p>
                </div>
                <Money minor={u.amount_minor} currency={u.currency} sign={u.kind} className="font-semibold" />
              </li>
            ))}
          </ul>
        </Card>

        <Card>
          <CardTitle>Recurring rules</CardTitle>
          {rules.loading && !rules.data && <ListSkeleton rows={3} />}
          {rules.data && rules.data.length === 0 && <Empty title="No rules yet" hint="A rule records a repeating payment for you, or asks you first." action={<Button variant="soft" onClick={() => setAdding(true)}>Add recurring</Button>} />}
          <ul className="divide-y divide-border">
            {rules.data?.map((r) => (
              <li key={r.id} className="flex flex-wrap items-center gap-3 py-3">
                <div className="min-w-0 flex-1">
                  <p className="truncate font-medium">
                    {r.service_name ?? r.payee ?? r.category_name ?? r.kind}
                    {r.status !== "active" && <span className="ml-2 rounded-full bg-surface-2 px-2 py-0.5 text-xs text-muted">{r.status}</span>}
                    {r.subscription_id && <span className="ml-2 rounded-full bg-brand/10 px-2 py-0.5 text-xs text-brand">subscription</span>}
                  </p>
                  <p className="text-xs text-muted">
                    {describe(r)} · {r.mode === "auto_post" ? "posts automatically" : "asks first"}
                    {r.status === "active" && ` · next ${fmtDate(r.next_run_on, { month: "short", day: "numeric", year: "numeric" })}`}
                  </p>
                </div>
                <Money minor={r.amount_minor} currency={r.currency} sign={r.kind} className="font-semibold" />
                <div className="flex gap-1">
                  {r.status !== "ended" && <Button variant="ghost" onClick={() => setEditingRule(r)}>Edit</Button>}
                  {r.status === "active" && <Button variant="ghost" onClick={() => setStatus(r, "paused")}>Pause</Button>}
                  {r.status === "paused" && <Button variant="soft" onClick={() => setStatus(r, "active")}>Resume</Button>}
                  {r.status !== "ended" && <Button variant="ghost" onClick={() => setEnding(r)}>End</Button>}
                </div>
              </li>
            ))}
          </ul>
        </Card>
      </div>}

      <Modal open={adding} onClose={() => setAdding(false)} title="New recurring item">
        <RuleForm onSaved={() => { setAdding(false); refresh(); }} />
      </Modal>
      <Modal open={!!editingRule} onClose={() => setEditingRule(null)} title="Edit recurring item">
        {editingRule && (
          <RuleEditForm
            key={editingRule.id}
            rule={editingRule}
            dates={(upcoming.data ?? []).filter((u) => u.rule_id === editingRule.id && !u.pending).map((u) => u.date)}
            onSaved={() => { setEditingRule(null); refresh(); }}
          />
        )}
      </Modal>
      <ConfirmModal
        open={!!ending}
        onClose={() => setEnding(null)}
        title="End this recurring item?"
        message={<>“{ending?.service_name ?? ending?.payee ?? ending?.category_name ?? "This rule"}” will stop generating new payments. Everything already posted is kept.</>}
        confirmLabel="End it"
        danger
        onConfirm={async () => { if (ending) { await api(`/recurring/${ending.id}`, { method: "DELETE" }); refresh(); } }}
      />
      <Modal open={!!confirming} onClose={() => setConfirming(null)} title="Confirm with actual amount">
        <form onSubmit={confirmPending} noValidate className="space-y-4">
          <p className="text-sm text-muted">{confirming?.payee ?? "Recurring item"} · due {confirming && fmtDate(confirming.due_on)}</p>
          {confirming && <AmountInput currency={confirming.currency} data-autofocus required data-missing="Enter what was actually charged so your balance stays accurate." value={amount} onChange={(e) => setAmount(e.target.value)} aria-label="Actual amount" className="!text-2xl" />}
          <ErrorNote message={modalError} />
          <Button type="submit" className="w-full">Record transaction</Button>
        </form>
      </Modal>
    </>
  );
}

type Scope = "future" | "all" | "one";

function RuleEditForm({ rule, dates, onSaved }: { rule: Rule; dates: string[]; onSaved: () => void }) {
  const [scope, setScope] = useState<Scope>("future");
  const [amount, setAmount] = useState(minorToInput(rule.amount_minor, rule.currency));
  const [payee, setPayee] = useState(rule.payee ?? "");
  const [note, setNote] = useState(rule.note ?? "");
  const [mode, setMode] = useState(rule.mode);
  const [endOn, setEndOn] = useState(rule.end_on ?? "");
  const [date, setDate] = useState(dates[0] ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function run(fn: () => Promise<unknown>) {
    setBusy(true);
    try { await fn(); onSaved(); } catch (e) { setError(errMsg(e, "Couldn’t save those changes. Try again.")); } finally { setBusy(false); }
  }

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, rule.currency);
    if (minor === null) return setError("That doesn’t look like a number. Use digits and one decimal point, for example 649.00.");
    if (minor <= 0) return setError("A payment of zero won’t ever move a balance. Enter the amount you actually pay.");
    if (scope === "one") {
      if (!date) return setError("Pick which upcoming date this change is for.");
      return run(() => api(`/recurring/${rule.id}/occurrences`, { method: "POST", body: { due_on: date, amount_minor: minor } }));
    }
    return run(() => api(`/recurring/${rule.id}`, {
      method: "PATCH",
      // Explicit null clears a field on the server; omitting it would leave the old value in place.
      body: { scope, amount_minor: minor, payee: payee.trim() || null, note: note.trim() || null, mode, end_on: endOn || null },
    }));
  }

  const only = scope === "one";
  return (
    <form onSubmit={submit} noValidate className="space-y-4">
      <Segmented
        label="What to change"
        value={scope}
        onChange={setScope}
        options={[{ value: "future", label: "This & future" }, { value: "one", label: "One date" }, { value: "all", label: "Everything" }]}
      />
      <p className="text-xs text-muted">
        {scope === "future" && "Applies to the next occurrence and every one after it. Transactions already posted stay as they are."}
        {scope === "one" && "Changes or skips a single upcoming date. Every other date keeps the current amount."}
        {scope === "all" && "Applies from now on and also rewrites the transactions this rule has already posted. Each is kept in its history."}
      </p>
      {only && (
        dates.length === 0
          ? <p className="rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">No upcoming dates in the current view. Widen the horizon above (30 or 90 days) to pick one.</p>
          : <Field label="Which date">
              <select className="min-h-11 w-full rounded-xl border border-border bg-surface px-3 text-base sm:min-h-10 sm:text-sm" value={date} onChange={(e) => setDate(e.target.value)}>
                {dates.map((d) => <option key={d} value={d}>{fmtDate(d, { weekday: "short", day: "numeric", month: "short", year: "numeric" })}</option>)}
              </select>
            </Field>
      )}
      <Field label={`Amount (${rule.currency})`}>
        <AmountInput currency={rule.currency} required data-missing="Enter what each payment costs." value={amount} onChange={(e) => setAmount(e.target.value)} placeholder={minorDigits(rule.currency) === 0 ? "0" : "0.00"} />
      </Field>
      {!only && (
        <>
          <Field label="Payee"><Input value={payee} onChange={(e) => setPayee(e.target.value)} maxLength={200} placeholder="Optional" /></Field>
          <Field label="Note"><Input value={note} onChange={(e) => setNote(e.target.value)} maxLength={1000} placeholder="Optional" /></Field>
          <Segmented label="When due" value={mode} onChange={setMode} options={[{ value: "confirm", label: "Ask me first" }, { value: "auto_post", label: "Post automatically" }]} />
          <Field label="End date" hint="Leave empty to keep it going."><DateField value={endOn} onChange={setEndOn} /></Field>
        </>
      )}
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy || (only && dates.length === 0)}>{busy ? "Saving…" : only ? "Save for this date" : "Save changes"}</Button>
      {only && dates.length > 0 && (
        <Button type="button" variant="ghost" className="w-full" disabled={busy || !date}
          onClick={() => run(() => api(`/recurring/${rule.id}/occurrences`, { method: "POST", body: { due_on: date, skip: true } }))}>
          Skip this date instead
        </Button>
      )}
    </form>
  );
}
