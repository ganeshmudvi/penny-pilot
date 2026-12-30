"use client";
import Link from "next/link";
import { useState } from "react";
import { api, type Account, type Loan } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, txnsHref } from "@/lib/format";
import { useSession } from "@/components/session";
import { Button, Card, ConfirmModal, Empty, ErrorNote, Figure, Modal, Money, PageHeader, Progress, rowLinkCls } from "@/components/ui";
import { LoanForm, LoanPayForm, LoanPlan } from "@/components/loan-forms";
import { CardGridSkeleton } from "@/components/skeletons";

type Dialog = { what: "add" } | { what: "edit" | "pay" | "plan" | "delete"; loan: Loan };
const TITLE = { add: "New loan", edit: "Edit loan", pay: "Extra payment", plan: "EMIs to come", delete: "" };

function LoanCard({ l, open }: { l: Loan; open: (d: Dialog) => void }) {
  const paid = l.borrowed_minor === null ? null : Math.max(0, l.borrowed_minor - l.owed_minor);
  const long = { day: "numeric", month: "short", year: "numeric" } as const;
  return (
    <Card>
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <h2 className="font-semibold [overflow-wrap:anywhere]">{l.name}</h2>
          <p className="text-xs text-muted">{l.annual_rate}% a year{l.from_account_name ? ` · from ${l.from_account_name}` : ""}</p>
        </div>
        <Button variant="ghost" aria-label={`Edit ${l.name}`} onClick={() => open({ what: "edit", loan: l })}>Edit</Button>
      </div>
      <p className="mt-3 text-xs text-muted">Still owed</p>
      <p className="text-2xl font-semibold"><Money minor={l.owed_minor} currency={l.currency} /></p>
      {paid !== null && l.borrowed_minor !== null && (
        <div className="mt-2">
          <Progress value={paid} max={l.borrowed_minor} gain label={`${l.name} paid off`} />
          <p className="mt-1.5 text-xs text-muted"><Money minor={paid} currency={l.currency} /> of <Money minor={l.borrowed_minor} currency={l.currency} /> paid off</p>
        </div>
      )}
      <dl className="mt-3 grid grid-cols-2 gap-x-4 gap-y-2 text-sm">
        <div><dt className="text-xs text-muted">EMI</dt><dd>{l.emi_minor === null ? "Not set" : <Money minor={l.emi_minor} currency={l.currency} />}</dd></div>
        <div><dt className="text-xs text-muted">Next EMI</dt><dd>{l.next_emi_on ? fmtDate(l.next_emi_on, long) : "Paused"}</dd></div>
        <div><dt className="text-xs text-muted">Ends</dt><dd>{l.ends_on ? fmtDate(l.ends_on, { month: "short", year: "numeric" }) : "Not known"}{l.emis_left ? <span className="block text-xs text-muted">{l.emis_left === 1 ? "1 EMI left" : `${l.emis_left} EMIs left`}</span> : null}</dd></div>
        <div><dt className="text-xs text-muted">Interest to pay</dt><dd>{l.interest_left_minor === null ? "Not known" : <Money minor={l.interest_left_minor} currency={l.currency} />}</dd></div>
      </dl>
      {!l.next_emi_on && <p className="mt-3 rounded-xl bg-warn/10 px-3 py-2 text-xs">No EMI is due, because the repeating payment is paused. <Link href="/recurring" className="font-medium text-brand underline">Resume it in Upcoming</Link></p>}
      {l.interest_paid_minor > 0 && <p className="mt-2 text-xs text-muted">Interest recorded so far: <Money minor={l.interest_paid_minor} currency={l.currency} /></p>}
      {l.notes && <p className="mt-2 text-xs text-muted [overflow-wrap:anywhere]">{l.notes}</p>}
      <div className="-mx-2 mt-2 flex flex-wrap gap-1">
        {l.next_emi_on && <Button variant="ghost" className="!px-3" onClick={() => open({ what: "plan", loan: l })}>EMIs to come</Button>}
        <Button variant="ghost" className="!px-3" onClick={() => open({ what: "pay", loan: l })}>Extra payment</Button>
        <Link href={txnsHref({ account_id: l.account_id })} aria-label={`Payments of ${l.name}`} className={`${rowLinkCls} !px-3`}>Payments</Link>
      </div>
    </Card>
  );
}

