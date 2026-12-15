"use client";
import { useState } from "react";
import { api, type Profile } from "@/lib/api";
import { checkForm } from "@/lib/validate";
import { Button, ErrorNote, Field, Input } from "./ui";

/** Change the password, or set a first one on an account that only signs in through a provider. */
export function PasswordForm({ profile, onDone, submitLabel }: { profile: Profile; onDone: (p: Profile) => void; submitLabel?: string }) {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    if (next !== confirm) {
      setError("The two new passwords don’t match. Retype the confirmation so you don’t lock yourself out.");
      return;
    }
    setBusy(true);
    try {
      const updated = await api<Profile>("/me/password", {
        method: "POST",
        body: { current_password: profile.has_password ? current : undefined, new_password: next },
      });
      onDone(updated);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not change the password");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="space-y-4">
      {profile.has_password && (
        <Field label="Current password">
          <Input type="password" required autoComplete="current-password" data-missing="Enter your current password to confirm it’s really you." value={current} onChange={(e) => setCurrent(e.target.value)} />
        </Field>
      )}
      <Field label="New password" hint="At least 8 characters. A short phrase with spaces works well.">
        <Input type="password" required minLength={8} autoComplete="new-password" data-missing="Choose a new password." data-short="Use at least 8 characters for the new password." value={next} onChange={(e) => setNext(e.target.value)} />
      </Field>
      <Field label="Confirm new password">
        <Input type="password" required autoComplete="new-password" data-missing="Type the new password again to confirm it." value={confirm} onChange={(e) => setConfirm(e.target.value)} />
      </Field>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : submitLabel ?? (profile.has_password ? "Change password" : "Set password")}</Button>
    </form>
  );
}
