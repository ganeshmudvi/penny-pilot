"use client";
import { useState } from "react";
import { api, type Subscription } from "@/lib/api";
import { minorDigits, minorToInput, parseAmount } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { DateField } from "./date-field";
import { AmountInput, Button, ErrorNote, Field, Input } from "./ui";

/** Edits a subscription: its own details, and its price (which lives on the recurring item behind it). */
export function SubscriptionEditForm({ sub, onSaved }: { sub: Subscription; onSaved: () => void }) {
  const [name, setName] = useState(sub.service_name);
  const [amount, setAmount] = useState(minorToInput(sub.amount_minor, sub.currency));
  const [trialEnds, setTrialEnds] = useState(sub.trial_ends_on ?? "");
  const [remind, setRemind] = useState(String(sub.remind_days_before));
  const [cancelUrl, setCancelUrl] = useState(sub.cancel_url ?? "");
  const [notes, setNotes] = useState(sub.notes ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, sub.currency);
    if (minor === null) return setError("That doesn’t look like a number. Use digits and one decimal point, for example 649.00.");
    if (minor <= 0) return setError("A payment of zero won’t ever move a balance. Enter what you actually pay.");
    setBusy(true);
    try {
      // The price first: if it fails nothing else has changed.
      if (minor !== sub.amount_minor) await api(`/recurring/${sub.rule_id}`, { method: "PATCH", body: { scope: "future", amount_minor: minor } });
      await api(`/subscriptions/${sub.id}`, {
        method: "PATCH",
        body: { service_name: name.trim(), trial_ends_on: trialEnds || null, cancel_url: cancelUrl.trim() || null, notes: notes.trim() || null, remind_days_before: Number(remind) || 0 },
      });
      onSaved();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Couldn’t save those changes. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      <Field label="Service"><Input required data-missing="Which service is this? Add a name such as Netflix or iCloud." maxLength={120} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      <Field label={`Price per payment (${sub.currency})`} hint="Applies to the next renewal and after. Payments already recorded stay as they are.">
        <AmountInput currency={sub.currency} required data-missing="Enter what each payment costs." value={amount} onChange={(e) => setAmount(e.target.value)} placeholder={minorDigits(sub.currency) === 0 ? "0" : "0.00"} />
      </Field>
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <Field label="Free trial ends (optional)"><DateField value={trialEnds} onChange={setTrialEnds} /></Field>
        <Field label="Remind me (days before)"><Input type="number" min={0} max={60} data-range="Reminders can go out 0 to 60 days ahead. Use 0 for the day itself." value={remind} onChange={(e) => setRemind(e.target.value)} /></Field>
      </div>
      <Field label="Cancellation link (optional)"><Input type="url" data-mismatch="That doesn’t look like a web address. Paste the full link, starting with https://." value={cancelUrl} onChange={(e) => setCancelUrl(e.target.value)} placeholder="https://" /></Field>
      <Field label="Notes (optional)"><Input maxLength={2000} value={notes} onChange={(e) => setNotes(e.target.value)} /></Field>
      <p className="text-xs text-muted">To change the schedule or account, edit its recurring item under Upcoming.</p>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : "Save changes"}</Button>
    </form>
  );
}
