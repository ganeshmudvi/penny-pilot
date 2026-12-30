"use client";
import Link from "next/link";
import { DateField } from "@/components/date-field";
import { useRouter } from "next/navigation";
import { useMemo, useState } from "react";
import { Bar, BarChart, CartesianGrid, Cell, Legend, Pie, PieChart, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import type { Dashboard, Txn } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { compactNumber, PALETTE } from "@/lib/chart";
import { addDays, fmtDate, formatMoney, minorDigits, monthEnd, monthStart, todayStr, txnsHref } from "@/lib/format";
import { useSession } from "@/components/session";
import { BalanceNotice } from "@/components/balance-notice";
import { Button, Card, CardTitle, cardLinkCls, Empty, ErrorNote, Money, PageHeader, Progress, Select, Figure } from "@/components/ui";
import { TxnRow } from "@/components/txn-row";
import { TxnEditModal } from "@/components/txn-edit-modal";
import { DashboardSkeleton } from "@/components/skeletons";


type Period = "this_month" | "last_month" | "30d" | "90d" | "ytd" | "custom";

function rangeFor(p: Period, custom: { from: string; to: string }) {
  const today = todayStr();
  switch (p) {
    case "this_month": return { from: monthStart(today), to: monthEnd(today) };
    case "last_month": {
      const prev = addDays(monthStart(today), -1);
      return { from: monthStart(prev), to: prev };
    }
    case "30d": return { from: addDays(today, -29), to: today };
    case "90d": return { from: addDays(today, -89), to: today };
    case "ytd": return { from: `${today.slice(0, 4)}-01-01`, to: today };
    default: return custom;
  }
}

/** How the transactions filter asks for entries without a category. */
const NO_CATEGORY = "none";

export default function DashboardPage() {
  const { profile, openAdd } = useSession();
  const [period, setPeriod] = useState<Period>("this_month");
  const [custom, setCustom] = useState({ from: addDays(todayStr(), -29), to: todayStr() });
  const [editing, setEditing] = useState<Txn | null>(null);
  const [hover, setHover] = useState<number | null>(null);
  const router = useRouter();
  const range = rangeFor(period, custom);
  const valid = range.from && range.to && range.from <= range.to;
  const { data, error, loading } = useApi<Dashboard>(valid ? `/reports/dashboard?from=${range.from}&to=${range.to}` : null);
  const cur = profile.base_currency;
  const digits = minorDigits(cur);

  const series = useMemo(
    () =>
      (data?.series ?? []).map((s) => ({
        bucket: s.bucket,
        label: data?.series_unit === "month" ? fmtDate(s.bucket, { month: "short", year: "2-digit" }) : fmtDate(s.bucket),
        Income: s.income_minor / 10 ** digits,
        Expense: s.expense_minor / 10 ** digits,
      })),
    [data, digits],
  );
  // Categories where refunds outweigh spending can't be a slice; they are listed below the others.
  const givenBack = (data?.by_category ?? []).filter((c) => c.total_minor < 0);
  const pie = (data?.by_category ?? []).filter((c) => c.total_minor > 0).map((c) => ({ id: c.category_id ?? NO_CATEGORY, name: c.name, value: c.total_minor / 10 ** digits }));
  const topPie =
    pie.length > 8
      ? [...pie.slice(0, 8), { id: pie.slice(8).map((p) => p.id).join(","), name: "Other", value: pie.slice(8).reduce((a, b) => a + b.value, 0) }]
      : pie;
  const pieTotal = topPie.reduce((a, b) => a + b.value, 0);
  // Drill down: open the transactions behind a slice, for the selected period.
  const drillBar = (bucket: string, kind: "income" | "expense") => {
    const to = data?.series_unit === "month" ? monthEnd(bucket) : bucket;
    router.push(`/transactions?kind=${kind}&from=${bucket}&to=${to}`);
  };
  const drill = (i: number) => {
    const slice = topPie[i];
    if (slice) router.push(txnsHref({ category_id: slice.id, kind: "expense", from: range.from, to: range.to }));
  };
  const tooltipProps = {
    contentStyle: {
      background: "var(--surface)",
      border: "1px solid var(--border)",
      borderRadius: 12,
      color: "var(--fg)",
      boxShadow: "0 8px 24px rgb(0 0 0 / 0.12)",
      fontSize: 13,
    },
    labelStyle: { color: "var(--muted)", marginBottom: 4 },
    itemStyle: { color: "var(--fg)" },
    cursor: { fill: "var(--surface-2)", fillOpacity: 0.7, stroke: "none" },
  } as const;
  const fmt = (v: number) => formatMoney(Math.round(v * 10 ** digits), cur, profile.locale);
  // Whole units in the middle of the ring, where there is little room; exact amounts are in the list beside it.
  const center = new Intl.NumberFormat(profile.locale, { style: "currency", currency: cur, maximumFractionDigits: 0 }).format(hover === null ? (data?.expense_minor ?? 0) / 10 ** digits : (topPie[hover]?.value ?? 0));

  return (
    <>
      <PageHeader
        title={`Hi, ${profile.display_name.split(" ")[0]}`}
        action={
          <Select aria-label="Period" value={period} onChange={(e) => setPeriod(e.target.value as Period)} className="!w-auto">
            <option value="this_month">This month</option>
            <option value="last_month">Last month</option>
            <option value="30d">Last 30 days</option>
            <option value="90d">Last 90 days</option>
            <option value="ytd">Year to date</option>
            <option value="custom">Custom range</option>
          </Select>
        }
      />
      {period === "custom" && (
        <div className="mb-4 flex flex-wrap gap-3">
          <div className="flex items-center gap-2 text-sm">From <DateField aria-label="From date" required className="w-44" value={custom.from} onChange={(v) => setCustom({ ...custom, from: v })} /></div>
          <div className="flex items-center gap-2 text-sm">To <DateField aria-label="To date" required className="w-44" value={custom.to} onChange={(v) => setCustom({ ...custom, to: v })} /></div>
        </div>
      )}
      {!valid && period === "custom" && (
        <p role="alert" className="mb-4 rounded-xl bg-warn/10 px-3 py-2 text-sm">
          {!range.from || !range.to
            ? "Pick both a start and an end date to see this range."
            : "Your range ends before it starts. Swap the dates and the numbers will come back."}
        </p>
      )}
      <ErrorNote message={error} />
      <BalanceNotice />
      {valid && loading && !data && <DashboardSkeleton />}
      {valid && data && (
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-6">
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-3 lg:col-span-6">
            <Card>
              <p className="text-sm text-muted">Available balance</p>
              <Figure><Money minor={data.available_minor} /></Figure>
              <p className="mt-1 text-xs text-muted">Bank, savings, cash and wallets, in {cur}</p>
              {data.card_debt_minor > 0 && <p className="mt-1 text-xs text-muted">You owe <Money minor={data.card_debt_minor} /> on credit cards</p>}
            </Card>
            <Card>
              <p className="text-sm text-muted">Income</p>
              <Figure className="text-income"><Money minor={data.income_minor} /></Figure>
            </Card>
            <Card>
              <p className="text-sm text-muted">Expenses</p>
              <Figure className="text-expense"><Money minor={data.expense_minor} /></Figure>
              <p className="mt-1 text-xs text-muted">
                Net {data.income_minor - data.expense_minor >= 0 ? "saved" : "overspent"}{" "}
                <Money minor={Math.abs(data.income_minor - data.expense_minor)} />
              </p>
              {data.refunds_minor > 0 && <p className="mt-1 text-xs text-muted">After <Money minor={data.refunds_minor} /> refunded to your cards</p>}
            </Card>
          </div>

          <Card className="lg:col-span-3">
            <CardTitle>Spending by category</CardTitle>
            {topPie.length === 0 && givenBack.length === 0 ? (
              <Empty title="No spending in this period" hint="Add an expense to see where your money goes." />
            ) : (
              <div className="grid grid-cols-1 items-center gap-3 sm:grid-cols-2 lg:grid-cols-1 xl:grid-cols-2">
                <div className="relative h-48 min-w-0">
                  <ResponsiveContainer width="100%" height="100%">
                    <PieChart accessibilityLayer={false}>
                      <Pie
                        data={topPie}
                        dataKey="value"
                        nameKey="name"
                        innerRadius="58%"
                        outerRadius="90%"
                        paddingAngle={topPie.length > 1 ? 2 : 0}
                        stroke="none"
                        isAnimationActive={false}
                        onMouseEnter={(_, i) => setHover(i)}
                        onMouseLeave={() => setHover(null)}
                        onClick={(_, i) => drill(i)}
                      >
                        {topPie.map((p, i) => (
                          <Cell
                            key={i}
                            fill={PALETTE[i % PALETTE.length]}
                            fillOpacity={hover === null || hover === i ? 1 : 0.35}
                            style={{ cursor: "pointer", transition: "fill-opacity 120ms" }}
                          />
                        ))}
                      </Pie>
                    </PieChart>
                  </ResponsiveContainer>
                  {/* Center label: total, or the hovered slice */}
                  <div className="pointer-events-none absolute inset-0 grid place-items-center text-center">
                    <div className="max-w-[45%]">
                      <p className="truncate text-xs text-muted">{hover === null ? "Total spent" : topPie[hover]?.name}</p>
                      <p className={`tabular font-semibold leading-tight ${center.length > 9 ? "text-sm" : "text-lg"}`}>{center}</p>
                      {hover !== null && pieTotal > 0 && (
                        <p className="text-xs text-muted">{Math.round(((topPie[hover]?.value ?? 0) / pieTotal) * 100)}%</p>
                      )}
                    </div>
                  </div>
                </div>
                <ul className="space-y-0.5 text-sm" aria-label="Spending by category">
                  {topPie.map((p, i) => (
                    <li key={p.id}>
                      <button
                        type="button"
                        onClick={() => drill(i)}
                        onMouseEnter={() => setHover(i)}
                        onMouseLeave={() => setHover(null)}
                        onFocus={() => setHover(i)}
                        onBlur={() => setHover(null)}
                        title={`View ${p.name} transactions`}
                        className={`flex min-h-11 w-full items-center gap-2 rounded-lg px-2 sm:min-h-9 text-left hover:bg-surface-2 ${hover === i ? "bg-surface-2" : ""}`}
                      >
                        <span aria-hidden className="size-3 shrink-0 rounded-sm" style={{ background: PALETTE[i % PALETTE.length] }} />
                        <span className="min-w-0 flex-1 truncate">{p.name}</span>
                        <span className="tabular text-muted">{fmt(p.value)}</span>
                      </button>
                    </li>
                  ))}
                  {givenBack.map((c) => (
                    <li key={c.category_id ?? "back"} className="flex min-h-11 items-center gap-2 px-2 sm:min-h-9">
                      <span aria-hidden className="size-3 shrink-0" />
                      <span className="min-w-0 flex-1 truncate">{c.name}<span className="sr-only"> refunded</span></span>
                      <span className="tabular text-income"><Money minor={c.total_minor} /></span>
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </Card>

          <Card className="lg:col-span-3">
            <CardTitle>Income vs. expense</CardTitle>
            {series.length === 0 ? (
              <Empty title="Nothing to chart yet" hint="Income and spending in this period appear here day by day." />
            ) : (
              <div className="h-56 min-w-0" role="group" aria-label="Income versus expense over time. Click a bar to see its transactions.">
                <ResponsiveContainer width="100%" height="100%">
                  <BarChart data={series} accessibilityLayer={false}>
                    <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--border)" />
                    <XAxis dataKey="label" tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} minTickGap={16} />
                    <YAxis tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} width={48} tickFormatter={(v: number) => compactNumber(v, profile.locale)} />
                    <Tooltip formatter={(v) => fmt(Number(v))} {...tooltipProps} />
                    <Legend />
                    <Bar dataKey="Income" fill="#10b981" radius={[4, 4, 0, 0]} cursor="pointer" isAnimationActive={false} onClick={(d) => drillBar((d as unknown as { bucket: string }).bucket, "income")} />
                    <Bar dataKey="Expense" fill="#f97316" radius={[4, 4, 0, 0]} cursor="pointer" isAnimationActive={false} onClick={(d) => drillBar((d as unknown as { bucket: string }).bucket, "expense")} />
                  </BarChart>
                </ResponsiveContainer>
              </div>
            )}
          </Card>

          <Card className="lg:col-span-3">
            <CardTitle action={<Link href="/budgets" className={cardLinkCls}>Manage</Link>}>
              Budgets · {fmtDate(range.to, { month: "long" })}
            </CardTitle>
            {data.budgets.length === 0 ? (
              <Empty title="No budgets yet" hint="Set a monthly limit to track progress." action={<Link href="/budgets" className={cardLinkCls}>Create a budget</Link>} />
            ) : (
              <ul className="space-y-4">
                {data.budgets.slice(0, 5).map((b) => {
                  const name = b.category_name ?? "Overall";
                  const avail = b.amount_minor + b.carried_minor;
                  const left = avail - b.spent_minor;
                  return (
                    <li key={b.id}>
                      <Link href={txnsHref({ kind: "expense", category_id: b.category_id, from: b.period_start, to: b.period_end })} className="-mx-2 -my-1 block rounded-lg px-2 py-1 hover:bg-surface-2">
                      <div className="mb-1 flex justify-between text-sm">
                        <span className="font-medium">{name}</span>
                        <span className="tabular text-muted">
                          <Money minor={b.spent_minor} /> / <Money minor={avail} />
                        </span>
                      </div>
                      <Progress value={b.spent_minor} max={avail} label={`${name} budget used`} />
                      <p className={`mt-1 text-xs ${left < 0 ? "text-expense" : "text-muted"}`}>
                        {left < 0 ? <>Over by <Money minor={-left} /></> : <><Money minor={left} /> left</>}
                      </p>
                      </Link>
                    </li>
                  );
                })}
              </ul>
            )}
          </Card>

          <Card className="lg:col-span-3">
            <CardTitle action={<Link href="/transactions" className={cardLinkCls}>See all</Link>}>Recent transactions</CardTitle>
            {data.recent.length === 0 ? (
              <Empty title="No transactions yet" hint="Your latest entries show up here." action={<Button variant="soft" onClick={openAdd}>Add a transaction</Button>} />
            ) : (
              <ul>{data.recent.map((t) => <TxnRow key={t.id} t={t} onClick={() => setEditing(t)} />)}</ul>
            )}
          </Card>

          <Card className="lg:col-span-6">
            <CardTitle action={<Link href="/subscriptions" className={cardLinkCls}>View</Link>}>Subscriptions</CardTitle>
            <p className="text-sm text-muted">
              You spend <span className="font-semibold text-fg"><Money minor={data.subscription_monthly_minor} /></span> per month on subscriptions.
            </p>
          </Card>
        </div>
      )}
      <TxnEditModal txn={editing} onClose={() => setEditing(null)} />
    </>
  );
}