export default function LoansPage() {
  const { bump, profile } = useSession();
  const { data, error, loading } = useApi<Loan[]>("/loans");
  const accounts = useApi<Account[]>("/accounts");
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const close = () => setDialog(null);
  const done = () => { close(); bump(); };
  const active = (data ?? []).filter((l) => l.status === "active");
  const closed = (data ?? []).filter((l) => l.status === "closed");
  // A sum only makes sense in one currency.
  const one = active.length > 1 && active.every((l) => l.currency === active[0].currency);
  const sum = (f: (l: Loan) => number) => active.reduce((n, l) => n + f(l), 0);

  return (
    <>
      <PageHeader title="Loans" action={<Button onClick={() => setDialog({ what: "add" })}>+ Loan</Button>} />
      <ErrorNote message={error} />
      {loading && !data && <CardGridSkeleton />}
      {data && active.length === 0 && <Card><Empty title={closed.length ? "No loans to pay" : "No loans yet"} hint="Add a home, car or personal loan. Each EMI then lowers what you owe, and only the interest counts as spending." action={<Button variant="soft" onClick={() => setDialog({ what: "add" })}>Add a loan</Button>} /></Card>}
      {one && (
        <div className="mb-4 grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Card><p className="text-sm text-muted">You owe in all</p><Figure><Money minor={sum((l) => l.owed_minor)} currency={active[0].currency} /></Figure></Card>
          <Card><p className="text-sm text-muted">EMIs each month</p><Figure><Money minor={sum((l) => (l.next_emi_on ? l.emi_minor ?? 0 : 0))} currency={active[0].currency} /></Figure></Card>
        </div>
      )}
      {active.length > 0 && <p className="mb-4 text-xs text-muted">Your EMI pays the interest of the month first, and the rest lowers the loan. Only the interest counts as spending. Net worth in {profile.base_currency} includes what you owe.</p>}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">{active.map((l) => <LoanCard key={l.id} l={l} open={setDialog} />)}</div>
      {closed.length > 0 && (
        <Card className="mt-4">
          <h2 className="mb-2 text-sm font-semibold text-muted">Paid off</h2>
          <ul className="divide-y divide-border text-sm">
            {closed.map((l) => (
              <li key={l.id} className="flex flex-wrap items-center justify-between gap-x-3 py-1">
                <span className="min-w-0 truncate text-muted">{l.name} · <Money minor={l.interest_paid_minor} currency={l.currency} /> interest</span>
                <span className="flex"><Link href={txnsHref({ account_id: l.account_id })} aria-label={`Payments of ${l.name}`} className={rowLinkCls}>Payments</Link><Button variant="ghost" aria-label={`Edit ${l.name}`} onClick={() => setDialog({ what: "edit", loan: l })}>Edit</Button></span>
              </li>
            ))}
          </ul>
        </Card>
      )}
      <Modal open={dialog !== null && dialog.what !== "delete"} onClose={close} title={dialog ? TITLE[dialog.what] : ""}>
        {dialog?.what === "add" && accounts.data && <LoanForm accounts={accounts.data} onSaved={done} />}
        {dialog?.what === "edit" && <LoanForm loan={dialog.loan} accounts={accounts.data ?? []} onSaved={done} onDelete={() => setDialog({ what: "delete", loan: dialog.loan })} />}
        {dialog?.what === "pay" && <LoanPayForm loan={dialog.loan} accounts={accounts.data ?? []} onSaved={done} />}
        {dialog?.what === "plan" && <LoanPlan loan={dialog.loan} />}
      </Modal>
      <ConfirmModal
        open={dialog?.what === "delete"}
        onClose={close}
        title="Delete this loan?"
        message={<>{dialog?.what === "delete" && dialog.loan.name} and its interest will be removed. EMIs the app added go with it. Payments that are on your bank statement stay and count as spending again.</>}
        confirmLabel="Delete loan"
        danger
        onConfirm={async () => { if (dialog?.what === "delete") { await api(`/loans/${dialog.loan.id}`, { method: "DELETE" }); bump(); } }}
      />
    </>
  );
}
