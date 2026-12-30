"use client";
import { useState } from "react";
import { Area, AreaChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { api, errMsg, type CurrenciesResp, type Holding, type HoldingValue, type NetWorth, type Tracking } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, formatMoney, minorDigits, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { DateField } from "@/components/date-field";
import { AmountInput, Button, Card, CardTitle, ConfirmModal, Empty, ErrorNote, Field, Input, Modal, Money, PageHeader, Select, Figure } from "@/components/ui";
import { ListSkeleton, StatsSkeleton } from "@/components/skeletons";

const CLASS_LABEL: Record<string, string> = {
  bank: "Bank accounts", cash: "Cash", wallet: "Wallets", savings: "Savings", credit_card: "Credit cards",
  property: "Property", vehicle: "Vehicles", gold: "Gold", fixed_deposit: "Fixed deposits",
  retirement: "Retirement funds", investment: "Investments", loan: "Loans", other: "Other",
};
const label = (c: string) => (c.endsWith("_debt") ? `${CLASS_LABEL[c.slice(0, -5)] ?? c} (owed)` : (CLASS_LABEL[c] ?? c));
const HOLDING_CLASSES = ["property", "vehicle", "gold", "fixed_deposit", "retirement", "investment", "loan", "other"];

function HoldingForm({ holding, onSaved }: { holding?: Holding; onSaved: () => void }) {
  const { profile } = useSession();
  const { data: cur } = useApi<CurrenciesResp>("/fx/currencies");
  const [name, setName] = useState(holding?.name ?? "");
  const [cls, setCls] = useState(holding?.class ?? "property");
  const [currency, setCurrency] = useState(holding?.currency ?? profile.base_currency);
  const [value, setValue] = useState(holding?.value_minor != null ? minorToInput(holding.value_minor, holding.currency) : "");
  const [asOf, setAsOf] = useState(todayStr());
  const { data: history } = useApi<HoldingValue[]>(holding ? `/holdings/${holding.id}/values` : null);
  const { bump } = useSession();
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const liability = holding && cls === holding.class ? holding.is_liability : cls === "loan";

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(value, currency);
    if (minor === null || minor < 0) return setError("That doesn’t look like an amount. Use digits and one decimal point, for example 250000.00.");
    setBusy(true);
    try {
      if (holding && (name.trim() !== holding.name || cls !== holding.class || currency !== holding.currency)) {
        await api(`/holdings/${holding.id}`, { method: "PATCH", body: { name, is_liability: liability, class: cls, currency } });
      }
      // Renaming it isn’t a new valuation.
      if (holding && minor === holding.value_minor && (asOf === todayStr() || asOf === holding.value_as_of)) return onSaved();
      if (holding) await api(`/holdings/${holding.id}/values`, { method: "POST", body: { value_minor: minor, as_of: asOf } });
      else await api("/holdings", { method: "POST", body: { name, class: cls, currency, value_minor: minor, as_of: asOf } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save that. Try again."));
    } finally {
      setBusy(false);
    }
  }

  async function removeValue(day: string) {
    try {
      await api(`/holdings/${holding!.id}/values/${day}`, { method: "DELETE" });
      setError(null);
      bump();
    } catch (err) {
      setError(errMsg(err, "Couldn’t remove that value. Try again."));
    }
  }

  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      <Field label="Name"><Input required data-missing="Give it a name you will recognise, such as “Flat in Pune” or “HDFC FD”." maxLength={80} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field label="Type"><Select value={cls} onChange={(e) => setCls(e.target.value)}>{HOLDING_CLASSES.map((c) => <option key={c} value={c}>{CLASS_LABEL[c]}</option>)}</Select></Field>
        <Field label="Currency"><Select value={currency} onChange={(e) => setCurrency(e.target.value)}>{(cur?.items ?? [{ code: currency }]).map((c) => <option key={c.code} value={c.code}>{c.code}</option>)}</Select></Field>
      </div>
      <Field label={liability ? "Amount still owed" : "Current value"} hint={liability ? "Counted against your net worth." : undefined}>
        <AmountInput currency={currency} required data-missing="Enter a value, even a rough one. You can refine it later." value={value} onChange={(e) => setValue(e.target.value)} placeholder="0.00" />
      </Field>
      <Field label="As of"><DateField required data-missing="Choose the date this value is accurate for." value={asOf} onChange={setAsOf} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">{holding ? "Save changes" : "Add"}</Button>
      {holding && (history?.length ?? 0) > 1 && (
        <div className="border-t border-border pt-3">
          <h3 className="text-sm font-semibold text-muted">Values so far</h3>
          <ul className="divide-y divide-border text-sm">
            {history!.map((h) => (
              <li key={h.as_of} className="flex items-center gap-3 py-1">
                <span className="min-w-0 flex-1 text-muted">{fmtDate(h.as_of, { month: "short", day: "numeric", year: "numeric" })}</span>
                <Money minor={h.value_minor} currency={holding.currency} className="font-medium" />
                <Button type="button" variant="ghost" className="-mr-3" onClick={() => removeValue(h.as_of)} aria-label={`Remove the value of ${fmtDate(h.as_of)}`}>Remove</Button>
              </li>
            ))}
          </ul>
        </div>
      )}
    </form>
  );
}

const KIND_HELP: Record<string, string> = {
  mf: "Indian mutual fund: the scheme code from mfapi.in (for example 119551).",
  crypto: "CoinGecko coin id, for example bitcoin or ethereum.",
  stock: "Ticker as Alpha Vantage lists it, for example IBM or RELIANCE.BSE.",
};

function TrackForm({ holding, current, stockOk, onSaved }: { holding: Holding; current?: Tracking; stockOk: boolean; onSaved: () => void }) {
  const [kind, setKind] = useState<string>(current?.kind ?? "mf");
  const [symbol, setSymbol] = useState(current?.symbol ?? "");
  const [units, setUnits] = useState(current ? String(parseFloat(current.units)) : "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    setBusy(true);
    try {
      await api(`/holdings/${holding.id}/tracking`, { method: "PUT", body: { kind, symbol, units } });
      await api(`/holdings/${holding.id}/refresh-price`, { method: "POST", body: {} });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save that. Try again."));
      setBusy(false);
    }
  }
  async function stop() {
    setBusy(true);
    setError(null);
    try {
      await api(`/holdings/${holding.id}/tracking`, { method: "DELETE" });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t stop tracking. Try again."));
      setBusy(false);
    }
  }
  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      <p className="text-sm text-muted">Let this holding value itself from a market price × your units. Prices are informational and may lag; you can still override the value by hand.</p>
      <Field label="Price source">
        <Select value={kind} onChange={(e) => setKind(e.target.value)}>
          <option value="mf">Mutual fund (India, mfapi.in)</option>
          <option value="crypto">Crypto (CoinGecko)</option>
          {stockOk && <option value="stock">Stock (Alpha Vantage)</option>}
        </Select>
      </Field>
      <Field label="Symbol" hint={KIND_HELP[kind]}><Input required data-missing="Enter the fund code, coin id or ticker to look up." maxLength={40} value={symbol} onChange={(e) => setSymbol(e.target.value)} /></Field>
      <Field label="Units you hold"><Input required inputMode="decimal" data-missing="How many units do you hold? Fractions are fine." value={units} onChange={(e) => setUnits(e.target.value)} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">{busy ? "Fetching price…" : "Save and fetch price"}</Button>
      {current && <Button type="button" variant="ghost" disabled={busy} onClick={stop} className="w-full">Stop tracking</Button>}
    </form>
  );
}

