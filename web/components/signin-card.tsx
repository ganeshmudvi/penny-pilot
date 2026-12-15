"use client";
import { useSearchParams } from "next/navigation";
import { useState } from "react";
import { api, type AuthProvider, type LinkedIdentity } from "@/lib/api";
import { authErrorMessage } from "@/lib/auth-errors";
import { fmtDate } from "@/lib/format";
import { useApi } from "@/lib/hooks";
import { useSession } from "./session";
import { PasswordForm } from "./password-form";
import { Button, Card, CardTitle, ErrorNote, Modal } from "./ui";

/** Settings > Sign-in methods: password plus linked external providers. */
export function SignInCard() {
  const { profile, setProfile } = useSession();
  const params = useSearchParams();
  const providers = useApi<AuthProvider[]>("/auth/providers");
  const identities = useApi<LinkedIdentity[]>("/me/identities");
  const [pwOpen, setPwOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const linkedId = params.get("linked");
  const linkError = authErrorMessage(params.get("link_error"));
  const linkedProviders = new Set((identities.data ?? []).map((i) => i.provider));
  const unlinked = (providers.data ?? []).filter((p) => !linkedProviders.has(p.id));

  async function unlink(i: LinkedIdentity) {
    setError(null);
    try {
      await api(`/me/identities/${i.id}`, { method: "DELETE" });
      identities.reload();
      setNotice(`${i.provider_name} was unlinked. You can no longer sign in with it.`);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not unlink");
    }
  }

  return (
    <Card>
      <CardTitle>Sign-in methods</CardTitle>
      <ul className="divide-y divide-border">
        <li className="flex min-h-14 items-center justify-between gap-3 py-2">
          <span>
            <span className="block text-sm font-medium">Password</span>
            <span className="text-xs text-muted">{profile.has_password ? "Set. Changing it signs out your other devices." : "Not set. You sign in through a provider only."}</span>
          </span>
          <Button variant="soft" onClick={() => setPwOpen(true)}>{profile.has_password ? "Change…" : "Set password…"}</Button>
        </li>
        {(identities.data ?? []).map((i) => (
          <li key={i.id} className="flex min-h-14 items-center justify-between gap-3 py-2">
            <span className="min-w-0">
              <span className="block text-sm font-medium">{i.provider_name}</span>
              <span className="block truncate text-xs text-muted">{i.email ?? "Linked"} · since {fmtDate(i.created_at.slice(0, 10), { month: "short", day: "numeric", year: "numeric" })}</span>
            </span>
            <Button variant="ghost" onClick={() => unlink(i)}>Unlink</Button>
          </li>
        ))}
        {unlinked.map((p) => (
          <li key={p.id} className="flex min-h-14 items-center justify-between gap-3 py-2">
            <span>
              <span className="block text-sm font-medium">{p.name}</span>
              <span className="text-xs text-muted">Not linked</span>
            </span>
            <a href={`/api/v1/auth/oauth/${p.id}/start?link=1`} className="inline-flex min-h-11 items-center rounded-xl bg-surface-2 sm:min-h-10 px-4 text-sm font-medium hover:opacity-90">Link</a>
          </li>
        ))}
      </ul>
      {linkedId && !linkError && <p role="status" className="mt-2 text-sm text-income">Linked. You can now sign in with it.</p>}
      {notice && <p role="status" className="mt-2 text-sm text-muted">{notice}</p>}
      <div className="mt-2"><ErrorNote message={error ?? linkError} /></div>

      <Modal open={pwOpen} onClose={() => setPwOpen(false)} title={profile.has_password ? "Change password" : "Set a password"}>
        {pwOpen && (
          <PasswordForm
            profile={profile}
            onDone={(p) => { setProfile(p); setPwOpen(false); setNotice("Password saved."); }}
          />
        )}
      </Modal>
    </Card>
  );
}
