"use client";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { useState } from "react";
import { api, downloadFile, errMsg, type Profile } from "@/lib/api";
import { checkForm } from "@/lib/validate";
import { useApi } from "@/lib/hooks";
import { Button, Card, CardTitle, ErrorNote, Field, Input, Modal } from "./ui";
import { useSession } from "./session";

const LINK = "inline-flex min-h-11 items-center justify-center rounded-xl bg-surface-2 px-4 text-sm font-medium hover:bg-border sm:min-h-10";

/** Export everything, delete the account, and (for administrators) the instance switches. */
export function DataCard({ profile }: { profile: Profile }) {
  const router = useRouter();
  const { setProfile } = useSession();
  const cfg = useApi<{ email_enabled?: boolean }>("/auth/config");
  const [verifyNote, setVerifyNote] = useState<string | null>(null);
  async function resendVerify() {
    setVerifyNote(null);
    try {
      await api("/me/verify-email", { method: "POST", body: {} });
      setVerifyNote(`Sent to ${profile.email}. The link works for 48 hours.`);
    } catch (e) {
      setVerifyNote(errMsg(e, "Couldn’t send the email. Try again in a moment."));
    }
  }
  async function setEmailNotes(on: boolean) {
    try {
      setProfile(await api<Profile>("/me", { method: "PATCH", body: { email_notifications: on } }));
    } catch (e) {
      setVerifyNote(errMsg(e, "Couldn’t save that preference. Try again."));
    }
  }
  const [exportError, setExportError] = useState<string | null>(null);
  async function exportFile(path: string, name: string) {
    setExportError(null);
    try { await downloadFile(path, name); } catch (e) { setExportError(errMsg(e, "Couldn’t prepare that export. Try again.")); }
  }
  const [confirming, setConfirming] = useState(false);
  const [password, setPassword] = useState("");
  const [word, setWord] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  async function remove(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    if (word !== "DELETE") return setError("Type the word DELETE in capitals so we know this is deliberate.");
    setBusy(true);
    try {
      await api("/me/account", { method: "DELETE", body: { confirm: word, password: profile.has_password ? password : undefined } });
      // No bump(): that would refetch data for an account that no longer exists and bounce us to the "session ended" screen.
      try { localStorage.removeItem("fin.signedin"); } catch { /* storage blocked */ }
      router.replace("/login");
    } catch (err) {
      setError(errMsg(err, "Couldn’t delete the account. Nothing was removed."));
      setBusy(false);
    }
  }

  return (
    <>
      {cfg.data?.email_enabled && (
        <Card>
          <CardTitle>Email</CardTitle>
          <div className="space-y-3 text-sm">
            {profile.email_verified ? (
              <label className="flex items-center justify-between gap-3"><span>Email me reminders and alerts<span className="block text-xs text-muted">Bills, renewals, card due dates, low balances, budget and goal updates go to {profile.email}.</span></span><input type="checkbox" className="size-5" checked={profile.email_notifications} onChange={(e) => setEmailNotes(e.target.checked)} /></label>
            ) : (
              <div className="space-y-2">
                <p className="text-muted">{profile.email} isn’t confirmed yet. Confirm it to get reminders and password resets by email.</p>
                <Button variant="soft" onClick={resendVerify}>Send confirmation email</Button>
              </div>
            )}
            {verifyNote && <p className="text-xs text-muted">{verifyNote}</p>}
          </div>
        </Card>
      )}
      <Card>
        <CardTitle>Your data</CardTitle>
        <p className="mb-3 text-sm text-muted">Take everything with you at any time. Exports include only your own data.</p>
        <div className="flex flex-wrap gap-2">
          <button type="button" className={LINK} onClick={() => exportFile("/me/export", "penny-pilot-export.json")}>Everything (JSON)</button>
          <button type="button" className={LINK} onClick={() => exportFile("/transactions/export.csv", "transactions.csv")}>Transactions (CSV)</button>
        </div>
        <ErrorNote message={exportError} />
        <div className="mt-4 border-t border-border pt-4">
          <p className="mb-2 text-sm text-muted">Deleting your account removes every account, transaction, budget and goal permanently. There’s no undo, so export first if you might want a copy.</p>
          <Button variant="danger" onClick={() => { setConfirming(true); setError(null); setPassword(""); setWord(""); }}>Delete my account…</Button>
        </div>
      </Card>
      {profile.is_admin && (
        <Card>
          <CardTitle>Administrator</CardTitle>
          <p className="mb-3 text-sm text-muted">Manage people, sign-in options, email and system health.</p>
          <Link href="/admin" className={LINK}>Open admin</Link>
        </Card>
      )}
      <Modal open={confirming} onClose={() => setConfirming(false)} title="Delete your account?">
        <form onSubmit={remove} noValidate className="space-y-3">
          <p className="text-sm text-muted">This permanently erases your data from this server.</p>
          {profile.has_password && <Field label="Your password"><Input type="password" required data-missing="Enter your password so we know it’s really you." autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} /></Field>}
          <Field label="Type DELETE to confirm"><Input required data-missing="Type the word DELETE in capitals so we know this is deliberate." value={word} onChange={(e) => setWord(e.target.value)} autoComplete="off" /></Field>
          <ErrorNote message={error} />
          <Button type="submit" variant="danger" disabled={busy} className="w-full">{busy ? "Deleting…" : "Delete everything"}</Button>
        </form>
      </Modal>
    </>
  );
}