export default function NetWorthPage() {
  const { profile, bump, notify } = useSession();
  const { data, error, loading } = useApi<NetWorth>("/networth");
  const { data: holdings, loading: holdingsLoading, error: holdingsError, optimistic } = useApi<Holding[]>("/holdings");
  const [editing, setEditing] = useState<Holding | "new" | null>(null);
  const [tracking, setTracking] = useState<Holding | null>(null);
  const { data: tracks } = useApi<Tracking[]>("/holdings/tracking");
  const { data: market } = useApi<{ stock: boolean }>("/market/status");
  const [pricing, setPricing] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<Holding | null>(null);
  const trackOf = (id: string) => tracks?.find((t) => t.holding_id === id);
  async function refreshPrices() {
    setPricing("Fetching prices…");
    try {
      const r = await api<{ refreshed: number; failed: number }>("/holdings/refresh-prices", { method: "POST", body: {} });
      setPricing(r.failed ? `${r.refreshed} updated, ${r.failed} couldn’t be fetched.` : `${r.refreshed} price${r.refreshed === 1 ? "" : "s"} updated.`);
    } catch (e) {
      setPricing(errMsg(e, "Couldn’t fetch prices right now. Try again shortly."));
    }
    refresh();
  }

  const refresh = () => bump();
  async function remove(h: Holding) {
    await api(`/holdings/${h.id}`, { method: "DELETE" });
    refresh();
  }
  async function archive(h: Holding) {
    try {
      await optimistic((all) => all.map((x) => (x.id === h.id ? { ...x, archived: !h.archived } : x)), () => api(`/holdings/${h.id}`, { method: "PATCH", body: { archived: !h.archived } }));
    } catch (e) {
      notify(errMsg(e, `Couldn’t ${h.archived ? "restore" : "archive"} ${h.name}. Try again.`));
    }
  }

  const cur = data?.currency ?? profile.base_currency;
  const fmt = (n: number) => formatMoney(n, cur, profile.locale);
  const tick = (n: number) => {
    const v = n / 10 ** minorDigits(cur);
    return Math.abs(v) >= 1e7 ? `${(v / 1e7).toFixed(1)}Cr` : Math.abs(v) >= 1e5 && profile.locale === "en-IN" ? `${(v / 1e5).toFixed(1)}L` : Math.abs(v) >= 1e6 ? `${(v / 1e6).toFixed(1)}M` : Math.abs(v) >= 1e3 ? `${(v / 1e3).toFixed(0)}k` : String(Math.round(v));
  };
  const trend = (data?.trend ?? []).map((t) => ({ label: t.month.slice(2).replace("-", "/"), Net: t.net_minor }));
  const hasTrend = trend.filter((t) => t.Net !== 0).length >= 2;
  const list = holdings ?? [];

  return (
    <>
      <PageHeader title="Net worth" action={<Button onClick={() => setEditing("new")}>+ Asset or loan</Button>} />
      <ErrorNote message={error ?? holdingsError} />
      {loading && !data && <StatsSkeleton n={3} chart rows={3} />}
      {data && (
        <>
          <div className="mb-4 grid grid-cols-1 gap-4 sm:grid-cols-3">
            <Card><p className="text-sm text-muted">Net worth</p><Figure><Money minor={data.net_minor} currency={cur} /></Figure></Card>
            <Card><p className="text-sm text-muted">Assets (what you own)</p><Figure size="md" className="text-income"><Money minor={data.assets_minor} currency={cur} /></Figure></Card>
            <Card><p className="text-sm text-muted">Liabilities (what you owe)</p><Figure size="md" className="text-expense"><Money minor={data.liabilities_minor} currency={cur} /></Figure></Card>
          </div>
          {data.unconverted > 0 && <p className="mb-4 rounded-xl bg-warn/10 px-3 py-2 text-sm text-warn">{data.unconverted} item{data.unconverted > 1 ? "s" : ""} couldn’t be converted to {cur} because no exchange rate is stored yet, so the totals leave them out.</p>}
          <div className="grid grid-cols-1 gap-4 lg:grid-cols-5">
            <Card className="lg:col-span-3">
              <CardTitle>Last 12 months</CardTitle>
              {!hasTrend ? (
                <Empty title="The trend appears as history builds" hint="Account balances are reconstructed from your transactions. Update asset values from time to time and they join the chart." />
              ) : (
                <div className="h-56 min-w-0" role="img" aria-label="Net worth at the end of each of the last 12 months">
                  <ResponsiveContainer width="100%" height="100%">
                    <AreaChart data={trend} accessibilityLayer={false}>
                      <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--border)" />
                      <XAxis dataKey="label" tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} minTickGap={16} />
                      <YAxis tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} width={48} tickFormatter={tick} />
                      <Tooltip formatter={(v) => fmt(Number(v))} contentStyle={{ background: "var(--surface)", border: "1px solid var(--border)", borderRadius: 12, color: "var(--fg)" }} />
                      <Area type="monotone" dataKey="Net" stroke="var(--brand)" fill="var(--brand)" fillOpacity={0.15} strokeWidth={2} isAnimationActive={false} />
                    </AreaChart>
                  </ResponsiveContainer>
                </div>
              )}
              <p className="mt-2 text-xs text-muted">Past months use today’s exchange rates and the latest value you had recorded by then.</p>
            </Card>
            <Card className="lg:col-span-2">
              <CardTitle>Where it sits</CardTitle>
              {data.by_class.length === 0 ? <Empty title="Nothing yet" hint="Add an account or an asset to get started." /> : (
                <ul className="divide-y divide-border text-sm">
                  {data.by_class.map((c) => (
                    <li key={c.class} className="flex justify-between py-2"><span>{label(c.class)}</span><Money minor={c.total_minor} currency={cur} className={c.total_minor < 0 ? "text-expense" : ""} /></li>
                  ))}
                </ul>
              )}
            </Card>
          </div>
          <Card className="mt-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <CardTitle>Assets and loans you value yourself</CardTitle>
              {(tracks?.length ?? 0) > 0 && <Button variant="soft" onClick={refreshPrices}>Refresh prices</Button>}
            </div>
            {pricing && <p role="status" className="mb-2 text-sm text-muted">{pricing}</p>}
            {!holdings ? (holdingsLoading && <ListSkeleton rows={3} />) : list.length === 0 ? (
              <Empty title="Property, gold, deposits, loans…" hint="Things that aren’t an account. Enter a value now and refresh it whenever you like; the history is kept." action={<Button variant="soft" onClick={() => setEditing("new")}>Add one</Button>} />
            ) : (
              <ul className="divide-y divide-border">
                {list.map((h) => (
                  <li key={h.id} className={`flex flex-wrap items-center gap-3 py-3 ${h.archived ? "opacity-60" : ""}`}>
                    <div className="min-w-0 flex-1">
                      <p className="truncate font-medium">{h.name}{h.archived && <span className="ml-2 text-xs text-muted">archived</span>}</p>
                      <p className="text-xs text-muted">{CLASS_LABEL[h.class]}{h.is_liability ? " · owed" : ""} · {h.value_as_of ? `updated ${fmtDate(h.value_as_of, { month: "short", day: "numeric", year: "numeric" })}` : "no value recorded yet"}</p>
                      {trackOf(h.id) && <p className={`text-xs ${trackOf(h.id)?.last_error ? "text-warn" : "text-muted"}`}>{trackOf(h.id)?.last_error ?? `Market price${trackOf(h.id)?.last_price ? ` ${trackOf(h.id)?.last_price} ${trackOf(h.id)?.last_price_currency}` : ""} × ${parseFloat(trackOf(h.id)!.units)} units · informational`}</p>}
                    </div>
                    <div className="text-right">
                      <Money minor={h.value_minor ?? 0} currency={h.currency} className={`font-semibold ${h.is_liability ? "text-expense" : ""}`} />
                      {h.currency !== cur && h.base_value_minor != null && <p className="text-xs text-muted"><Money minor={h.base_value_minor} currency={cur} /></p>}
                    </div>
                    <div className="flex gap-1">
                      <Button variant="ghost" onClick={() => setEditing(h)}>Edit</Button>
                      {!h.is_liability && !h.archived && <Button variant="ghost" onClick={() => setTracking(h)}>{trackOf(h.id) ? "Price" : "Track price"}</Button>}
                      <Button variant="ghost" onClick={() => archive(h)}>{h.archived ? "Restore" : "Archive"}</Button>
                      <Button variant="ghost" onClick={() => setDeleting(h)}>Delete</Button>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </Card>
        </>
      )}
      <ConfirmModal
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title="Delete this holding?"
        message={<>“{deleting?.name}” and its value history will be removed. Net worth will recalculate without it.</>}
        confirmLabel="Delete"
        danger
        onConfirm={() => deleting && remove(deleting)}
      />
      <Modal open={editing !== null} onClose={() => setEditing(null)} title={editing === "new" ? "Add an asset or loan" : `Edit ${editing?.name ?? ""}`}>
        {editing !== null && <HoldingForm key={editing === "new" ? "new" : editing.id} holding={editing === "new" ? undefined : editing} onSaved={() => { setEditing(null); refresh(); }} />}
      </Modal>
      <Modal open={tracking !== null} onClose={() => setTracking(null)} title={tracking ? `Track price of ${tracking.name}` : ""}>
        {tracking && <TrackForm holding={tracking} current={trackOf(tracking.id)} stockOk={market?.stock ?? false} onSaved={() => { setTracking(null); refresh(); }} />}
      </Modal>
    </>
  );
}
