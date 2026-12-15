"use client";
import { useState } from "react";
import { api } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { Button, Card, CardTitle, ErrorNote, PageHeader } from "@/components/ui";

export default function AdminSettings() {
  const admin = useApi<{ signup_enabled: boolean; local_login_enabled: boolean; providers_configured: number; email_enabled: boolean; providers: { id: string; name: string; redirect_uri: string }[] }>("/admin/settings");
  const [adminError, setAdminError] = useState<string | null>(null);
  const [mailBusy, setMailBusy] = useState(false);
  const [mailNote, setMailNote] = useState<string | null>(null);
  async function sendTest() {
    setMailBusy(true);
    setMailNote(null);
    try {
      const r = await api<{ sent_to: string }>("/admin/test-email", { method: "POST", body: {} });
      setMailNote(`Sent to ${r.sent_to}. Check that inbox.`);
    } catch (e) {
      setMailNote(e instanceof Error ? e.message : "Could not send");
    } finally {
      setMailBusy(false);
    }
  }
  async function toggle(key: "signup_enabled" | "local_login_enabled", value: boolean) {
    setAdminError(null);
    try {
      await api("/admin/settings", { method: "PATCH", body: { [key]: value } });
      admin.reload();
    } catch (e) {
      setAdminError(e instanceof Error ? e.message : "Could not save");
    }
  }
  return (
    <>
      <PageHeader title="Settings" />
        <Card>
          <CardTitle>Access and email</CardTitle>
          <ErrorNote message={adminError} />
          {admin.data && (
            <div className="space-y-3 text-sm">
              <label className="flex items-center justify-between gap-3"><span>Allow new people to sign up<span className="block text-xs text-muted">Turn off to make this server invitation-only.</span></span><input type="checkbox" className="size-5" checked={admin.data.signup_enabled} onChange={(e) => toggle("signup_enabled", e.target.checked)} /></label>
              <label className="flex items-center justify-between gap-3"><span>Allow password sign-in<span className="block text-xs text-muted">{admin.data.providers_configured === 0 ? "Needs at least one sign-in provider before it can be turned off." : "Turn off for single sign-on only. Administrators can still use /login?local=1."}</span></span><input type="checkbox" className="size-5" checked={admin.data.local_login_enabled} onChange={(e) => toggle("local_login_enabled", e.target.checked)} /></label>
              <div>
                <p className="font-medium">Email</p>
                <p className="text-xs text-muted">{admin.data.email_enabled ? "Password reset emails are on." : "Off. Fill in the SMTP settings in api/.env and restart the API to turn on password reset emails."}</p>
                {admin.data.email_enabled && (
                  <Button variant="soft" className="mt-2" disabled={mailBusy} onClick={sendTest}>{mailBusy ? "Sending…" : "Send me a test email"}</Button>
                )}
                {mailNote && <p className="mt-1 text-xs text-muted">{mailNote}</p>}
              </div>
              <div>
                <p className="font-medium">Sign-in providers</p>
                {admin.data.providers.length === 0 ? (
                  <p className="text-xs text-muted">None yet. Add them in api/.env (see docs/oauth-setup.md), then restart the API.</p>
                ) : (
                  <ul className="mt-2 space-y-2">
                    {admin.data.providers.map((p) => (
                      <li key={p.id} className="rounded-xl border border-border p-3">
                        <p>{p.name}</p>
                        <p className="text-xs text-muted">Register this redirect URL with the provider:</p>
                        <div className="mt-1 flex items-center gap-2">
                          <code className="min-w-0 flex-1 break-all text-xs">{p.redirect_uri}</code>
                          <Button variant="ghost" onClick={() => navigator.clipboard?.writeText(p.redirect_uri)}>Copy</Button>
                        </div>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </div>
          )}
        </Card>
    </>
  );
}
