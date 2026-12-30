"use client";
import { useState } from "react";
import { api, errMsg, type Account, type Category, type Rule, type Subscription } from "@/lib/api";
import { useApi, useFresh } from "@/lib/hooks";
import { checkForm } from "@/lib/validate";
import { DateField } from "./date-field";
import { FormSkeleton } from "./skeletons";
import { LifeFields, ScheduleFields, ScopeNote, scheduleBody, useSchedule, type Scope } from "./schedule-fields";
import { Button, ErrorNote, Field, Input, Segmented } from "./ui";

/** Edits a subscription: its own details, and the price, account and dates of the recurring item behind it. */
export function SubscriptionEditForm({ sub, onSaved }: { sub: Subscription; onSaved: () => void }) {
  const accounts = useApi<Account[]>("/accounts");
  const categories = useApi<Category[]>("/categories");
  const rules = useFresh<Rule[]>("/recurring");
  const rule = rules.data?.find((r) => r.id === sub.rule_id);
  if (rules.error) return <ErrorNote message={rules.error} />;
  if (!accounts.data || !categories.data || !rule) return <FormSkeleton />;
  return <Loaded sub={sub} rule={rule} accounts={accounts.data} categories={categories.data} onSaved={onSaved} />;
}

function Loaded({ sub, rule, accounts, categories, onSaved }: { sub: Subscription; rule: Rule; accounts: Account[]; categories: Category[]; onSaved: () => void }) {
  const [scope, setScope] = useState<Scope>("future");
  const s = useSchedule(rule);
  const [name, setName] = useState(sub.service_name);
  const [mode, setMode] = useState(rule.mode);
  const [trialEnds, setTrialEnds] = useState(sub.trial_ends_on ?? "");
  const [remind, setRemind] = useState(String(sub.remind_days_before));
  const [cancelUrl, setCancelUrl] = useState(sub.cancel_url ?? "");
  const [notes, setNotes] = useState(sub.notes ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const running = s.v.life === "running";
  const currency = accounts.find((a) => a.id === s.v.accountId)?.currency ?? rule.currency;

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const made = scheduleBody(rule, s, scope, currency);
    if ("problem" in made) return setError(made.problem);
    setBusy(true);
    try {
      // The schedule first: if it fails nothing else has changed.
      await api(`/recurring/${sub.rule_id}`, { method: "PATCH", body: { ...made.body, mode } });
      await api(`/subscriptions/${sub.id}`, {
        method: "PATCH",
        body: { service_name: name.trim(), trial_ends_on: trialEnds || null, cancel_url: cancelUrl.trim() || null, notes: notes.trim() || null, remind_days_before: Number(remind) || 0 },
      });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save those changes. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      <Field label="Service"><Input required data-missing="Which service is this? Add a name such as Netflix or iCloud." maxLength={120} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      <LifeFields s={s} question="Do you still pay for it?" />
      {running && rule.status !== "ended" && (
        <>
          <Segmented label="What to change" value={scope} onChange={setScope} options={[{ value: "future", label: "From now on" }, { value: "all", label: "Everything" }]} />
          <ScopeNote scope={scope} />
        </>
      )}
      <ScheduleFields rule={rule} s={s} scope={scope} accounts={accounts} categories={categories} currency={currency} words={{ amount: "Price per payment", next: "Next renewal" }} />
      {running && <><Field group label="When it comes due"><Segmented label="When due" value={mode} onChange={setMode} options={[{ value: "confirm", label: "Ask me first" }, { value: "auto_post", label: "Post automatically" }]} /></Field>
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <Field label="Free trial ends (optional)"><DateField value={trialEnds} onChange={setTrialEnds} /></Field>
        <Field label="Remind me (days before)"><Input type="number" min={0} max={60} data-range="Reminders can go out 0 to 60 days ahead. Use 0 for the day itself." value={remind} onChange={(e) => setRemind(e.target.value)} /></Field>
      </div></>}
      <Field label="Cancellation link (optional)"><Input type="url" data-mismatch="That doesn’t look like a web address. Paste the full link, starting with https://." value={cancelUrl} onChange={(e) => setCancelUrl(e.target.value)} placeholder="https://" /></Field>
      <Field label="Notes (optional)"><Input maxLength={2000} value={notes} onChange={(e) => setNotes(e.target.value)} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : "Save changes"}</Button>
    </form>
  );
}
