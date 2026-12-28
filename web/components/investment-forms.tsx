"use client";
import { useState } from "react";
import { api, errMsg, type Account, type InvestmentPlan } from "@/lib/api";
import { minorDigits, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { DateField } from "./date-field";
import { AmountInput, Button, ErrorNote, Field, Input, Segmented, Select } from "./ui";

export const KIND_LABEL: Record<string, string> = { sip: "SIP", rd: "RD", fd: "FD", other: "Other" };

/** Start a new SIP, RD, FD or similar plan. Its investment account is created for you. */
export function NewPlanForm({ accounts, onSaved }: { accounts: Account[]; onSaved: () => void }) {
  const sources = accounts.filter((a) => !a.archived && a.type !== "investment");
  const [kind, setKind] = useState<"sip" | "rd" | "fd" | "other">("sip");
  const [name, setName] = useState("");
  const [from, setFrom] = useState(sources.length === 1 ? sources[0].id : "");
  const [amount, setAmount] = useState("");
  const [frequency, setFrequency] = useState("monthly");
  const [startOn, setStartOn] = useState(todayStr());
  const [endOn, setEndOn] = useState("");
  const [maturity, setMaturity] = useState("");
  const [already, setAlready] = useState("");
  const [notes, setNotes] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const acct = sources.find((a) => a.id === from);
  const cur = acct?.currency ?? "INR";
  const fd = kind === "fd";

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    if (!acct) return setError("Pick the bank or cash account the money comes out of.");
    const minor = parseAmount(amount, cur);
    if (minor === null) return setError("That doesn’t look like a number. Use digits and one decimal point, for example 5000.00.");
    if (minor <= 0) return setError(fd ? "Enter the amount you are depositing." : "Enter the amount you put in each time.");
    const prior = already.trim() === "" ? 0 : parseAmount(already, cur);
    if (prior === null || prior < 0) return setError("The amount already invested doesn’t look right. Use digits and one decimal point, or leave it empty.");
    if (!fd && endOn && endOn < startOn) return setError("The last instalment can’t be before the first one.");
    setBusy(true);
    try {
      await api("/investments", {
        method: "POST",
        body: {
          kind, name: name.trim(), from_account_id: acct.id, amount_minor: minor, frequency: fd ? undefined : frequency, start_on: startOn,
          end_on: fd ? undefined : endOn || undefined, maturity_on: maturity || undefined, notes: notes.trim() || undefined, already_invested_minor: prior || undefined,
        },
      });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t create the plan. Try again."));
    } finally {
      setBusy(false);
    }
  }

  if (sources.length === 0) return <p className="text-sm text-muted">Add a bank or cash account first. A plan needs an account to take the money from.</p>;
  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      <Segmented label="Type" value={kind} onChange={setKind} options={(["sip", "rd", "fd", "other"] as const).map((k) => ({ value: k, label: KIND_LABEL[k] }))} />
      <Field label="Name"><Input required data-autofocus maxLength={100} data-missing="Name this plan so you can tell it apart, for example “Axis Bluechip SIP” or “HDFC FD 1 year”." value={name} onChange={(e) => setName(e.target.value)} placeholder={fd ? "HDFC FD 1 year" : "Axis Bluechip SIP"} /></Field>
      <Field label="Paid from">
        <Select required data-missing="Pick the account the money comes out of." value={from} onChange={(e) => setFrom(e.target.value)}>
          <option value="">Choose an account</option>
          {sources.map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
        </Select>
      </Field>
      <Field label={fd ? `Amount deposited (${cur})` : `Amount each time (${cur})`}>
        <AmountInput currency={cur} required data-missing={fd ? "Enter the amount you are depositing." : "Enter the amount you put in each time."} value={amount} onChange={(e) => setAmount(e.target.value)} placeholder={minorDigits(cur) === 0 ? "0" : "0.00"} />
      </Field>
      {!fd && (
        <Field label="How often">
          <Select value={frequency} onChange={(e) => setFrequency(e.target.value)}>
            <option value="monthly">Every month</option>
            <option value="weekly">Every week</option>
            <option value="yearly">Every year</option>
          </Select>
        </Field>
      )}
      <Field label={fd ? "Deposit date" : "First instalment"} hint={fd ? undefined : "A date in the past is fine. Instalments already due are added now, and ones you imported from a statement are matched, not doubled."}>
        <DateField value={startOn} onChange={setStartOn} />
      </Field>
      {!fd && <Field label="Last instalment (optional)" hint="For an RD with a fixed term. Leave empty for a SIP that keeps going."><DateField value={endOn} onChange={setEndOn} /></Field>}
      <Field label="Maturity date (optional)"><DateField value={maturity} onChange={setMaturity} /></Field>
      <Field label={`Already invested before this (${cur}, optional)`} hint="What you had put in before the first instalment you add here."><AmountInput currency={cur} value={already} onChange={(e) => setAlready(e.target.value)} placeholder={minorDigits(cur) === 0 ? "0" : "0.00"} /></Field>
      <Field label="Notes (optional)"><Input maxLength={2000} value={notes} onChange={(e) => setNotes(e.target.value)} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Creating…" : "Create plan"}</Button>
    </form>
  );
}

/** Rename a plan, change what you put in each time, or its maturity date. */
export function EditPlanForm({ plan, onSaved }: { plan: InvestmentPlan; onSaved: () => void }) {
  const [name, setName] = useState(plan.name);
  const [amount, setAmount] = useState(plan.instalment_minor != null ? minorToInput(plan.instalment_minor, plan.currency) : "");
  const [maturity, setMaturity] = useState(plan.maturity_on ?? "");
  const [notes, setNotes] = useState(plan.notes ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const repeats = plan.status === "active" && plan.instalment_minor != null;

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    let minor: number | undefined;
    if (repeats) {
      const parsed = parseAmount(amount, plan.currency);
      if (parsed === null || parsed <= 0) return setError("Enter the amount you put in each time, using digits and one decimal point, for example 5000.00.");
      minor = parsed !== plan.instalment_minor ? parsed : undefined;
    }
    setBusy(true);
    try {
      await api(`/investments/${plan.id}`, { method: "PATCH", body: { name: name.trim(), notes: notes.trim() || null, maturity_on: maturity || null, amount_minor: minor } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save those changes. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      <Field label="Name"><Input required maxLength={100} data-missing="Name this plan so you can tell it apart." value={name} onChange={(e) => setName(e.target.value)} /></Field>
      {repeats && (
        <Field label={`Amount each time (${plan.currency})`} hint="Applies to the instalments still to come. Money already put in stays as it is.">
          <AmountInput currency={plan.currency} required data-missing="Enter the amount you put in each time." value={amount} onChange={(e) => setAmount(e.target.value)} placeholder={minorDigits(plan.currency) === 0 ? "0" : "0.00"} />
        </Field>
      )}
      <Field label="Maturity date (optional)"><DateField value={maturity} onChange={setMaturity} /></Field>
      <Field label="Notes (optional)"><Input maxLength={2000} value={notes} onChange={(e) => setNotes(e.target.value)} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : "Save changes"}</Button>
    </form>
  );
}
