"use client";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { Suspense, useState } from "react";
import { api, errMsg, type Txn } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, monthEnd, todayStr } from "@/lib/format";
import { Card, CardTitle, ErrorNote, Field, Input, Money, PageHeader, Figure, Button, Empty } from "@/components/ui";
import { useSession } from "@/components/session";
import { TxnEditModal } from "@/components/txn-edit-modal";
import { StatsSkeleton } from "@/components/skeletons";

interface Summary {
  month: string; base_currency: string; income_minor: number; expense_minor: number; net_minor: number;
  savings_rate_pct: number | null; previous_income_minor: number; previous_expense_minor: number; transactions: number;
  top_categories: { category_id: string | null; name: string; total_minor: number; previous_minor: number }[];
  largest_expenses: { id: string; payee: string | null; category_name: string | null; occurred_on: string; amount_minor: number }[];
  budgets_total: number; budgets_over: number; subscription_monthly_minor: number;
}

export default function SummaryPage() {
  return (
    <Suspense>
      <SummaryView />
    </Suspense>
  );
}

function Delta({ now, before, goodWhenDown }: { now: number; before: number; goodWhenDown?: boolean }) {
  if (before <= 0) return null;
  const pct = Math.round(((now - before) / before) * 100);
  if (pct === 0) return <span className="text-xs text-muted">same as last month</span>;
  const good = goodWhenDown ? pct < 0 : pct > 0;
  return <span className={`text-xs ${good ? "text-income" : "text-expense"}`}>{pct > 0 ? "▲" : "▼"} {Math.abs(pct)}% vs last month</span>;
}

function SummaryView() {
  const params = useSearchParams();
  const { openAdd, notify } = useSession();
  const [editing, setEditing] = useState<Txn | null>(null);
  async function open(id: string) {
    try { setEditing(await api<Txn>(`/transactions/${id}`)); } catch (e) { notify(errMsg(e, "Couldn’t open that transaction. Try again.")); }
  }
  const [month, setMonth] = useState(params.get("month") ?? todayStr().slice(0, 7));
  const { data, error, loading } = useApi<Summary>(`/reports/monthly-summary?month=${month}`);
  return (
    <>
      <PageHeader title="Month in review" />
      <div className="mb-4 max-w-48">
        <Field label="Month"><Input type="month" value={month} onChange={(e) => e.target.value && setMonth(e.target.value)} /></Field>
      </div>
      <ErrorNote message={error} />
      {loading && !data && <StatsSkeleton n={3} rows={5} />}
      {data && (
        <div className="grid grid-cols-1 gap-4">
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
            <Card><p className="text-sm text-muted">Income</p><Figure size="md"><Money minor={data.income_minor} /></Figure><Delta now={data.income_minor} before={data.previous_income_minor} /></Card>
            <Card><p className="text-sm text-muted">Spent</p><Figure size="md"><Money minor={data.expense_minor} /></Figure><Delta now={data.expense_minor} before={data.previous_expense_minor} goodWhenDown /></Card>
            <Card>
              <p className="text-sm text-muted">Left over</p>
              <Figure size="md" className={data.net_minor < 0 ? "text-expense" : ""}><Money minor={data.net_minor} /></Figure>
              {data.savings_rate_pct !== null && <span className="text-xs text-muted">{data.savings_rate_pct >= 0 ? `You kept ${data.savings_rate_pct}% of your income` : "You spent more than you earned"}</span>}
            </Card>
          </div>

          {data.transactions === 0 ? (
            <Card><Empty title="Nothing recorded for this month" hint="Pick another month above, or add what you earned and spent." action={<Button variant="soft" onClick={openAdd}>Add a transaction</Button>} /></Card>
          ) : (
            <>
              <Card>
                <CardTitle>Where it went</CardTitle>
                <ul className="space-y-3">
                  {data.top_categories.map((c) => {
                    const share = data.expense_minor > 0 ? Math.min(100, Math.round((c.total_minor / data.expense_minor) * 100)) : 0;
                    return (
                      <li key={c.name}>
                        <div className="mb-1 flex justify-between text-sm">
                          <Link href={`/transactions?kind=expense&from=${data.month}-01&to=${monthEnd(`${data.month}-01`)}&category_id=${c.category_id ?? "none"}`} className="-my-3 inline-block py-3 font-medium hover:underline">{c.name}</Link>
                          <span className="tabular text-muted"><Money minor={c.total_minor} /> · {share}%</span>
                        </div>
                        <div className="h-2 overflow-hidden rounded-full bg-surface-2"><div className="h-full rounded-full bg-brand" style={{ width: `${share}%` }} /></div>
                        {c.previous_minor > 0 && <p className="mt-0.5 text-xs text-muted"><Delta now={c.total_minor} before={c.previous_minor} goodWhenDown /></p>}
                      </li>
                    );
                  })}
                </ul>
              </Card>
              {data.largest_expenses.length > 0 && (
                <Card>
                  <CardTitle>Biggest expenses</CardTitle>
                  <ul className="divide-y divide-border text-sm">
                    {data.largest_expenses.map((t) => (
                      <li key={t.id}>
                        <button type="button" onClick={() => open(t.id)} className="-mx-2 flex min-h-11 w-[calc(100%+1rem)] items-center justify-between gap-3 rounded-lg px-2 py-2.5 text-left hover:bg-surface-2">
                        <span className="min-w-0"><span className="block truncate font-medium">{t.payee ?? t.category_name ?? "Expense"}</span><span className="text-xs text-muted">{fmtDate(t.occurred_on)}{t.category_name && t.payee ? ` · ${t.category_name}` : ""}</span></span>
                        <Money minor={t.amount_minor} sign="expense" className="font-semibold" />
                        </button>
                      </li>
                    ))}
                  </ul>
                </Card>
              )}
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                {data.budgets_total > 0 && (
                  <Card><p className="text-sm text-muted">Budgets</p><p className="mt-1 font-medium">{data.budgets_over === 0 ? `All ${data.budgets_total} stayed within their limit` : `${data.budgets_over} of ${data.budgets_total} went over`}</p><Link href="/budgets" className="-mx-2 inline-flex min-h-11 items-center px-2 text-sm text-brand sm:min-h-8">Open budgets</Link></Card>
                )}
                {data.subscription_monthly_minor > 0 && (
                  <Card><p className="text-sm text-muted">Subscriptions</p><p className="mt-1 font-medium"><Money minor={data.subscription_monthly_minor} /> a month</p><Link href="/subscriptions" className="-mx-2 inline-flex min-h-11 items-center px-2 text-sm text-brand sm:min-h-8">Review them</Link></Card>
                )}
              </div>
            </>
          )}
        </div>
      )}
      <TxnEditModal txn={editing} onClose={() => setEditing(null)} />
    </>
  );
}
