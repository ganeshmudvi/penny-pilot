"use client";
import Link from "next/link";
import { useState } from "react";
import { categoryOptions } from "@/components/txn-form";
import { api, errMsg, type Budget, type Category } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, minorToInput, parseAmount, todayStr, txnsHref } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { AmountInput, Button, Card, cardLinkCls, Empty, ErrorNote, Field, Input, Modal, Money, PageHeader, Progress, Select } from "@/components/ui";
import { CardGridSkeleton } from "@/components/skeletons";

export default function BudgetsPage() {
  const { profile, bump } = useSession();
  const cur = profile.base_currency;
  const [month, setMonth] = useState(todayStr().slice(0, 7));
  const budgets = useApi<Budget[]>(`/budgets?month=${month}`);
  const categories = useApi<Category[]>("/categories");
  const [editing, setEditing] = useState<{ id?: string; category_id: string; amount: string; period: Budget["period"]; rollover: boolean } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const unit = (p: Budget["period"]) => (p === "weekly" ? "week" : p === "monthly" ? "month" : p === "quarterly" ? "quarter" : "year");

  const used = new Set((budgets.data ?? []).map((b) => b.category_id ?? ""));
  const tree = categoryOptions(categories.data ?? [], "expense");
  const choices = tree.flatMap(({ parent, children }) => [parent, ...children]);

  const openNew = () => { setError(null); setEditing({ category_id: used.has("") ? (choices.find((c) => !used.has(c.id))?.id ?? "") : "", amount: "", period: "monthly", rollover: false }); };

  async function save(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem || !editing) return;
    const minor = parseAmount(editing.amount, cur);
    if (minor === null) return setError("That doesn’t look like a number. Use digits and one decimal point, for example 15,000.");
    if (minor <= 0) return setError("A budget of zero would be over before the month begins. Set a limit above zero.");
    setBusy(true);
    try {
      await api("/budgets", { method: "PUT", body: { id: editing.id, category_id: editing.category_id || null, amount_minor: minor, period: editing.period, rollover: editing.rollover } });
      setEditing(null);
      setError(null);
      bump();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save that budget. Try again."));
    } finally {
      setBusy(false);
    }
  }

  const [asking, setAsking] = useState(false);
  async function remove(id: string) {
    setBusy(true);
    setError(null);
    try {
      await api(`/budgets/${id}`, { method: "DELETE" });
      setEditing(null);
      bump();
    } catch (err) {
      setError(errMsg(err, "Couldn’t delete that budget. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <PageHeader
        title="Budgets"
        action={<Button onClick={openNew}>+ New budget</Button>}
      />
      <div className="mb-4 max-w-48">
        <Field label="Month"><Input type="month" value={month} onChange={(e) => e.target.value && setMonth(e.target.value)} /></Field>
      </div>
      <ErrorNote message={budgets.error} />
      {budgets.loading && !budgets.data && <CardGridSkeleton tall />}
      {budgets.data && budgets.data.length === 0 && (
        <Card><Empty title="No budgets yet" hint="Create an overall monthly budget, or one for a category like Food or Dining out." action={<Button variant="soft" onClick={openNew}>Set a budget</Button>} /></Card>
      )}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        {budgets.data?.map((b) => {
          const name = b.category_name ?? "Overall budget";
          const avail = b.amount_minor + b.carried_minor;
          const left = avail - b.spent_minor;
          const pct = avail > 0 ? Math.round((b.spent_minor / avail) * 100) : 0;
          const span = b.period === "monthly" ? null : `${fmtDate(b.period_start)} – ${fmtDate(b.period_end)}`;
          return (
            <Card key={b.id}>
              <div className="flex items-start justify-between gap-2">
                <div>
                  <h2 className="font-semibold">{name}</h2>
                  <p className="text-sm text-muted"><Money minor={b.spent_minor} /> of <Money minor={avail} /> · {pct}%</p>
                  <p className="text-xs text-muted">{b.period === "monthly" ? "Monthly" : b.period === "weekly" ? "Weekly" : b.period === "quarterly" ? "Quarterly" : "Yearly"}{span ? ` · ${span}` : ""}{b.carried_minor > 0 && <> · incl. <Money minor={b.carried_minor} /> carried over</>}</p>
                </div>
                <Button variant="ghost" onClick={() => { setError(null); setAsking(false); setEditing({ id: b.id, category_id: b.category_id ?? "", amount: minorToInput(b.amount_minor, cur), period: b.period, rollover: b.rollover }); }}>Edit</Button>
              </div>
              <div className="my-3"><Progress value={b.spent_minor} max={avail} label={`${name} used`} /></div>
              {b.recurring_spent_minor + b.upcoming_committed_minor > 0 && (
                <p className="mb-1 text-xs text-muted">
                  Committed <Money minor={b.recurring_spent_minor + b.upcoming_committed_minor} /> ({b.upcoming_committed_minor > 0 ? <><Money minor={b.upcoming_committed_minor} /> still due</> : "all paid"})
                  {" · "}<Money minor={Math.max(0, avail - b.spent_minor - b.upcoming_committed_minor)} /> free to spend
                </p>
              )}
              <p className={`text-sm font-medium ${left < 0 ? "text-expense" : b.spent_minor / avail >= 0.8 ? "text-warn" : "text-muted"}`}>
                {left < 0 ? <>Over budget by <Money minor={-left} /></> : <><Money minor={left} /> remaining</>}
              </p>
              <Link href={txnsHref({ kind: "expense", category_id: b.category_id, from: b.period_start, to: b.period_end })} aria-label={`Transactions in ${name}`} className={`mt-1 ${cardLinkCls}`}>See transactions</Link>
            </Card>
          );
        })}
      </div>

      <Modal open={!!editing} onClose={() => setEditing(null)} title={editing?.id ? "Edit budget" : "New budget"}>
        {editing && (
          <form onSubmit={save} noValidate className="space-y-4">
            <Field label="Applies to">
              <Select value={editing.category_id} onChange={(e) => setEditing({ ...editing, category_id: e.target.value })}>
                {(!used.has("") || (budgets.data ?? []).some((b) => b.id === editing.id && !b.category_id)) && <option value="">Overall (all expenses)</option>}
                {tree.map(({ parent, children }) => {
                  const free = (id: string) => !used.has(id) || id === (budgets.data ?? []).find((b) => b.id === editing.id)?.category_id;
                  const inside = children.filter((c) => free(c.id));
                  const whole = free(parent.id) && <option key={parent.id} value={parent.id}>{parent.name}{children.length > 0 && " (all of it)"}</option>;
                  return inside.length === 0 ? whole : <optgroup key={parent.id} label={parent.name}>{whole}{inside.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}</optgroup>;
                })}
              </Select>
            </Field>
            <Field label="Repeats">
              <Select value={editing.period} onChange={(e) => setEditing({ ...editing, period: e.target.value as Budget["period"] })}>
                <option value="weekly">Every week</option>
                <option value="monthly">Every month</option>
                <option value="quarterly">Every quarter</option>
                <option value="yearly">Every year</option>
              </Select>
            </Field>
            <Field label={`Limit per ${unit(editing.period)} (${cur})`}>
              <AmountInput currency={cur} required data-autofocus data-missing={`Set a ${editing.period === "monthly" ? "monthly" : unit(editing.period) + "ly"} limit. A budget needs a ceiling to measure against.`} value={editing.amount} onChange={(e) => setEditing({ ...editing, amount: e.target.value })} placeholder="0.00" />
            </Field>
            <label className="flex items-start gap-3 text-sm"><input type="checkbox" className="mt-0.5 size-5" checked={editing.rollover} onChange={(e) => setEditing({ ...editing, rollover: e.target.checked })} /><span>Carry unused money forward<span className="block text-xs text-muted">What you don’t spend this period is added to the next one. Overspending isn’t carried.</span></span></label>
            <ErrorNote message={error} />
            <Button type="submit" disabled={busy} className="w-full">{busy ? "Saving…" : "Save budget"}</Button>
            {editing.id && (asking ? (
              <div className="flex items-center gap-2">
                <span className="flex-1 text-sm">Delete this budget? Your spending stays.</span>
                <Button type="button" variant="ghost" onClick={() => setAsking(false)}>Cancel</Button>
                <Button type="button" variant="danger" disabled={busy} onClick={() => remove(editing.id!)}>Delete</Button>
              </div>
            ) : <Button type="button" variant="danger" disabled={busy} className="w-full" onClick={() => setAsking(true)}>Delete budget</Button>)}
          </form>
        )}
      </Modal>
    </>
  );
}
