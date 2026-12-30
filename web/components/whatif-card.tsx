"use client";
import { useState } from "react";
import { api, type Forecast, type WhatIfResult } from "@/lib/api";
import { fmtDate, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "./session";
import { DateField } from "./date-field";
import { AmountInput, Button, Card, CardTitle, ErrorNote, Field, Input, Money, Select } from "./ui";

interface OneOff { date: string; amount_minor: number; label: string }

/** Try a change on paper and see how the forecast moves. Nothing is saved. */
export function WhatIfCard({ forecast, days, min }: { forecast: Forecast; days: number; min: number }) {
  const { profile } = useSession();
  const cur = profile.base_currency;
  const rules = Array.from(new Map(forecast.items.filter((i) => i.rule_id).map((i) => [i.rule_id as string, i])).values());
  const [oneOffs, setOneOffs] = useState<OneOff[]>([]);
  const [skips, setSkips] = useState<string[]>([]);
  const [changes, setChanges] = useState<{ rule_id: string; amount_minor: number }[]>([]);
  const [date, setDate] = useState("");
  const [amount, setAmount] = useState("");
  const [dir, setDir] = useState<"out" | "in">("out");
  const [label, setLabel] = useState("");
  const [skipPick, setSkipPick] = useState("");
  const [chgPick, setChgPick] = useState("");
  const [chgAmt, setChgAmt] = useState("");
  const [result, setResult] = useState<WhatIfResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const nameOf = (id: string) => rules.find((r) => r.rule_id === id)?.label ?? "item";

  function addOneOff(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, cur);
    if (minor === null || minor <= 0) return setError("Enter an amount above zero. Use digits and one decimal point.");
    if (date <= todayStr()) return setError("Pick a day from tomorrow onwards. The forecast only looks ahead.");
    setOneOffs([...oneOffs, { date, amount_minor: dir === "out" ? -minor : minor, label }]);
    setAmount(""); setLabel(""); setResult(null);
  }

  async function run() {
    setBusy(true);
    setError(null);
    try {
      setResult(await api<WhatIfResult>("/forecast/what-if", { method: "POST", body: { days, min_balance_minor: min, one_offs: oneOffs, skip: skips.map((rule_id) => ({ rule_id })), change: changes } }));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not run the scenario");
    } finally {
      setBusy(false);
    }
  }

  const count = oneOffs.length + skips.length + changes.length;
  const diff = (n: number) => <Money minor={n} currency={cur} className={n < 0 ? "text-expense" : n > 0 ? "text-income" : ""} />;
  return (
    <Card className="mt-4">
      <CardTitle>What if…?</CardTitle>
      <p className="mb-3 text-sm text-muted">Try a purchase, a windfall, a cancelled bill or a price change and see how the next {days} days move. Nothing here is saved.</p>
      <form onSubmit={addOneOff} noValidate className="grid grid-cols-1 gap-3 sm:grid-cols-6">
        <div className="sm:col-span-2"><Field label="One-off on"><DateField required data-missing="Pick the day it would happen." value={date} onChange={setDate} /></Field></div>
        <div className="sm:col-span-2"><Field label={`Amount (${cur})`}><AmountInput currency={cur} required data-missing="How much would it be?" value={amount} onChange={(e) => setAmount(e.target.value)} placeholder="0.00" /></Field></div>
        <div className="sm:col-span-2"><Field label="Money"><Select value={dir} onChange={(e) => setDir(e.target.value as "in" | "out")}><option value="out">Going out</option><option value="in">Coming in</option></Select></Field></div>
        <div className="sm:col-span-4"><Field label="Label (optional)"><Input maxLength={40} value={label} onChange={(e) => setLabel(e.target.value)} placeholder="New laptop" /></Field></div>
        <div className="flex items-end sm:col-span-2"><Button type="submit" variant="soft" className="w-full">Add one-off</Button></div>
      </form>
      {rules.length > 0 && (
        <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2">
          <div className="flex items-end gap-2">
            <div className="min-w-0 flex-1"><Field label="Skip a scheduled item"><Select value={skipPick} onChange={(e) => setSkipPick(e.target.value)}><option value="">Choose…</option>{rules.map((r) => <option key={r.rule_id} value={r.rule_id!}>{r.label}</option>)}</Select></Field></div>
            <Button variant="soft" disabled={!skipPick || skips.includes(skipPick)} onClick={() => { setSkips([...skips, skipPick]); setSkipPick(""); setResult(null); }}>Skip</Button>
          </div>
          <div className="flex items-end gap-2">
            <div className="min-w-0 flex-1"><Field label="Change an amount"><Select value={chgPick} onChange={(e) => setChgPick(e.target.value)}><option value="">Choose…</option>{rules.map((r) => <option key={r.rule_id} value={r.rule_id!}>{r.label}</option>)}</Select></Field></div>
            <div className="w-28"><Field label="New amount"><AmountInput currency={cur} value={chgAmt} onChange={(e) => setChgAmt(e.target.value)} placeholder="0.00" /></Field></div>
            <Button variant="soft" disabled={!chgPick} onClick={() => {
              const m = parseAmount(chgAmt, cur);
              if (m === null || m <= 0) return setError("Enter the new amount as a number above zero.");
              setError(null); setChanges([...changes.filter((c) => c.rule_id !== chgPick), { rule_id: chgPick, amount_minor: m }]); setChgPick(""); setChgAmt(""); setResult(null);
            }}>Set</Button>
          </div>
        </div>
      )}
      {count > 0 && (
        <ul className="mt-3 flex flex-wrap gap-2 text-sm">
          {oneOffs.map((o, i) => <li key={`o${i}`}><button type="button" onClick={() => { setOneOffs(oneOffs.filter((_, j) => j !== i)); setResult(null); }} className="min-h-11 rounded-full bg-surface-2 px-3" aria-label={`Remove ${o.label || "one-off"}`}>{fmtDate(o.date)} · {o.label || "One-off"} · <Money minor={o.amount_minor} currency={cur} /> ✕</button></li>)}
          {skips.map((id) => <li key={`s${id}`}><button type="button" onClick={() => { setSkips(skips.filter((x) => x !== id)); setResult(null); }} className="min-h-11 rounded-full bg-surface-2 px-3" aria-label={`Stop skipping ${nameOf(id)}`}>Skip {nameOf(id)} ✕</button></li>)}
          {changes.map((c) => <li key={`c${c.rule_id}`}><button type="button" onClick={() => { setChanges(changes.filter((x) => x.rule_id !== c.rule_id)); setResult(null); }} className="min-h-11 rounded-full bg-surface-2 px-3" aria-label={`Undo change to ${nameOf(c.rule_id)}`}>{nameOf(c.rule_id)} → <Money minor={c.amount_minor} currency={cur} /> ✕</button></li>)}
        </ul>
      )}
      <ErrorNote message={error} />
      <div className="mt-3"><Button onClick={run} disabled={busy || count === 0}>{busy ? "Working it out…" : "Show the effect"}</Button></div>
      {result && (
        <div className="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-3" role="status">
          <div className="rounded-xl bg-surface-2 p-3"><p className="text-xs text-muted">Balance in {days} days</p><p className="text-lg font-semibold"><Money minor={result.scenario.series.at(-1)?.expected_minor ?? 0} currency={cur} /></p><p className="text-xs">{diff(result.end_diff_minor)} vs now</p></div>
          <div className="rounded-xl bg-surface-2 p-3"><p className="text-xs text-muted">Lowest point</p><p className="text-lg font-semibold"><Money minor={result.scenario.lowest?.expected_minor ?? 0} currency={cur} /></p><p className="text-xs">{diff(result.lowest_diff_minor)} vs now</p></div>
          <div className="rounded-xl bg-surface-2 p-3"><p className="text-xs text-muted">Left after this week’s bills</p><p className="text-lg font-semibold"><Money minor={result.scenario.safe_to_spend.week_minor} currency={cur} /></p><p className="text-xs">{diff(result.safe_to_spend_diff_minor)} vs now</p></div>
          {result.scenario.first_breach && !result.baseline.first_breach && <p className="text-sm text-expense sm:col-span-3">This would push you below your warning level on {fmtDate(result.scenario.first_breach.date)}.</p>}
          {!result.scenario.first_breach && result.baseline.first_breach && <p className="text-sm text-income sm:col-span-3">This would keep you above your warning level throughout.</p>}
        </div>
      )}
    </Card>
  );
}
