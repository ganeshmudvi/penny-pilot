"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, inUse, type Account, type InvestmentPlan, type InvestmentsResp } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, todayStr, txnsHref } from "@/lib/format";
import { useSession } from "@/components/session";
import { Button, Card, CardTitle, ConfirmModal, Empty, ErrorNote, Modal, Money, PageHeader, rowLinkCls, Figure } from "@/components/ui";
import { EditPlanForm, KIND_LABEL, NewPlanForm, WithdrawForm } from "@/components/investment-forms";
import { FoundDeposits } from "@/components/found-deposits";
import { OverdrawnInvestments } from "@/components/overdrawn-investments";
import { StatsSkeleton } from "@/components/skeletons";

const EVERY: Record<string, string> = { monthly: "every month", weekly: "every week", yearly: "every year" };

/** The instalments without a transaction, and what that means for the bank. */
function NotFound({ p }: { p: InvestmentPlan }) {
  if (p.not_found_count === 0 || !p.rule_id) return null;
  const one = p.not_found_count === 1;
  return (
    <Link href={txnsHref({ rule_id: p.rule_id, uncounted: "true" })} className="flex min-h-11 basis-full items-center justify-between gap-3 rounded-xl border border-border px-3 py-2 text-xs text-muted hover:bg-surface-2">
      <span className="min-w-0">{one ? (p.kind === "fd" ? "The deposit is" : "1 instalment is") : `${p.not_found_count} instalments are`} not in your transactions (<Money minor={p.not_found_minor} currency={p.currency} />). {one ? "It counts" : "They count"} as put in, but {one ? "doesn’t" : "don’t"} change the balance of {p.from_account_name ?? "the bank"}.</span>
      <span className="shrink-0 font-medium text-brand">Show</span>
    </Link>
  );
}

