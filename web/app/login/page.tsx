"use client";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { Suspense, useState } from "react";
import { api, type AuthProvider } from "@/lib/api";
import { authErrorMessage } from "@/lib/auth-errors";
import { useApi } from "@/lib/hooks";
import { checkForm } from "@/lib/validate";
import { Button, ErrorNote, Field, Input, Modal } from "@/components/ui";
import { LogoLockup } from "@/components/logo";

export default function LoginPage() {
  return (
    <Suspense>
      <LoginForm />
    </Suspense>
  );
}

function LoginForm() {
  const router = useRouter();
  const params = useSearchParams();
  const providers = useApi<AuthProvider[]>("/auth/providers");
  const config = useApi<{ signup_enabled: boolean; local_login_enabled: boolean; email_enabled?: boolean }>("/auth/config");
  const canRegister = config.data?.signup_enabled ?? true;
  // An administrator can always reach the password form with ?local=1 if the identity provider is down.
  const showPassword = (config.data?.local_login_enabled ?? true) || params.get("local") === "1";
  const providerError = authErrorMessage(params.get("error")) ?? (params.get("expired") ? "Your session ended, so we signed you out to keep your data safe. Sign in again to pick up where you left off." : null);
  const [mode, setMode] = useState<"login" | "register">("login");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [name, setName] = useState("");
  const [again, setAgain] = useState("");
  const [needCode, setNeedCode] = useState(false);
  const [code, setCode] = useState("");
  const [codeError, setCodeError] = useState<string | null>(null);
  const [lostNote, setLostNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    if (mode === "register" && password !== again) return setError("Those two passwords don’t match. Retype them and we’ll be on our way.");
    setBusy(true);
    try {
      if (mode === "register") await api("/auth/register", { method: "POST", body: { email, password, display_name: name } });
      else {
        const r = await api<{ two_factor_required?: boolean }>("/auth/login", { method: "POST", body: { email, password } });
        if (r?.two_factor_required) {
          setCode("");
          setCodeError(null);
          setLostNote(null);
          setNeedCode(true);
          setBusy(false);
          return;
        }
      }
      router.replace("/");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Something went wrong");
    } finally {
      setBusy(false);
    }
  }

  async function submitCode(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setCodeError(problem);
    if (problem) return;
    setBusy(true);
    try {
      await api("/auth/login", { method: "POST", body: { email, password, code } });
      router.replace("/");
    } catch (err) {
      setCodeError(err instanceof Error ? err.message : "Something went wrong");
      setBusy(false);
    }
  }

  async function lost() {
    setBusy(true);
    setCodeError(null);
    try {
      await api("/auth/2fa/lost", { method: "POST", body: { email, password } });
      setLostNote("If that password was right, a link to turn off two-factor is on its way to your inbox. It works once, for an hour.");
    } catch (err) {
      setCodeError(err instanceof Error ? err.message : "Something went wrong");
    } finally {
      setBusy(false);
    }
  }

  return (
    <main className="mx-auto grid min-h-dvh w-full max-w-sm content-center gap-6 px-5 py-10">
      <LogoLockup>
        <p className="mt-1 text-muted">Know where your money goes.</p>
      </LogoLockup>
      {showPassword && <form onSubmit={submit} noValidate className="space-y-4 rounded-2xl border border-border bg-surface p-5">
        <h2 className="text-lg font-semibold">{mode === "login" ? "Sign in" : "Create your account"}</h2>
        {mode === "register" && (
          <Field label="Your name">
            <Input required data-missing="Enter your name so we know what to call you." value={name} onChange={(e) => setName(e.target.value)} autoComplete="name" />
          </Field>
        )}
        <Field label="Email">
          <Input type="email" required data-missing="Enter the email address you signed up with." data-mismatch="That doesn’t look like an email address. Check for a typo before the @ or in the domain." value={email} onChange={(e) => setEmail(e.target.value)} autoComplete="email" />
        </Field>
        <Field label="Password" hint={mode === "register" ? "At least 8 characters" : undefined}>
          <Input
            type="password"
            required
            data-missing={mode === "register" ? "Choose a password to protect your account." : "Enter your password to sign in."}
            data-short="Use at least 8 characters. A short phrase with spaces works well and is easy to remember."
            minLength={mode === "register" ? 8 : undefined}
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            autoComplete={mode === "login" ? "current-password" : "new-password"}
          />
        </Field>
        {mode === "register" && (
          <Field label="Type the password again">
            <Input type="password" required data-missing="Retype the password so we know it’s what you meant." value={again} onChange={(e) => setAgain(e.target.value)} autoComplete="new-password" />
          </Field>
        )}
        <ErrorNote message={error ?? providerError} />
        {mode === "login" && config.data?.email_enabled && <Link href="/forgot-password" className="flex min-h-11 items-center text-sm text-brand">Forgot your password?</Link>}
        <Button type="submit" disabled={busy} className="w-full">
          {busy ? "Please wait…" : mode === "login" ? "Sign in" : "Create account"}
        </Button>
      </form>}
      <Modal open={needCode} onClose={() => { setNeedCode(false); setPassword(""); }} title="Two-factor sign-in">
        <form onSubmit={submitCode} noValidate className="space-y-4">
          <p className="text-sm text-muted">Open your authenticator app and type the 6-digit code for Penny Pilot. A recovery code works too.</p>
          <Field label="Authentication code">
            <Input required data-autofocus inputMode="text" autoComplete="one-time-code" data-missing="Enter the 6-digit code from your authenticator app." value={code} onChange={(e) => setCode(e.target.value)} />
          </Field>
          <ErrorNote message={codeError} />
          {lostNote && <p role="status" className="text-sm text-muted">{lostNote}</p>}
          <Button type="submit" disabled={busy} className="w-full">{busy ? "Checking…" : "Verify and sign in"}</Button>
          {config.data?.email_enabled && !lostNote && (
            <button type="button" onClick={lost} disabled={busy} className="block min-h-11 w-full text-sm text-brand">Lost your authenticator? Email me a link to turn it off</button>
          )}
        </form>
      </Modal>
      {!showPassword && <p className="rounded-2xl border border-border bg-surface p-4 text-sm text-muted">Password sign-in is turned off on this server. Use one of the options below.</p>}
      {providers.data && providers.data.length > 0 && (
        <div className="space-y-3">
          <p className="flex items-center gap-3 text-xs text-muted before:h-px before:flex-1 before:bg-border after:h-px after:flex-1 after:bg-border">or continue with</p>
          {providers.data.length <= 2 ? (
            // One or two providers: wide, easy-to-read buttons.
            providers.data.map((p) => (
              // A real navigation (not fetch): the provider's pages and the redirect back need the full browser.
              <a key={p.id} href={`/api/v1/auth/oauth/${p.id}/start`} className="flex min-h-11 w-full items-center justify-center rounded-xl border border-border bg-surface px-4 text-sm font-medium hover:bg-surface-2">
                <ProviderIcon kind={p.kind} />
                <span className="ml-2">Continue with {p.name}</span>
              </a>
            ))
          ) : (
            // Three or more: compact tiles, at most three to a row, with a short name under each icon.
            <div className="flex flex-wrap justify-center gap-3">
              {providers.data.map((p) => (
                <a
                  key={p.id}
                  href={`/api/v1/auth/oauth/${p.id}/start`}
                  aria-label={`Continue with ${p.name}`}
                  title={`Continue with ${p.name}`}
                  className="flex min-h-16 w-[calc((100%-1.5rem)/3)] flex-col items-center justify-center gap-1.5 rounded-xl border border-border bg-surface px-2 py-2.5 hover:bg-surface-2"
                >
                  <ProviderIcon kind={p.kind} />
                  <span className="w-full truncate text-center text-xs font-medium">{p.name}</span>
                </a>
              ))}
            </div>
          )}
        </div>
      )}
      {showPassword && (canRegister || mode === "register") && <button className="min-h-11 w-full text-sm text-brand" onClick={() => { setMode(mode === "login" ? "register" : "login"); setError(null); }}>
        {mode === "login" ? "New here? Create an account" : "Already have an account? Sign in"}
      </button>}
      {!canRegister && <p className="text-center text-xs text-muted">New sign-ups are switched off on this server.</p>}
    </main>
  );
}

