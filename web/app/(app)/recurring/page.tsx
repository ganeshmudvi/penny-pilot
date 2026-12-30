"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, type Pending, type Rule, type UpcomingItem } from "@/lib/api";
import { useAllLoaded, useApi } from "@/lib/hooks";
import { fmtDate, minorToInput, parseAmount, txnsHref } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { AmountInput, Button, Card, CardTitle, ConfirmModal, Empty, ErrorNote, Modal, Money, PageHeader, rowLinkCls, Segmented, cx } from "@/components/ui";
import { SubscriptionSuggestions, useSuggestions } from "@/components/subscription-suggestions";
import { RuleForm } from "@/components/rule-form";
import { RuleEditForm } from "@/components/rule-edit-form";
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
  const suggestions = useSuggestions();
  const [adding, setAdding] = useState(false);
  const [confirming, setConfirming] = useState<Pending | null>(null);
  const [editingRule, setEditingRule] = useState<Rule | null>(null);
  const [amount, setAmount] = useState("");
  const [ending, setEnding] = useState<Rule | null>(null);
  const [removing, setRemoving] = useState<Rule | null>(null);
  const [modalError, setModalError] = useState<string | null>(null);

  // A closed plan and a loan that is paid off have their own screens.
  const listed = (rules.data ?? []).filter((r) => r.status !== "ended" || !(r.plan || r.loan));

  // bump() makes every list on this page (and the rest of the app) refetch once.
  const refresh = () => bump();
  /** Runs a mutation. Returns whether it worked; on failure the message goes to `report`. */
  const act = async (fn: () => Promise<unknown>, report: (m: string | null) => void): Promise<boolean> => {
    try { await fn(); report(null); refresh(); return true; } catch (e) { report(errMsg(e, "That didn’t go through. Try again in a moment.")); return false; }
  };

  /** For one-tap actions: the list changes at once, and changes back with a message if the server refuses. */
  const quick = (name: string | null, change: Promise<void>) => { change.catch((e) => notify(`${name || "That item"} wasn’t changed. ${errMsg(e, "Try again in a moment.")}`)); };
  const settle = (p: Pending, path: string) => quick(p.payee ?? p.category_name, pending.optimistic((all) => all.filter((x) => x.id !== p.id), () => api(`/recurring/occurrences/${p.id}/${path}`, { method: "POST", body: {} })));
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

  /** When it is next paid, leaving out dates the user skipped. */
  const nextOf = (r: Rule) => r.coming.find((c) => !c.skipped)?.date ?? r.next_run_on;
  const skippedOf = (r: Rule) => r.coming.filter((c) => c.skipped && c.date < nextOf(r)).map((c) => fmtDate(c.date, { month: "short", day: "numeric" }));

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
                  <div className="min-w-0 grow basis-48 sm:basis-0">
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

        <SubscriptionSuggestions source={suggestions} title="Looks recurring" usual="regular" className="" />

        <Card>
          <CardTitle action={<div className="w-44"><Segmented label="Horizon" value={days} onChange={setDays} options={[{ value: "7", label: "7d" }, { value: "30", label: "30d" }, { value: "90", label: "90d" }]} /></div>}>
            Expected income and bills
          </CardTitle>
          {upcoming.loading && !upcoming.data && <ListSkeleton rows={5} />}
          {upcoming.data && upcoming.data.length === 0 && <Empty title="Nothing scheduled" hint="Add recurring rent, salary, bills, or subscriptions to see them here." action={<Button variant="soft" onClick={() => setAdding(true)}>Add recurring</Button>} />}
          <ul className="divide-y divide-border">
            {upcoming.data?.map((u, i) => (
              <li key={`${u.rule_id ?? u.account_id}-${u.date}-${i}`} className="flex items-center gap-3 py-2.5">
                <div className="w-14 shrink-0 text-center text-xs text-muted">
                  <div className="text-base font-semibold text-fg">{fmtDate(u.date, { day: "numeric" })}</div>
                  {fmtDate(u.date, { month: "short" })}
                </div>
                <div className="min-w-0 flex-1">
                  <p className="font-medium [overflow-wrap:anywhere]">{u.label}{u.pending && <span className="ml-2 whitespace-nowrap rounded-full bg-warn/15 px-2 py-0.5 text-xs text-warn">to confirm</span>}</p>
                  {u.kind === "card_bill" ? <p className="text-xs text-muted">{u.estimate ? "Estimate, from what you usually spend on the card" : "What you owe on the card now. New purchases can add to it"}</p> : u.kind === "maturity" ? <p className="text-xs text-muted">Matures. What you put in can come back, with interest.</p> : <p className="text-xs text-muted">{u.account_name} · balance after <Money minor={u.projected_balance_minor} currency={u.currency} className={cx(u.projected_balance_minor < 0 && "text-expense")} /></p>}
                </div>
                <Money minor={u.amount_minor} currency={u.currency} sign={u.kind === "card_bill" ? "expense" : u.kind === "maturity" ? undefined : u.kind} className="font-semibold" />
              </li>
            ))}
          </ul>
        </Card>

        <Card>
          <CardTitle>Recurring rules</CardTitle>
          {rules.loading && !rules.data && <ListSkeleton rows={3} />}
          {rules.data && listed.length === 0 && <Empty title="No rules yet" hint="A rule records a repeating payment for you, or asks you first." action={<Button variant="soft" onClick={() => setAdding(true)}>Add recurring</Button>} />}
          <ul className="divide-y divide-border">
            {listed.map((r) => (
              <li key={r.id} className="flex flex-wrap items-center gap-3 py-3">
                <div className="min-w-0 grow basis-full sm:basis-0">
                  <p className="font-medium [overflow-wrap:anywhere]">
                    {r.service_name ?? r.payee ?? r.category_name ?? r.kind}
                    {r.status !== "active" && <span className="ml-2 rounded-full bg-surface-2 px-2 py-0.5 text-xs text-muted">{r.status}</span>}
                    {r.subscription_id && <span className="ml-2 rounded-full bg-brand/10 px-2 py-0.5 text-xs text-brand">subscription</span>}
                    {r.loan && <span className="ml-2 rounded-full bg-brand/10 px-2 py-0.5 text-xs text-brand">loan</span>}
                  </p>
                  <p className="text-xs text-muted">
                    {r.max_occurrences === 1 ? "Once" : describe(r)} · {r.mode === "auto_post" ? "posts automatically" : "asks first"}
                    {r.status === "active" && ` · next ${fmtDate(nextOf(r), { month: "short", day: "numeric", year: "numeric" })}`}
                    {skippedOf(r).length > 0 && ` · skipping ${skippedOf(r).join(", ")}`}
                  </p>
                </div>
                <Money minor={r.amount_minor} currency={r.currency} sign={r.kind} className="font-semibold" />
                <div className="flex flex-wrap gap-1">
                  {r.last_paid_on && <Link href={txnsHref({ rule_id: r.id })} aria-label={`Payments of ${r.service_name ?? r.payee ?? r.category_name ?? "this item"}`} className={rowLinkCls}>Payments</Link>}
                  {r.loan ? <Link href="/loans" className={rowLinkCls}>Edit loan</Link> : <Button variant="ghost" onClick={() => setEditingRule(r)}>Edit</Button>}
                  {r.status === "active" && <Button variant="ghost" onClick={() => setStatus(r, "paused")}>Pause</Button>}
                  {r.status === "paused" && <Button variant="soft" onClick={() => setStatus(r, "active")}>Resume</Button>}
                  {r.status !== "ended" && !r.loan && <Button variant="ghost" onClick={() => setEnding(r)}>End</Button>}
                  {r.status === "ended" && !r.plan && !r.loan && r.max_occurrences !== 1 && <Button variant="ghost" onClick={() => setStatus(r, "active")}>Start again</Button>}
                  {r.status === "ended" && !r.plan && !r.loan && <Button variant="ghost" onClick={() => setRemoving(r)}>Remove</Button>}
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
      <ConfirmModal
        open={!!removing}
        onClose={() => setRemoving(null)}
        title="Remove this recurring item?"
        message={<>“{removing?.service_name ?? removing?.payee ?? removing?.category_name ?? "This item"}” will be gone from here{removing?.subscription_id ? " and from Subscriptions" : ""}. Payments already recorded stay in your transactions.</>}
        confirmLabel="Remove"
        danger
        onConfirm={async () => { if (removing) { await api(`/recurring/${removing.id}?forget=true`, { method: "DELETE" }); refresh(); } }}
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
