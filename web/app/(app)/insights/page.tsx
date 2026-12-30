"use client";
import Link from "next/link";
import { useState } from "react";
import type { Anomaly, Compare, Insight } from "@/lib/api";
import { AiCard } from "@/components/ai-card";
import { ReportsCard } from "@/components/reports-card";
import { txnsHref } from "@/lib/format";
import { useAllLoaded, useApi } from "@/lib/hooks";
import { Card, CardTitle, Empty, ErrorNote, Field, Money, PageHeader, Segmented, Select } from "@/components/ui";
import { CardGridSkeleton, ListSkeleton } from "@/components/skeletons";

const TONE: Record<Insight["tone"], string> = {
  watch: "border-warn/40 bg-warn/10",
  good: "border-income/40 bg-income/10",
  info: "border-border bg-surface",
};

function monthOptions() {
  const out: { value: string; label: string }[] = [];
  const d = new Date();
  for (let i = 0; i < 13; i++) {
    const m = new Date(d.getFullYear(), d.getMonth() - i, 1);
    const value = `${m.getFullYear()}-${String(m.getMonth() + 1).padStart(2, "0")}`;
    out.push({ value, label: m.toLocaleDateString(undefined, { month: "long", year: "numeric" }) });
  }
  return out;
}

export default function InsightsPage() {
  const feed = useApi<{ currency: string; items: Insight[] }>("/insights");
  const months = monthOptions();
  const [month, setMonth] = useState(months[0].value);
  const [against, setAgainst] = useState<"prev" | "year">("prev");
  const anomalies = useApi<Anomaly[]>("/insights/anomalies");
  const cmp = useApi<Compare>(`/insights/compare?month=${month}&against=${against}`);
  const c = cmp.data;
  const ready = useAllLoaded(feed, anomalies, cmp);
  const diff = (a: number, b: number) => (b > 0 ? Math.round(((a - b) / b) * 100) : null);

  return (
    <>
      <PageHeader title="Insights" />
      <ErrorNote message={feed.error} />
      {ready && (anomalies.data?.length ?? 0) > 0 && (
        <Card className="mb-4 border-warn/40">
          <CardTitle>Worth a second look</CardTitle>
          <ul className="divide-y divide-border text-sm">
            {anomalies.data!.map((a, i) => (
              <li key={i} className="py-2">
                <p className="font-medium">{a.title}</p>
                <p className="text-muted">{a.detail}</p>
                {a.link && <Link href={a.link} className="inline-flex min-h-11 items-center text-brand sm:min-h-0">Take a look</Link>}
              </li>
            ))}
          </ul>
        </Card>
      )}
      {!ready && <CardGridSkeleton n={6} />}
      {ready && feed.data && (
        feed.data.items.length === 0 ? (
          <Card><Empty title="Nothing unusual right now" hint="Insights appear as you log more spending: categories running high, big one-off charges, budgets burning fast." /></Card>
        ) : (
          <ul className="grid grid-cols-1 gap-3 md:grid-cols-2">
            {feed.data.items.map((i) => (
              <li key={i.id} className={`rounded-2xl border p-4 ${TONE[i.tone]}`}>
                <p className="font-semibold">{i.title}</p>
                <p className="mt-1 text-sm text-muted">{i.detail}</p>
                {i.link && <Link href={`/transactions?${i.link}`} className="mt-1 inline-flex min-h-11 items-center text-sm font-medium text-brand sm:min-h-0">See the transactions →</Link>}
              </li>
            ))}
          </ul>
        )
      )}

      {ready && <><Card className="mt-6">
        <CardTitle>Compare months</CardTitle>
        <div className="mb-3 grid grid-cols-1 gap-3 sm:grid-cols-2">
          <Field label="Month"><Select value={month} onChange={(e) => setMonth(e.target.value)}>{months.map((m) => <option key={m.value} value={m.value}>{m.label}</option>)}</Select></Field>
          <Field group label="Against"><Segmented label="Compare against" value={against} onChange={setAgainst} options={[{ value: "prev", label: "Month before" }, { value: "year", label: "Same month last year" }]} /></Field>
        </div>
        <ErrorNote message={cmp.error} />
        {cmp.loading && !c && <ListSkeleton rows={6} />}
        {c && (
          <>
            <div className="mb-4 grid grid-cols-1 gap-3 sm:grid-cols-2">
              {([["Spent", "expense_minor"], ["Earned", "income_minor"]] as const).map(([name, key]) => {
                const pct = diff(c.current[key], c.previous[key]);
                return (
                  <div key={key} className="rounded-xl bg-surface-2 p-3">
                    <p className="text-xs text-muted">{name}, {c.current.label}</p>
                    <p className="text-xl font-semibold"><Money minor={c.current[key]} currency={c.currency} /></p>
                    <p className="text-xs text-muted">{c.previous.label}: <Money minor={c.previous[key]} currency={c.currency} />{pct !== null && <> · {pct > 0 ? "+" : ""}{pct}%</>}</p>
                  </div>
                );
              })}
            </div>
            {c.categories.length === 0 ? <Empty title="No spending in either month" /> : (
              <div className="overflow-x-auto">
                <table className="w-full text-sm">
                  <thead><tr className="text-left text-xs text-muted"><th className="py-2 font-medium">Category</th><th className="py-2 pl-4 text-right font-medium">{c.current.label}</th><th className="hidden py-2 pl-4 text-right font-medium sm:table-cell">{c.previous.label}</th><th className="py-2 pl-4 text-right font-medium">Change</th></tr></thead>
                  <tbody className="divide-y divide-border">
                    {c.categories.map((r) => {
                      // Each amount opens the transactions of its own month.
                      const open = (m: Compare["current"], minor: number) => minor === 0
                        ? <Money minor={0} currency={c.currency} />
                        : <Link href={txnsHref({ kind: "expense", category_id: r.category_id ?? "none", from: m.from, to: m.to })} aria-label={`${r.category} transactions, ${m.label}`} className="inline-flex min-h-11 items-center underline decoration-border underline-offset-4 hover:decoration-current sm:min-h-8"><Money minor={minor} currency={c.currency} /></Link>;
                      return (
                      <tr key={r.category_id ?? "none"}>
                        <td className="py-2">{r.category}<span className="block text-xs text-muted sm:hidden">{c.previous.label}: {open(c.previous, r.previous_minor)}</span></td>
                        <td className="py-2 pl-4 text-right">{open(c.current, r.current_minor)}</td>
                        <td className="hidden py-2 pl-4 text-right text-muted sm:table-cell">{open(c.previous, r.previous_minor)}</td>
                        <td className={`py-2 pl-4 text-right ${r.delta_minor > 0 ? "text-expense" : r.delta_minor < 0 ? "text-income" : "text-muted"}`}><span className="whitespace-nowrap">{r.delta_minor > 0 ? "+" : ""}<Money minor={r.delta_minor} currency={c.currency} /></span>{r.delta_pct !== null && <span className="block text-xs sm:inline"> ({r.delta_pct > 0 ? "+" : ""}{r.delta_pct}%)</span>}</td>
                      </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </>
        )}
      </Card>
      <ReportsCard />
      <AiCard /></>}
    </>
  );
}
