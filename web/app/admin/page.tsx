"use client";
import { useApi } from "@/lib/hooks";
import { Card, CardTitle, ErrorNote, PageHeader } from "@/components/ui";
import { StatsSkeleton } from "@/components/skeletons";

interface Overview {
  users_total: number; users_active_30d: number; users_new_7d: number; admins: number; disabled: number;
  accounts: number; transactions: number; db_ok: boolean; db_size_bytes: number; uptime_seconds: number;
  version: string; email_enabled: boolean; providers: string[]; failed_logins_24h: number; jobs_late: number; jobs_failed_24h: number; last_fx_update: string | null;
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
          <li className="flex justify-between py-2"><span>Sign-in providers</span><span className="text-right text-muted">{d.providers.length ? d.providers.join(", ") : "None"}</span></li>
          <li className="flex justify-between py-2"><span>Exchange rates</span><span className="text-muted">{d.last_fx_update ?? "Never updated"}</span></li>
        </ul>
      </Card>
    </>
  );
}