export default function InvestmentsPage() {
  const { bump, notify, profile } = useSession();
  const { data, error, loading } = useApi<InvestmentsResp>("/investments");
  const accounts = useApi<Account[]>("/accounts");
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<InvestmentPlan | null>(null);
  const [withdrawing, setWithdrawing] = useState<InvestmentPlan | null>(null);
  const [stopping, setStopping] = useState<InvestmentPlan | null>(null);

  const [deleting, setDeleting] = useState<InvestmentPlan | null>(null);
  async function resume(p: InvestmentPlan) {
    try {
      await api(`/investments/${p.id}/resume`, { method: "POST", body: {} });
      bump();
    } catch (e) {
      notify(`${p.name} wasn’t started again. ${errMsg(e, "Try again in a moment.")}`);
    }
  }

  const matured = (p: InvestmentPlan) => !!p.maturity_on && p.maturity_on <= todayStr() && p.invested_minor > 0;
  // Put in without a plan, so the totals here leave it out.
  const loose = (accounts.data ?? []).filter((a) => inUse(a) && a.type === "investment" && !a.belongs_to && a.balance_minor > 0);
  const active = (data?.items ?? []).filter((p) => p.status !== "closed");
  const closed = (data?.items ?? []).filter((p) => p.status === "closed");

  return (
    <>
      <PageHeader title="Investments" action={<Button onClick={() => setAdding(true)}>+ Plan</Button>} />
      <ErrorNote message={error} />
      {loading && !data && <StatsSkeleton n={2} rows={3} />}
      {data && (
        <>
          <div className="mb-4 grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Card><p className="text-sm text-muted">Put in so far</p><Figure><Money minor={data.invested_total_minor} currency={profile.base_currency} /></Figure></Card>
            <Card><p className="text-sm text-muted">Going in each month</p><Figure><Money minor={data.monthly_total_minor} currency={profile.base_currency} /></Figure></Card>
          </div>
          <p className="mb-4 text-xs text-muted">These totals are what you have put in. They don’t include interest or growth, and money you invest is never counted as spending.</p>
          {loose.length > 0 && (
            <Card className="mb-4">
              <CardTitle>Investment accounts without a plan</CardTitle>
              <p className="mb-2 text-sm text-muted">The first total includes these. Choose “+ Plan” and select the account to track what goes in each month.</p>
              <ul className="divide-y divide-border text-sm">{loose.map((a) => <li key={a.id} className="flex justify-between gap-3 py-2"><span className="min-w-0 truncate">{a.name}</span><Money minor={a.balance_minor} currency={a.currency} className="font-semibold" /></li>)}</ul>
            </Card>
          )}
          <FoundDeposits className="mb-4" />
          <OverdrawnInvestments className="mb-4" />
          {active.length === 0 ? (
            <Card><Empty title={closed.length > 0 ? "No active plans" : "No plans yet"} hint="Add each SIP, RD or FD as its own plan. Every plan keeps its own total, and the money you put in is tracked as a transfer, not an expense." action={<Button variant="soft" onClick={() => setAdding(true)}>{closed.length > 0 ? "Add a plan" : "Add your first plan"}</Button>} /></Card>
          ) : (
            <Card>
              <h2 className="mb-3 text-sm font-semibold text-muted">Plans ({active.length})</h2>
              <ul className="divide-y divide-border">
                {active.map((p) => (
                  <li key={p.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-3">
                    <div className="min-w-0 flex-1 basis-0">
                      <p className="font-medium [overflow-wrap:anywhere]">{p.name}<span className="ml-2 rounded-full bg-brand/10 px-2 py-0.5 text-xs text-brand">{KIND_LABEL[p.kind]}</span>{matured(p) ? <span className="ml-2 rounded-full bg-warn/15 px-2 py-0.5 text-xs text-warn">matured</span> : p.status === "ended" && <span className="ml-2 rounded-full bg-surface-2 px-2 py-0.5 text-xs text-muted">{p.kind === "fd" ? "deposited" : "complete"}</span>}</p>
                      <p className="text-xs text-muted">
                        {p.instalment_minor != null && p.status === "active" && p.kind !== "fd" && <><Money minor={p.instalment_minor} currency={p.currency} /> {p.frequency ? ((p.interval_n ?? 1) > 1 ? `every ${p.interval_n} ${p.frequency.replace("ly", "s")}` : EVERY[p.frequency]) : ""}{p.from_account_name ? ` from ${p.from_account_name}` : ""}</>}
                        {p.next_instalment_on && <> · next {fmtDate(p.next_instalment_on, { month: "short", day: "numeric", year: "numeric" })}</>}
                        {p.maturity_on && <>{p.status === "active" || p.next_instalment_on ? " · " : ""}matures {fmtDate(p.maturity_on, { month: "short", day: "numeric", year: "numeric" })}</>}
                        {p.kind === "fd" && p.status === "ended" && p.from_account_name && <>{p.maturity_on ? " · " : ""}from {p.from_account_name}</>}
                      </p>
                    </div>
                    <div className="text-right">
                      <Money minor={p.invested_minor} currency={p.currency} className="font-semibold" />
                      <p className="text-xs text-muted">put in</p>
                    </div>
                    <div className="-ml-4 flex basis-full flex-wrap gap-1 lg:ml-0 lg:basis-auto">
                    <Link href={txnsHref({ account_id: p.account_id })} aria-label={`Payments into ${p.name}`} className={rowLinkCls}>Payments</Link>
                    <Button variant="ghost" onClick={() => setEditing(p)}>Edit</Button>
                    {p.invested_minor > 0 && <Button variant={matured(p) ? "primary" : "ghost"} onClick={() => setWithdrawing(p)}>{matured(p) ? "Money is back" : "Withdraw"}</Button>}
                    {p.status === "active" && <Button variant="ghost" onClick={() => setStopping(p)}>Stop</Button>}
                    {p.status === "ended" && p.kind !== "fd" && p.rule_id && <Button variant="ghost" onClick={() => resume(p)}>Start again</Button>}
                    </div>
                    <NotFound p={p} />
                  </li>
                ))}
              </ul>
            </Card>
          )}
          {closed.length > 0 && (
            <Card className="mt-4">
              <h2 className="mb-2 text-sm font-semibold text-muted">Stopped and closed</h2>
              <ul className="divide-y divide-border text-sm">
                {closed.map((p) => (
                  <li key={p.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2 text-muted">
                    <div className="flex min-w-0 grow basis-full justify-between gap-3 sm:basis-0"><span className="truncate">{p.name}</span><span className="shrink-0">{p.invested_minor <= 0 ? p.earned_minor === 0 ? "Money is back" : <>{p.earned_minor > 0 ? "earned" : "lost"} <Money minor={Math.abs(p.earned_minor)} currency={p.currency} className={p.earned_minor > 0 ? "text-income" : undefined} /> on <Money minor={p.put_in_minor} currency={p.currency} /></> : <><Money minor={p.invested_minor} currency={p.currency} /> put in</>}</span></div>
                    <div className="-ml-4 flex gap-1 sm:ml-0">
                      <Link href={txnsHref({ account_id: p.account_id })} aria-label={`Payments into ${p.name}`} className={rowLinkCls}>Payments</Link>
                      <Button variant="ghost" onClick={() => setEditing(p)} aria-label={`Edit ${p.name}`}>Edit</Button>
                      {p.invested_minor > 0 && <Button variant="ghost" onClick={() => setWithdrawing(p)} aria-label={`Withdraw from ${p.name}`}>Withdraw</Button>}
                      {(p.kind !== "fd" || p.invested_minor > 0) && <Button variant="ghost" onClick={() => resume(p)} aria-label={`${p.kind === "fd" ? "Reopen" : "Start"} ${p.name}${p.kind === "fd" ? "" : " again"}`}>{p.kind === "fd" ? "Reopen" : "Start again"}</Button>}
                    </div>
                    <NotFound p={p} />
                  </li>
                ))}
              </ul>
            </Card>
          )}
        </>
      )}
      <Modal open={adding} onClose={() => setAdding(false)} title="New investment plan">
        {adding && <NewPlanForm accounts={accounts.data ?? []} onSaved={() => { setAdding(false); bump(); }} />}
      </Modal>
      <Modal open={editing !== null} onClose={() => setEditing(null)} title="Edit plan">
        {editing && <EditPlanForm key={editing.id} plan={editing} accounts={accounts.data ?? []} onDelete={() => { setDeleting(editing); setEditing(null); }} onSaved={() => { setEditing(null); bump(); }} />}
      </Modal>
      <Modal open={withdrawing !== null} onClose={() => setWithdrawing(null)} title="Money back from this plan">
        {withdrawing && <WithdrawForm key={withdrawing.id} plan={withdrawing} accounts={accounts.data ?? []} onSaved={() => { setWithdrawing(null); bump(); }} />}
      </Modal>
      <ConfirmModal
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title="Delete this plan?"
        message={<>{deleting?.name} and its account will be removed. Instalments the app added go with it. Payments that are on your bank statement, or that you entered yourself, stay and count as spending again. If you chose an account that was there before, or added other entries to it, that account stays, with its transfers.</>}
        confirmLabel="Delete plan"
        danger
        onConfirm={async () => { if (deleting) { await api(`/investments/${deleting.id}`, { method: "DELETE" }); bump(); } }}
      />
      <ConfirmModal
        open={stopping !== null}
        onClose={() => setStopping(null)}
        title="Stop this plan?"
        message={<>{stopping?.name} will stop creating new instalments. What you have put in so far stays in your history and totals.</>}
        confirmLabel="Stop plan"
        danger
        onConfirm={async () => { if (stopping) { await api(`/investments/${stopping.id}/stop`, { method: "POST", body: {} }); bump(); } }}
      />
    </>
  );
}
