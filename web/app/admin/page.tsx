"use client";
import { useState } from "react";
import { useApi } from "@/lib/hooks";
import { Card, CardTitle, ErrorNote, PageHeader } from "@/components/ui";
import { StatsSkeleton } from "@/components/skeletons";

interface Overview {
  users_total: number; users_active_30d: number; users_new_7d: number; admins: number; disabled: number;
  accounts: number; transactions: number; db_ok: boolean; db_size_bytes: number; uptime_seconds: number;
  version: string; email_enabled: boolean; providers: string[]; failed_logins_24h: number; jobs_late: number; jobs_failed_24h: number; last_fx_update: string | null;
  last_backup: { finished_at: string; ok: boolean; size_bytes: number | null; detail: string | null } | null;
  last_good_backup_at: string | null;
}

interface Speed {
  requests: number; errors: number; p50_ms: number | null; p95_ms: number | null; p99_ms: number | null; alert_ms: number;
  slowest: { route: string; requests: number; errors: number; p95_ms: number | null }[];
}

function Stat({ label, value, hint }: { label: string; value: React.ReactNode; hint?: string }) {
  return (
    <Card>
      <p className="text-xs text-muted">{label}</p>
      <p className="mt-1 text-2xl font-bold tabular">{value}</p>
      {hint && <p className="mt-1 text-xs text-muted">{hint}</p>}
    </Card>
  );
}

function uptime(s: number) {
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`;
}

/** Emails, recurring entries and the like: done away from requests, and tried again when they fail. */
function jobs(d: Overview) {
  const parts = [d.jobs_failed_24h && `${d.jobs_failed_24h} failed in 24h`, d.jobs_late && `${d.jobs_late} being retried or late`].filter(Boolean);
  return parts.length ? parts.join(", ") : "On time";
}

const ms = (n: number | null) => (n == null ? "—" : n < 1000 ? `${n} ms` : `${(n / 1000).toFixed(1)} s`);

/** p95 rather than the average, which hides the slow ones. */
function SpeedCard() {
  const day = useApi<Speed>("/admin/latency");
  const week = useApi<Speed>("/admin/latency?hours=168");
  const d = day.data;
  if (day.error) return <ErrorNote message={day.error} />;
  if (!d) return null;
  return (
    <Card className="mt-4">
      <CardTitle>Speed, last 24 hours</CardTitle>
      {d.requests === 0 ? <p className="py-2 text-sm text-muted">No requests counted yet. The first figures appear within a minute.</p> : (
        <>
          <ul className="divide-y divide-border text-sm">
            <li className="flex justify-between gap-4 py-2">
              <span>95% of requests within</span>
              <span className="text-right">
                <span className={`tabular ${(d.p95_ms ?? 0) > d.alert_ms ? "text-expense" : "text-income"}`}>{ms(d.p95_ms)}</span>
                {week.data && <span className="block text-xs text-muted">{ms(week.data.p95_ms)} over 7 days</span>}
              </span>
            </li>
            <li className="flex justify-between gap-4 py-2"><span>Half within</span><span className="tabular text-muted">{ms(d.p50_ms)}</span></li>
            <li className="flex justify-between gap-4 py-2"><span>99% within</span><span className="tabular text-muted">{ms(d.p99_ms)}</span></li>
            <li className="flex justify-between gap-4 py-2"><span>Failed on the server</span><span className={`tabular ${d.errors ? "text-expense" : "text-muted"}`}>{d.errors.toLocaleString()} of {d.requests.toLocaleString()}</span></li>
          </ul>
          <h3 className="mt-4 text-xs text-muted">Slowest (95% within)</h3>
          <ul className="divide-y divide-border text-sm">
            {d.slowest.slice(0, 5).map((r) => (
              <li key={r.route} className="flex justify-between gap-4 py-2">
                <span className="min-w-0 break-words">{r.route.replace("/api/v1", "")}<span className="block text-xs text-muted">{r.requests.toLocaleString()} {r.requests === 1 ? "request" : "requests"}{r.errors ? `, ${r.errors.toLocaleString()} failed` : ""}</span></span>
                <span className="shrink-0 tabular text-muted">{ms(r.p95_ms)}</span>
              </li>
            ))}
          </ul>
        </>
      )}
    </Card>
  );
}

function Backup({ d }: { d: Overview }) {
  const b = d.last_backup;
  const when = (t: string) => new Date(t).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  // Daily, with a bit of room for a slow one.
  const [now] = useState(() => Date.now());
  const late = !!d.last_good_backup_at && now - new Date(d.last_good_backup_at).getTime() > 26 * 3600_000;
  return (
    <li className="flex justify-between gap-4 py-2">
      <span className="shrink-0">Last backup</span>
      {!b ? <span className="text-right text-muted">Not set up</span> : (
        <span className="min-w-0 text-right">
          <span className={!b.ok || late ? "text-expense" : "text-income"}>{b.ok ? when(b.finished_at) : `Failed ${when(b.finished_at)}`}</span>
          <span className="block break-words text-xs text-muted">
            {b.ok ? `Restored and checked${b.size_bytes ? `, ${(b.size_bytes / 1048576).toFixed(1)} MB` : ""}` : b.detail}
          </span>
          {!b.ok && <span className="block text-xs text-muted">{d.last_good_backup_at ? `Last good one: ${when(d.last_good_backup_at)}` : "No good one yet"}</span>}
        </span>
      )}
    </li>
  );
}

export default function AdminOverview() {
  const o = useApi<Overview>("/admin/overview");
  if (o.error) return <ErrorNote message={o.error} />;
  if (!o.data) return <StatsSkeleton n={3} rows={4} />;
  const d = o.data;
  return (
    <>
      <PageHeader title="Overview" />
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <Stat label="People" value={d.users_total} hint={`${d.users_new_7d} new this week`} />
        <Stat label="Active, last 30 days" value={d.users_active_30d} />
        <Stat label="Administrators" value={d.admins} hint={d.disabled ? `${d.disabled} turned off` : undefined} />
        <Stat label="Failed sign-ins, 24h" value={d.failed_logins_24h} />
        <Stat label="Accounts" value={d.accounts.toLocaleString()} />
        <Stat label="Transactions" value={d.transactions.toLocaleString()} />
        <Stat label="Database size" value={`${(d.db_size_bytes / 1048576).toFixed(1)} MB`} />
        <Stat label="Running for" value={uptime(d.uptime_seconds)} hint={`Version ${d.version}`} />
      </div>
      <Card className="mt-4">
        <CardTitle>Health</CardTitle>
        <ul className="divide-y divide-border text-sm">
          <li className="flex justify-between py-2"><span>Database</span><span className={d.db_ok ? "text-income" : "text-expense"}>{d.db_ok ? "Connected" : "Unreachable"}</span></li>
          <li className="flex justify-between py-2"><span>Email (SMTP)</span><span className={d.email_enabled ? "text-income" : "text-muted"}>{d.email_enabled ? "On" : "Off"}</span></li>
          <li className="flex justify-between gap-4 py-2"><span>Background jobs</span><span className={d.jobs_failed_24h ? "text-right text-expense" : d.jobs_late ? "text-right text-muted" : "text-income"}>{jobs(d)}</span></li>
          <Backup d={d} />
          <li className="flex justify-between py-2"><span>Sign-in providers</span><span className="text-right text-muted">{d.providers.length ? d.providers.join(", ") : "None"}</span></li>
          <li className="flex justify-between py-2"><span>Exchange rates</span><span className="text-muted">{d.last_fx_update ?? "Never updated"}</span></li>
        </ul>
      </Card>
      <SpeedCard />
    </>
  );
}
