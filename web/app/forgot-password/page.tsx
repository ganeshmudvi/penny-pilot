"use client";
import Link from "next/link";
import { useState } from "react";
import { api } from "@/lib/api";
import { checkForm } from "@/lib/validate";
import { Button, ErrorNote, Field, Input } from "@/components/ui";

export default function ForgotPage() {
  const [email, setEmail] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [sent, setSent] = useState(false);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    setBusy(true);
    try {
      await api("/auth/forgot", { method: "POST", body: { email } });
      setSent(true);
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
        <p className="mt-1 text-muted">Forgot your password? It happens to the best of us.</p>
      </div>
      {sent ? (
        <div className="space-y-3 rounded-2xl border border-border bg-surface p-5 text-sm">
          <p className="font-semibold">Check your inbox</p>
          <p className="text-muted">If an account exists for {email}, a reset link is on its way. It works for an hour and only once. Nothing there? Look in spam.</p>
        </div>
      ) : (
        <form onSubmit={submit} noValidate className="space-y-4 rounded-2xl border border-border bg-surface p-5">
          <Field label="Email" hint="We’ll send a link to choose a new password.">
            <Input type="email" required data-missing="Enter the email address you signed up with." data-mismatch="That doesn’t look like an email address. Check for a typo before the @ or in the domain." value={email} onChange={(e) => setEmail(e.target.value)} autoComplete="email" />
          </Field>
          <ErrorNote message={error} />
          <Button type="submit" disabled={busy} className="w-full">{busy ? "Sending…" : "Email me a reset link"}</Button>
        </form>
      )}
      <Link href="/login" className="inline-flex min-h-11 items-center justify-center text-center text-sm text-brand">Back to sign in</Link>
    </main>
  );
}
