"use client";
import QRCode from "qrcode";
import { useState } from "react";
import { api, type Profile } from "@/lib/api";
import { checkForm } from "@/lib/validate";
import { useSession } from "./session";
import { Button, Card, CardTitle, ErrorNote, Field, Input, Modal } from "./ui";

/** Settings > Two-factor sign-in (authenticator app). Only for accounts that have a password. */
export function TwoFactorCard() {
  const { profile, setProfile } = useSession();
  const [setup, setSetup] = useState<{ secret: string; qr: string } | null>(null);
  const [code, setCode] = useState("");
  const [codes, setCodes] = useState<string[] | null>(null);
  const [offOpen, setOffOpen] = useState(false);
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [sent, setSent] = useState(false);

  if (!profile.has_password) {
    return (
      <Card>
        <CardTitle>Two-factor sign-in</CardTitle>
        <p className="text-sm text-muted">You sign in through a provider, which has its own two-factor protection. Turn it on in that provider’s account settings.</p>
      </Card>
    );
  }

  async function start() {
    setError(null);
    setBusy(true);
    try {
      const r = await api<{ secret: string; otpauth_uri: string }>("/me/2fa/setup", { method: "POST", body: {} });
      setSetup({ secret: r.secret, qr: await QRCode.toDataURL(r.otpauth_uri, { margin: 1, width: 192 }) });
      setCode("");
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not start setup");
    } finally {
      setBusy(false);
    }
  }

  async function enable(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    setBusy(true);
    try {
      const r = await api<{ recovery_codes: string[] }>("/me/2fa/enable", { method: "POST", body: { code } });
      setCodes(r.recovery_codes);
      setSetup(null);
      setProfile({ ...profile, totp_enabled: true } as Profile);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not turn it on");
    } finally {
      setBusy(false);
    }
  }

  async function disable(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    setBusy(true);
    try {
      await api("/me/2fa/disable", { method: "POST", body: { password } });
      setSent(true);
      setPassword("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not turn it off");
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card>
      <CardTitle>Two-factor sign-in</CardTitle>
      {profile.totp_enabled ? (
        <div className="space-y-3 text-sm">
          <p className="text-muted">On. Signing in asks for a 6-digit code from your authenticator app after your password.</p>
          <Button variant="danger" onClick={() => { setError(null); setSent(false); setPassword(""); setOffOpen(true); }}>Turn off…</Button>
        </div>
      ) : setup ? (
        <form onSubmit={enable} noValidate className="space-y-3 text-sm">
          <p className="text-muted">Scan this with an authenticator app (Google Authenticator, 1Password, Authy…), then type the 6-digit code it shows.</p>
          {/* eslint-disable-next-line @next/next/no-img-element */}
          <img src={setup.qr} alt="QR code for your authenticator app" width={192} height={192} className="rounded-xl bg-white" />
          <p className="break-all text-xs text-muted">Can’t scan? Enter this key by hand: <code className="select-all">{setup.secret}</code></p>
          <Field label="6-digit code">
            <Input inputMode="numeric" autoComplete="one-time-code" required data-missing="Type the 6-digit code your app is showing." value={code} onChange={(e) => setCode(e.target.value)} />
          </Field>
          <ErrorNote message={error} />
          <div className="flex gap-2">
            <Button type="submit" disabled={busy}>{busy ? "Checking…" : "Turn on"}</Button>
            <Button type="button" variant="ghost" onClick={() => { setSetup(null); setError(null); }}>Cancel</Button>
          </div>
        </form>
      ) : (
        <div className="space-y-3 text-sm">
          <p className="text-muted">Add a second step to signing in: a 6-digit code from an authenticator app, so a stolen password alone isn’t enough.</p>
          <ErrorNote message={error} />
          <Button onClick={start} disabled={busy}>{busy ? "Preparing…" : "Set up"}</Button>
        </div>
      )}

      {/* Locked: Esc and backdrop taps can't dismiss codes that are shown only once. */}
      <Modal open={codes !== null} locked onClose={() => setCodes(null)} title="Save your recovery codes">
        <div className="space-y-3 text-sm">
          <p className="text-muted">If you lose your phone, each of these signs you in once. They’re shown only now, so store them somewhere safe.</p>
          <ul className="grid grid-cols-2 gap-2 font-mono text-sm">
            {codes?.map((c) => <li key={c} className="rounded-lg bg-surface-2 px-3 py-2">{c}</li>)}
          </ul>
          <div className="flex gap-2">
            <Button variant="soft" onClick={() => navigator.clipboard?.writeText((codes ?? []).join("\n")).catch(() => {})}>Copy</Button>
            <Button onClick={() => setCodes(null)}>I’ve saved them</Button>
          </div>
        </div>
      </Modal>

      <Modal open={offOpen} onClose={() => setOffOpen(false)} title="Turn off two-factor?">
        {sent ? (
          <div className="space-y-3 text-sm">
            <p className="font-semibold">Check your inbox</p>
            <p className="text-muted">We emailed you a link that turns two-factor off. It works once, for an hour. Until you open it, nothing changes.</p>
            <Button onClick={() => setOffOpen(false)} className="w-full">Done</Button>
          </div>
        ) : (
          <form onSubmit={disable} noValidate className="space-y-3">
            <p className="text-sm text-muted">Confirm your password and we’ll email you a link that turns it off. No code needed, so a lost phone never locks you out.</p>
            <Field label="Your password"><Input type="password" required data-missing="Enter your password to confirm." value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" /></Field>
            <ErrorNote message={error} />
            <Button type="submit" variant="danger" disabled={busy} className="w-full">{busy ? "Sending…" : "Email me the link"}</Button>
          </form>
        )}
      </Modal>
    </Card>
  );
}
