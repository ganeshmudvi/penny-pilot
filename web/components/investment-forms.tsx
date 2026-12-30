"use client";
import { useState } from "react";
import { api, errMsg, type Account, type InvestmentPlan, type Rule } from "@/lib/api";
import { useFresh } from "@/lib/hooks";
import { minorDigits, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { DateField } from "./date-field";
import { FormSkeleton } from "./skeletons";
import { LifeFields, RepeatFields, ScheduleFields, ScopeNote, scheduleBody, useSchedule, type Scope } from "./schedule-fields";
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
  const [interval, setIntervalN] = useState("1");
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
          kind, name: name.trim(), from_account_id: acct.id, amount_minor: minor, frequency: fd ? undefined : frequency, interval_n: fd ? undefined : Number(interval) || 1, start_on: startOn,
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
        <RepeatFields frequency={frequency} interval={interval} onChange={(p) => { if (p.frequency) setFrequency(p.frequency); if (p.interval !== undefined) setIntervalN(p.interval); }} />
      )}
      <Field label={fd ? "Deposit date" : "First instalment"} hint={fd ? "A date in the past is fine. If the deposit is not in your transactions, it does not change your bank balance." : "A date in the past is fine. Instalments in your transactions are matched. Older ones count as put in, but do not change your bank balance."}>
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

/** Changes anything about a plan: what was chosen when it was made, for the instalments to come or from the first one. */
export function EditPlanForm({ plan, accounts, onSaved, onDelete }: { plan: InvestmentPlan; accounts: Account[]; onSaved: () => void; onDelete: () => void }) {
  const rules = useFresh<Rule[]>("/recurring");
  if (rules.error) return <ErrorNote message={rules.error} />;
  if (!rules.data) return <FormSkeleton />;
  return <EditPlan plan={plan} rule={rules.data.find((r) => r.id === plan.rule_id) ?? null} accounts={accounts} onSaved={onSaved} onDelete={onDelete} />;
}

type EditProps = { plan: InvestmentPlan; accounts: Account[]; onSaved: () => void; onDelete: () => void };
function EditPlan({ rule, ...p }: EditProps & { rule: Rule | null }) {
  return rule ? <EditRepeating {...p} rule={rule} /> : <EditDetails {...p} />;
}

function EditRepeating({ rule, ...p }: EditProps & { rule: Rule }) {
  // An FD's single payment isn't a limit the user chose.
  const s = useSchedule(p.plan.kind === "fd" ? { ...rule, max_occurrences: null } : rule);
  const [scope, setScope] = useState<Scope>("future");
  return (
    <EditDetails
      {...p}
      schedule={(kind) => {
        const once = kind === "fd";
        // Between an FD and a plan that repeats, the difference goes back to the first day.
        const fixed = once || p.plan.kind === "fd";
        const use = fixed ? "all" : scope;
        return {
          fields: (
            <>
              {fixed
                ? <p className="text-xs text-muted">{once && p.plan.kind !== "fd" ? "As an FD this is one deposit. Instalments the app added after the first are removed, and ones from your statements go back to ordinary spending." : "Changes here correct the plan from its first day. Payments from your statements are never moved or deleted."}</p>
                : <>
                  <LifeFields s={s} question="Are you still paying into it?" />
                  {s.v.life === "running" && rule.status !== "ended" && <><Segmented label="What to change" value={scope} onChange={setScope} options={[{ value: "future", label: "From now on" }, { value: "all", label: "Everything" }]} /><ScopeNote scope={scope} /></>}
                </>}
              <ScheduleFields plan once={once} rule={rule} s={s} scope={use} accounts={p.accounts} currency={p.plan.currency}
                words={{ amount: once ? "Amount deposited" : "Amount each time", first: once ? "Deposit date" : "First instalment", next: "Next instalment" }} />
            </>
          ),
          body: () => {
            const made = scheduleBody(rule, s, use, p.plan.currency, once);
            if ("problem" in made) return made;
            const { account_id, max_occurrences, ...body } = made.body;
            void max_occurrences; // set by the plan's type
            return { body: account_id ? { ...body, from_account_id: account_id } : body };
          },
        };
      }}
    />
  );
}

function EditDetails({ plan, onSaved, onDelete, schedule }: EditProps & { schedule?: (kind: InvestmentPlan["kind"]) => { fields: React.ReactNode; body: () => { body: Record<string, unknown> } | { problem: string } } }) {
  const [kind, setKind] = useState(plan.kind);
  const [name, setName] = useState(plan.name);
  const [already, setAlready] = useState(plan.already_invested_minor ? minorToInput(plan.already_invested_minor, plan.currency) : "");
  const [maturity, setMaturity] = useState(plan.maturity_on ?? "");
  const [notes, setNotes] = useState(plan.notes ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const parts = schedule?.(kind);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const prior = already.trim() === "" ? 0 : parseAmount(already, plan.currency);
    if (prior === null || prior < 0) return setError("The amount already invested doesn’t look right. Use digits and one decimal point, or leave it empty.");
    const made = parts?.body() ?? { body: {} };
    if ("problem" in made) return setError(made.problem);
    setBusy(true);
    try {
      await api(`/investments/${plan.id}`, { method: "PATCH", body: { ...made.body, name: name.trim(), kind, notes: notes.trim() || null, maturity_on: maturity || null, already_invested_minor: prior } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save those changes. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      <Segmented label="Type" value={kind} onChange={setKind} options={(["sip", "rd", "fd", "other"] as const).map((k) => ({ value: k, label: KIND_LABEL[k] }))} />
      <Field label="Name"><Input required maxLength={100} data-missing="Name this plan so you can tell it apart." value={name} onChange={(e) => setName(e.target.value)} /></Field>
      {parts?.fields}
      <Field label={`Already invested before this (${plan.currency}, optional)`} hint="What you had put in before the first instalment here."><AmountInput currency={plan.currency} value={already} onChange={(e) => setAlready(e.target.value)} placeholder={minorDigits(plan.currency) === 0 ? "0" : "0.00"} /></Field>
      <Field label="Maturity date (optional)"><DateField value={maturity} onChange={setMaturity} /></Field>
      <Field label="Notes (optional)"><Input maxLength={2000} value={notes} onChange={(e) => setNotes(e.target.value)} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : "Save changes"}</Button>
      <Button type="button" variant="danger" className="w-full" disabled={busy} onClick={onDelete}>Delete plan</Button>
    </form>
  );
}
