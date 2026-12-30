"use client";
import { useEffect, useState } from "react";
import { CartesianGrid, Line, LineChart, ReferenceLine, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import type { Forecast } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, formatMoney, minorDigits, minorToInput, parseAmount } from "@/lib/format";
import { useSession } from "@/components/session";
import { WhatIfCard } from "@/components/whatif-card";
import { AmountInput, Card, CardTitle, Empty, ErrorNote, Field, Money, PageHeader, Segmented, Figure } from "@/components/ui";
import { StatsSkeleton } from "@/components/skeletons";

const KEY = "fin.forecast.min";

export default function ForecastPage() {
  const { profile } = useSession();
  const [days, setDays] = useState<"30" | "60" | "90">("30");
  const [minText, setMinText] = useState("");
  const [min, setMin] = useState(0);
  const cur = profile.base_currency;

  useEffect(() => {
    const saved = localStorage.getItem(KEY);
    // Restore the user's saved threshold once, after hydration.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    if (saved) { setMin(Number(saved)); setMinText(minorToInput(Number(saved), cur)); }
  }, [cur]);

  function changeMin(v: string) {
    setMinText(v);
    const m = parseAmount(v, cur);
    const next = m === null || m < 0 ? 0 : m;
    setMin(next);
    localStorage.setItem(KEY, String(next));
  }

  const { data, error, loading } = useApi<Forecast>(`/forecast?days=${days}&min_balance_minor=${min}`);
  const fmt = (n: number) => formatMoney(n, cur, profile.locale);
  const tick = (n: number) => { const v = n / 10 ** minorDigits(cur); return Math.abs(v) >= 1e6 ? `${(v / 1e6).toFixed(1)}M` : Math.abs(v) >= 1e3 ? `${(v / 1e3).toFixed(0)}k` : String(Math.round(v)); };
  const series = (data?.series ?? []).map((d) => ({ label: fmtDate(d.date), Expected: d.expected_minor, Scheduled: d.committed_minor }));

  return (
    <>
      <PageHeader title="Forecast" />
      <ErrorNote message={error} />
      <div className="mb-4 grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Segmented label="Horizon" value={days} onChange={setDays} options={[{ value: "30", label: "30 days" }, { value: "60", label: "60 days" }, { value: "90", label: "90 days" }]} />
        <Field label="Warn me if my balance dips below"><AmountInput currency={cur} value={minText} onChange={(e) => changeMin(e.target.value)} placeholder="0.00" /></Field>
      </div>
      {loading && !data && <StatsSkeleton n={3} chart rows={4} />}
      {data && (
        <>
          {data.first_breach ? (
            <div role="alert" className="mb-4 rounded-2xl border border-expense/40 bg-expense/10 p-4">
              <p className="font-semibold text-expense">Heads up: your balance dips below {fmt(data.min_balance_minor)} on {fmtDate(data.first_breach.date, { weekday: "short", month: "short", day: "numeric" })}</p>
              <p className="mt-1 text-sm">Projected {fmt(data.first_breach.balance_minor)}.{data.first_breach.items.length > 0 && " Mostly because of:"}</p>
              <ul className="mt-1 text-sm">
                {data.first_breach.items.map((i, n) => <li key={n}>{fmtDate(i.date)} · {i.label} · <Money minor={i.delta_minor} currency={cur} /></li>)}
              </ul>
            </div>
          ) : (
            <p className="mb-4 rounded-2xl bg-income/10 px-4 py-3 text-sm text-income">Smooth sailing: your balance stays above {fmt(data.min_balance_minor)} for the next {data.days} days.</p>
          )}
          <div className="mb-4 grid grid-cols-1 gap-4 sm:grid-cols-3">
            <Card><p className="text-sm text-muted">Left after this week’s bills</p><Figure><Money minor={data.safe_to_spend.week_minor} currency={cur} /></Figure><p className="mt-1 text-xs text-muted">Your money now, less <Money minor={data.safe_to_spend.committed_minor} currency={cur} /> of bills{data.safe_to_spend.goals_minor > 0 && <> and <Money minor={data.safe_to_spend.goals_minor} currency={cur} /> for goals</>} in the next 7 days. It is not a target: rent and bills after that still need money.</p></Card>
            <Card><p className="text-sm text-muted">Spendable now</p><Figure size="md"><Money minor={data.start_balance_minor} currency={cur} /></Figure><p className="mt-1 text-xs text-muted">Bank, cash, wallet and savings accounts.</p></Card>
            <Card><p className="text-sm text-muted">Lowest point</p><Figure size="md"><Money minor={data.lowest?.expected_minor ?? 0} currency={cur} /></Figure><p className="mt-1 text-xs text-muted">{data.lowest ? fmtDate(data.lowest.date) : "-"}</p></Card>
          </div>
          <Card>
            <CardTitle>Projected balance</CardTitle>
            <div className="h-64 min-w-0" role="img" aria-label="Projected balance for each of the next days">
              <ResponsiveContainer width="100%" height="100%">
                <LineChart data={series} accessibilityLayer={false}>
                  <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--border)" />
                  <XAxis dataKey="label" tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} minTickGap={24} />
                  <YAxis tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} width={48} tickFormatter={tick} />
                  <Tooltip formatter={(v) => fmt(Number(v))} contentStyle={{ background: "var(--surface)", border: "1px solid var(--border)", borderRadius: 12, color: "var(--fg)" }} />
                  <ReferenceLine y={data.min_balance_minor} stroke="var(--expense)" strokeDasharray="4 4" />
                  <Line type="stepAfter" dataKey="Scheduled" stroke="var(--muted)" strokeWidth={1.5} dot={false} strokeDasharray="4 3" isAnimationActive={false} />
                  <Line type="monotone" dataKey="Expected" stroke="var(--brand)" strokeWidth={2.5} dot={false} isAnimationActive={false} />
                </LineChart>
              </ResponsiveContainer>
            </div>
            <p className="mt-2 text-xs text-muted">Solid line: scheduled bills and income plus your typical everyday spending (about <Money minor={data.daily_spend_minor} currency={cur} /> a day, from the last 90 days). Dashed: scheduled items only.</p>
          </Card>
          <Card className="mt-4">
            <CardTitle>Scheduled in this period</CardTitle>
            {data.items.length === 0 ? <Empty title="Nothing scheduled" hint="Add recurring bills and income under Upcoming to make the forecast sharper." /> : (
              <ul className="divide-y divide-border text-sm">
                {data.items.map((i, n) => (
                  <li key={n} className="flex justify-between gap-3 py-2"><span className="min-w-0 truncate"><span className="text-muted">{fmtDate(i.date)}</span> · {i.label}</span><Money minor={i.delta_minor} currency={cur} className={i.delta_minor < 0 ? "text-expense" : "text-income"} /></li>
                ))}
              </ul>
            )}
            <p className="mt-2 text-xs text-muted">A deposit that matures is not included, because you can put the money in again. Upcoming shows its date.</p>
          </Card>
          <WhatIfCard forecast={data} days={Number(days)} min={min} />
        </>
      )}
    </>
  );
}
