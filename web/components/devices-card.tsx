"use client";
import { useState } from "react";
import { api, errMsg } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { Button, Card, CardTitle, ErrorNote } from "./ui";

interface Device { id: string; device_name: string | null; signed_in_at: string; last_used_at: string | null }

/** Settings > Devices signed in through the mobile/API tokens. Hidden when there are none. */
export function DevicesCard() {
  const devices = useApi<Device[]>("/me/devices");
  const [error, setError] = useState<string | null>(null);
  async function signOut(id: string) {
    setError(null);
    try { await api(`/me/devices/${id}`, { method: "DELETE" }); devices.reload(); }
    catch (e) { setError(errMsg(e, "Couldn’t sign that device out. Try again.")); }
  }
  if (!devices.data || devices.data.length === 0) return null;
  return (
    <Card>
      <CardTitle>Signed-in devices</CardTitle>
      <ErrorNote message={error} />
      <ul className="divide-y divide-border text-sm">
        {devices.data.map((d) => (
          <li key={d.id} className="flex min-h-14 items-center justify-between gap-3 py-2">
            <span className="min-w-0">
              <span className="block truncate font-medium">{d.device_name ?? "Unnamed device"}</span>
              <span className="text-xs text-muted">Signed in {new Date(d.signed_in_at).toLocaleDateString()}{d.last_used_at ? ` · last used ${new Date(d.last_used_at).toLocaleDateString()}` : ""}</span>
            </span>
            <Button variant="soft" onClick={() => signOut(d.id)}>Sign out</Button>
          </li>
        ))}
      </ul>
    </Card>
  );
}
