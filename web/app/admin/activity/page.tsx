"use client";
import { useState } from "react";
import { useApi } from "@/lib/hooks";
import { Card, ErrorNote, PageHeader, Segmented, Empty } from "@/components/ui";
import { CardListSkeleton } from "@/components/skeletons";

interface Ev { id: number; email: string | null; event: string; ip: string | null; created_at: string }

const LABELS: Record<string, string> = {
  login: "Signed in", register: "Registered", login_failed: "Wrong password", login_failed_unknown: "Unknown email tried to sign in",
  login_locked: "Blocked by lockout", login_2fa_failed: "Wrong two-factor code", password_changed: "Changed password",
  password_reset_requested: "Asked for a password reset", password_reset: "Reset password", "2fa_enabled": "Turned on two-factor",
  "2fa_disabled": "Turned off two-factor", "2fa_disable_failed": "Failed to turn off two-factor",
};
const label = (e: string) => (e.startsWith("admin:") ? `Admin: ${e.slice(6).replace(/_/g, " ")}` : (LABELS[e] ?? e.replace(/_/g, " ")));

export default function Activity() {
  const [kind, setKind] = useState<"all" | "admin" | "failed">("all");
  const ev = useApi<Ev[]>(`/admin/audit?limit=100${kind === "all" ? "" : `&kind=${kind}`}`);
  return (
    <>
      <PageHeader title="Activity" />
      <div className="mb-3">
        <Segmented label="Filter" value={kind} onChange={setKind} options={[{ value: "all", label: "Everything" }, { value: "admin", label: "Admin actions" }, { value: "failed", label: "Failures" }]} />
      </div>
      {ev.error && <ErrorNote message={ev.error} />}
      {!ev.data ? <CardListSkeleton rows={8} /> : (
        <Card className="!p-2">
          {ev.data.length === 0 ? <Empty title="Nothing here yet" hint="Sign-ins and changes to accounts are listed as they happen." /> : (
            <ul className="divide-y divide-border text-sm">
              {ev.data.map((e) => (
                <li key={e.id} className="flex flex-col gap-0.5 px-3 py-2.5 sm:flex-row sm:items-center sm:justify-between">
                  <span><span className="font-medium">{label(e.event)}</span> <span className="text-muted">{e.email ?? ""}</span></span>
                  <span className="text-xs text-muted">{new Date(e.created_at).toLocaleString()}{e.ip ? ` · ${e.ip}` : ""}</span>
                </li>
              ))}
            </ul>
          )}
        </Card>
      )}
    </>
  );
}
