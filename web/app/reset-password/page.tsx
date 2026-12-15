"use client";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { Suspense, useState } from "react";
import { api } from "@/lib/api";
import { checkForm } from "@/lib/validate";
import { Button, ErrorNote, Field, Input } from "@/components/ui";

export default function ResetPage() {
  return (
    <Suspense>
      <ResetForm />
    </Suspense>
  );
}

function ResetForm() {
  const token = useSearchParams().get("token") ?? "";
  const [password, setPassword] = useState("");
  const [again, setAgain] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    if (problem) return setError(problem);
    if (password !== again) return setError("Those two passwords don’t match. Retype them and we’ll be on our way.");
    setError(null);
    setBusy(true);
    try {
      await api("/auth/reset", { method: "POST", body: { token, new_password: password } });
      setDone(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Something went wrong");
    } finally {
      setBusy(false);
    }
  }

  return (
    <main className="mx-auto grid min-h-dvh w-full max-w-sm content-center gap-6 px-5 py-10">
      <div>
        <h1 className="text-3xl font-bold tracking-tight">Fin Tracker</h1>
        <p className="mt-1 text-muted">Choose a new password.</p>
      </div>
      {done ? (
        <div className="space-y-3 rounded-2xl border border-border bg-surface p-5 text-sm">
          <p className="font-semibold">Password updated</p>
          <p className="text-muted">You’ve been signed out everywhere else, just to be safe.</p>
          <Link href="/login" className="inline-flex min-h-11 w-full items-center justify-center rounded-xl bg-brand px-4 font-medium text-brand-fg">Sign in</Link>
        </div>
      ) : !token ? (
        <p className="rounded-2xl border border-border bg-surface p-5 text-sm text-muted">This link is missing its token. Open the link from the email again, or <Link href="/forgot-password" className="text-brand">request a new one</Link>.</p>
      ) : (
        <form onSubmit={submit} noValidate className="space-y-4 rounded-2xl border border-border bg-surface p-5">
          <Field label="New password" hint="At least 8 characters">
            <Input type="password" required minLength={8} data-missing="Choose a new password." data-short="Use at least 8 characters. A short phrase with spaces works well." value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="new-password" />
          </Field>
          <Field label="Type it again">
            <Input type="password" required data-missing="Retype the password so we know it’s what you meant." value={again} onChange={(e) => setAgain(e.target.value)} autoComplete="new-password" />
          </Field>
          <ErrorNote message={error} />
          <Button type="submit" disabled={busy} className="w-full">{busy ? "Saving…" : "Set new password"}</Button>
        </form>
      )}
    </main>
  );
}