function ProviderIcon({ kind }: { kind: string }) {
  const c = "size-5 shrink-0";
  if (kind === "google") return (<svg className={c} viewBox="0 0 24 24" aria-hidden><path fill="#4285F4" d="M22.5 12.2c0-.8-.1-1.5-.2-2.2H12v4.2h5.9a5 5 0 0 1-2.2 3.3v2.7h3.5c2.1-1.9 3.3-4.7 3.3-8z"/><path fill="#34A853" d="M12 23c3 0 5.5-1 7.3-2.7l-3.5-2.7c-1 .7-2.2 1-3.8 1-2.9 0-5.4-2-6.3-4.6H2.1v2.8A11 11 0 0 0 12 23z"/><path fill="#FBBC05" d="M5.7 14c-.2-.7-.4-1.3-.4-2s.1-1.4.4-2V7.2H2.1a11 11 0 0 0 0 9.6L5.7 14z"/><path fill="#EA4335" d="M12 5.4c1.6 0 3.1.6 4.2 1.7l3.1-3.1A11 11 0 0 0 2.1 7.2L5.7 10c.9-2.600 3.400-4.600 6.300-4.600z"/></svg>);
  if (kind === "github") return (<svg className={c} viewBox="0 0 24 24" aria-hidden fill="currentColor"><path d="M12 .5a11.5 11.5 0 0 0-3.6 22.4c.6.1.8-.2.8-.6v-2c-3.200.7-3.900-1.500-3.900-1.500-.5-1.300-1.300-1.700-1.300-1.700-1-.7.1-.7.1-.7 1.200.1 1.800 1.200 1.800 1.200 1 1.800 2.700 1.300 3.300 1 .1-.8.4-1.300.7-1.600-2.600-.3-5.300-1.300-5.300-5.700 0-1.300.5-2.300 1.200-3.100-.1-.3-.5-1.500.1-3.100 0 0 1-.3 3.200 1.200a11 11 0 0 1 5.800 0c2.200-1.500 3.200-1.200 3.200-1.200.6 1.600.2 2.800.1 3.100.7.800 1.200 1.800 1.200 3.100 0 4.400-2.700 5.400-5.300 5.700.4.400.8 1.100.8 2.200v3.200c0 .4.200.7.800.6A11.500 11.500 0 0 0 12 .5z"/></svg>);
  if (kind === "microsoft") return (<svg className={c} viewBox="0 0 24 24" aria-hidden><path fill="#F25022" d="M2 2h9.500v9.500H2z"/><path fill="#7FBA00" d="M12.500 2H22v9.500h-9.500z"/><path fill="#00A4EF" d="M2 12.500h9.500V22H2z"/><path fill="#FFB900" d="M12.500 12.500H22V22h-9.500z"/></svg>);
  return (<svg className={c} viewBox="0 0 24 24" aria-hidden fill="none" stroke="currentColor" strokeWidth="2"><circle cx="8" cy="15" r="4"/><path d="M11 12l9-9m-3 3 3 3"/></svg>);
}
