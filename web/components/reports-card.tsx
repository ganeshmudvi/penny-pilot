"use client";
import { useState } from "react";
import { Bar, BarChart, CartesianGrid, Cell, Line, LineChart, Pie, PieChart, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { api, downloadReport, errMsg, type Account, type Category, type ReportResult, type ReportSpec, type SavedReport } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { compactNumber, PALETTE } from "@/lib/chart";
import { fmtDate, formatMoney, minorDigits } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "./session";
import { DateField } from "./date-field";
import { Button, Card, CardTitle, ConfirmModal, ErrorNote, Field, Input, Select } from "./ui";

const DIM = { category: "Category", account: "Account", tag: "Tag", payee: "Payee", month: "Month" } as const;
const RANGE = { "30d": "Last 30 days", "90d": "Last 90 days", this_month: "This month", last_month: "Last month", ytd: "Year to date", "12m": "Last 12 months", custom: "Custom dates" } as const;

/** Build a report, chart it, save it, export it, or have it emailed. */
export function ReportsCard() {
  const { profile } = useSession();
  const { data: accounts } = useApi<Account[]>("/accounts");
  const { data: cats } = useApi<Category[]>("/categories");
  const saved = useApi<SavedReport[]>("/reports/saved");
  const [spec, setSpec] = useState<ReportSpec>({ dimension: "category", kind: "expense", range: "30d", chart: "bar" });
  const [result, setResult] = useState<ReportResult | null>(null);
  const [name, setName] = useState("");
  const [schedule, setSchedule] = useState<"none" | "weekly" | "monthly">("none");
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [openId, setOpenId] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<SavedReport | null>(null);
  const set = (p: Partial<ReportSpec>) => { setSpec({ ...spec, ...p }); setNote(null); };
  const clean = (): ReportSpec => ({ ...spec, from: spec.range === "custom" ? spec.from : null, to: spec.range === "custom" ? spec.to : null, payee: spec.payee?.trim() || null });

  /** Custom ranges need both dates, in order. Returns a message when they don't. */
  function rangeProblem(): string | null {
    if (spec.range !== "custom") return null;
    if (!spec.from || !spec.to) return "Pick both a start and an end date for a custom range.";
    if (spec.from > spec.to) return "That range ends before it starts. Swap the dates and try again.";
    return null;
  }

  async function run() {
    const bad = rangeProblem();
    if (bad) return setError(bad);
    setBusy(true); setError(null); setNote(null);
    try { setResult(await api<ReportResult>("/reports/custom/run", { method: "POST", body: { spec: clean() } })); }
    catch (e) { setError(errMsg(e, "Couldn’t run that report. Try again.")); }
    finally { setBusy(false); }
  }
  async function exportAs(f: "csv" | "xlsx" | "pdf") {
    const bad = rangeProblem();
    if (bad) return setError(bad);
    setError(null);
    try { await downloadReport(clean(), f, name || `${spec.kind} by ${spec.dimension}`); }
    catch (e) { setError(errMsg(e, "Couldn’t prepare that export. Try again.")); }
  }
  async function save(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const bad = rangeProblem();
    if (bad) return setError(bad);
    try {
      const existing = saved.data?.find((r) => r.id === openId);
      await api(existing ? `/reports/saved/${existing.id}` : "/reports/saved", { method: existing ? "PUT" : "POST", body: { name, spec: clean(), schedule } });
      setName(""); setOpenId(null); setSchedule("none"); setNote(schedule === "none" ? "Saved." : `Saved. It will be emailed ${schedule}.`);
      saved.reload();
    } catch (err) { setError(errMsg(err, "Couldn’t save that report. Try again.")); }
  }
  async function del(r: SavedReport) {
    await api(`/reports/saved/${r.id}`, { method: "DELETE" });
    saved.reload();
  }
  async function cycle(r: SavedReport) {
    const next = r.schedule === "none" ? "weekly" : r.schedule === "weekly" ? "monthly" : "none";
    setError(null);
    try {
      await api(`/reports/saved/${r.id}`, { method: "PUT", body: { name: r.name, spec: r.spec, schedule: next } });
      saved.reload();
    } catch (e) {
      setError(errMsg(e, "Couldn’t change the email schedule. Try again."));
    }
  }

  const cur = result?.currency ?? profile.base_currency;
  const data = (result?.rows ?? []).map((r) => ({ name: r.label, value: r.total_minor / 10 ** minorDigits(cur) }));
  // A pie can only show amounts above zero; categories where refunds outweigh spending stay in the table.
  const slices = data.filter((d) => d.value > 0).slice(0, 8);
  const tip = (v: unknown) => formatMoney(Math.round(Number(v) * 10 ** minorDigits(cur)), cur, profile.locale);
  const tipStyle = { background: "var(--surface)", border: "1px solid var(--border)", borderRadius: 12, color: "var(--fg)" };

  return (
    <Card className="mt-4">
      <CardTitle>Custom reports</CardTitle>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
        <Field label="Group by"><Select value={spec.dimension} onChange={(e) => set({ dimension: e.target.value as ReportSpec["dimension"], chart: e.target.value === "month" ? "line" : spec.chart === "line" ? "bar" : spec.chart })}>{Object.entries(DIM).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</Select></Field>
        <Field label="Money"><Select value={spec.kind} onChange={(e) => set({ kind: e.target.value as ReportSpec["kind"] })}><option value="expense">Spending</option><option value="income">Income</option></Select></Field>
        <Field label="Period"><Select value={spec.range} onChange={(e) => set({ range: e.target.value as ReportSpec["range"] })}>{Object.entries(RANGE).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</Select></Field>
        {spec.range === "custom" && <>
          <Field label="From"><DateField value={spec.from ?? ""} onChange={(v) => set({ from: v })} placeholder="Start date" /></Field>
          <Field label="To"><DateField value={spec.to ?? ""} onChange={(v) => set({ to: v })} placeholder="End date" /></Field>
        </>}
        <Field label="Account"><Select value={spec.account_id ?? ""} onChange={(e) => set({ account_id: e.target.value || null })}><option value="">All accounts</option>{(accounts ?? []).map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</Select></Field>
        <Field label="Category"><Select value={spec.category_id ?? ""} onChange={(e) => set({ category_id: e.target.value || null })}><option value="">All categories</option>{(cats ?? []).filter((c) => c.kind === spec.kind).map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}</Select></Field>
        <Field label="Payee contains"><Input maxLength={60} value={spec.payee ?? ""} onChange={(e) => set({ payee: e.target.value })} placeholder="Any" /></Field>
        <Field label="Chart"><Select value={spec.chart ?? "bar"} onChange={(e) => set({ chart: e.target.value as ReportSpec["chart"] })}><option value="bar">Bars</option><option value="pie">Pie</option><option value="line">Line</option></Select></Field>
      </div>
      <div className="mt-3 flex flex-wrap gap-2">
        <Button onClick={run} disabled={busy}>{busy ? "Running…" : "Run report"}</Button>
        {result && (["csv", "xlsx", "pdf"] as const).map((f) => <Button key={f} variant="soft" onClick={() => exportAs(f)}>{f === "xlsx" ? "Excel" : f.toUpperCase()}</Button>)}
      </div>
      <ErrorNote message={error} />
      {note && <p role="status" className="mt-2 text-sm text-income">{note}</p>}
      {result && (result.rows.length === 0 ? <p className="mt-4 text-sm text-muted">Nothing matches those filters in this period.</p> : (
        <div className="mt-4">
          <p className="text-sm text-muted">{fmtDate(result.from, { day: "numeric", month: "short", year: "numeric" })} to {fmtDate(result.to, { day: "numeric", month: "short", year: "numeric" })} · total <span className="font-semibold text-fg">{formatMoney(result.total_minor, cur, profile.locale)}</span></p>
          <div className="mt-2 h-64 min-w-0" role="img" aria-label="Report chart">
            <ResponsiveContainer width="100%" height="100%">
              {spec.chart === "pie" ? (
                <PieChart><Pie data={slices} dataKey="value" nameKey="name" outerRadius="80%" isAnimationActive={false}>{slices.map((_, i) => <Cell key={i} fill={PALETTE[i % PALETTE.length]} />)}</Pie><Tooltip formatter={tip} contentStyle={tipStyle} /></PieChart>
              ) : spec.chart === "line" ? (
                <LineChart data={data}><CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--border)" /><XAxis dataKey="name" tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} minTickGap={16} /><YAxis tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} width={48} tickFormatter={(v: number) => compactNumber(v, profile.locale)} /><Tooltip formatter={tip} contentStyle={tipStyle} /><Line type="monotone" dataKey="value" stroke="var(--brand)" strokeWidth={2.5} isAnimationActive={false} /></LineChart>
              ) : (
                <BarChart data={data.slice(0, 12)}><CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--border)" /><XAxis dataKey="name" tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} interval={0} {...(data.length > 3 ? { angle: -40, textAnchor: "end" as const, height: 64 } : {})} tickFormatter={(v: string) => (v.length > 11 ? `${v.slice(0, 10)}…` : v)} /><YAxis tick={{ fontSize: 11, fill: "var(--muted)" }} tickLine={false} axisLine={false} width={48} tickFormatter={(v: number) => compactNumber(v, profile.locale)} /><Tooltip formatter={tip} contentStyle={tipStyle} /><Bar dataKey="value" fill="var(--brand)" radius={[6, 6, 0, 0]} isAnimationActive={false} /></BarChart>
              )}
            </ResponsiveContainer>
          </div>
          <table className="mt-3 w-full text-sm"><tbody className="divide-y divide-border">{result.rows.map((r) => <tr key={r.label}><td className="py-2">{r.label}</td><td className="py-2 text-right text-muted">{r.count}</td><td className="py-2 text-right font-medium">{formatMoney(r.total_minor, cur, profile.locale)}</td></tr>)}</tbody></table>
          {spec.dimension === "tag" && <p className="mt-2 text-xs text-muted">A transaction with several tags counts under each of them.</p>}
        </div>
      ))}
      <form onSubmit={save} noValidate className="mt-4 grid grid-cols-1 gap-3 border-t border-border pt-4 sm:grid-cols-6">
        <div className="sm:col-span-3"><Field label={openId ? "Report name" : "Save this report as"}><Input required data-missing="Name the report so you can find it again." maxLength={80} value={name} onChange={(e) => setName(e.target.value)} /></Field></div>
        <div className="sm:col-span-2"><Field label="Email me a copy"><Select value={schedule} onChange={(e) => setSchedule(e.target.value as typeof schedule)}><option value="none">Never</option><option value="weekly">Every week</option><option value="monthly">Every month</option></Select></Field></div>
        <div className="flex items-end"><Button type="submit" variant="soft" className="w-full">{openId ? "Update" : "Save"}</Button></div>
        {openId && <p className="text-xs text-muted sm:col-span-6">You’re changing a saved report. <button type="button" className="min-h-11 font-medium text-brand sm:min-h-8" onClick={() => { setOpenId(null); }}>Save as a new one instead</button></p>}
      </form>
      {(saved.data?.length ?? 0) > 0 && (
        <ul className="mt-3 divide-y divide-border text-sm">
          {saved.data!.map((r) => (
            <li key={r.id} className="flex flex-wrap items-center gap-2 py-2">
              <span className="min-w-0 grow basis-full font-medium [overflow-wrap:anywhere] sm:basis-0">{r.name}<span className="ml-2 text-xs font-normal text-muted">{DIM[r.spec.dimension]} · {RANGE[r.spec.range]}</span></span>
              <Button variant="ghost" onClick={() => { setSpec(r.spec); setName(r.name); setSchedule(r.schedule); setOpenId(r.id); setNote(null); setResult(null); }}>Open</Button>
              <Button variant="ghost" onClick={() => cycle(r)} title="Change how often it is emailed">Email: {r.schedule === "none" ? "off" : r.schedule}</Button>
              <Button variant="ghost" onClick={() => setDeleting(r)}>Delete</Button>
            </li>
          ))}
        </ul>
      )}
      <ConfirmModal
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title="Delete this saved report?"
        message={<>“{deleting?.name}” will be removed, along with any email schedule it had.</>}
        confirmLabel="Delete report"
        danger
        onConfirm={() => deleting && del(deleting)}
      />
    </Card>
  );
}
