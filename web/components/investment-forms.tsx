"use client";
import { useState } from "react";
import { api, errMsg, inUse, type Account, type FoundDeposit, type InvestmentPlan, type Rule } from "@/lib/api";
import { useFresh } from "@/lib/hooks";
import { fmtDate, formatMoney, minorDigits, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { DateField } from "./date-field";
import { useSession } from "./session";
import { FormSkeleton } from "./skeletons";
import { LifeFields, RepeatFields, ScheduleFields, ScopeNote, scheduleBody, useSchedule, type Scope } from "./schedule-fields";
import { AmountInput, Button, ErrorNote, Field, Input, Segmented, Select } from "./ui";

export const KIND_LABEL: Record<string, string> = { sip: "SIP", rd: "RD", fd: "FD", other: "Other" };

/** Start a new SIP, RD, FD or similar plan. Its investment account is created for you. */
export function NewPlanForm({ accounts, deposit, onSaved }: { accounts: Account[]; deposit?: FoundDeposit; onSaved: () => void }) {
  const { notify, profile } = useSession();
  const sources = accounts.filter((a) => inUse(a) && a.type !== "investment" && a.type !== "loan");
  const [kind, setKind] = useState<"sip" | "rd" | "fd" | "other">(deposit ? "fd" : "sip");
  const [name, setName] = useState(deposit ? `FD ${fmtDate(deposit.opened_on, { month: "short", year: "numeric" })}` : "");
  const [from, setFrom] = useState(deposit?.account_id ?? (sources.length === 1 ? sources[0].id : ""));
  const [amount, setAmount] = useState(deposit ? minorToInput(deposit.amount_minor, deposit.currency) : "");
  const [place, setPlace] = useState("");
  const [back, setBack] = useState(deposit?.back_minor != null);
  const [frequency, setFrequency] = useState("monthly");
  const [interval, setIntervalN] = useState("1");
  const [startOn, setStartOn] = useState(deposit?.opened_on ?? todayStr());
  const [endOn, setEndOn] = useState("");
  const [maturity, setMaturity] = useState("");
  const [already, setAlready] = useState("");
  const [notes, setNotes] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const acct = sources.find((a) => a.id === from);
  const cur = acct?.currency ?? "INR";
  const fd = kind === "fd";
  // Accounts the user made for an investment before there was a plan for it.
  const places = deposit ? [] : accounts.filter((a) => inUse(a) && a.type === "investment" && !a.belongs_to && a.currency === cur);
  const into = places.some((a) => a.id === place) ? place : "";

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
      const made = await api<InvestmentPlan>("/investments", {
        method: "POST",
        body: {
          kind, name: name.trim(), from_account_id: acct.id, amount_minor: minor, frequency: fd ? undefined : frequency, interval_n: fd ? undefined : Number(interval) || 1, start_on: startOn,
          end_on: fd ? undefined : endOn || undefined, maturity_on: maturity || undefined, notes: notes.trim() || undefined, already_invested_minor: into ? undefined : prior || undefined, account_id: into || undefined,
        },
      });
      if (deposit && back) {
        try {
          await api(`/investments/${made.id}/withdraw`, { method: "POST", body: { to_account_id: deposit.back_account_id, amount_minor: deposit.back_minor, on: deposit.back_on, close: true } });
        } catch (err) {
          notify(`${made.name} was added, but not the money that came back. ${errMsg(err, "Choose Withdraw on the plan to record it.")}`);
        }
      }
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
      {deposit
        ? <p className="text-sm text-muted">The payment on your statement becomes this deposit and stops counting as spending. Your bank balance doesn’t change.</p>
        : <Segmented label="Type" value={kind} onChange={setKind} options={(["sip", "rd", "fd", "other"] as const).map((k) => ({ value: k, label: KIND_LABEL[k] }))} />}
      <Field label="Name"><Input required data-autofocus maxLength={100} data-missing="Name this plan so you can tell it apart, for example “Axis Bluechip SIP” or “HDFC FD 1 year”." value={name} onChange={(e) => setName(e.target.value)} placeholder={fd ? "HDFC FD 1 year" : "Axis Bluechip SIP"} /></Field>
      <Field label="Paid from">
        <Select required data-missing="Pick the account the money comes out of." value={from} onChange={(e) => setFrom(e.target.value)}>
          <option value="">Choose an account</option>
          {sources.map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
        </Select>
      </Field>
      {places.length > 0 && (
        <Field label="Its investment account" hint="If your transfers already go to one of your accounts, choose it. The plan then uses those transfers and does not count them twice.">
          <Select value={into} onChange={(e) => setPlace(e.target.value)}>
            <option value="">Make a new one</option>
            {places.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
          </Select>
        </Field>
      )}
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
      {!into && <Field label={`Already invested before this (${cur}, optional)`} hint="What you had put in before the first instalment you add here."><AmountInput currency={cur} value={already} onChange={(e) => setAlready(e.target.value)} placeholder={minorDigits(cur) === 0 ? "0" : "0.00"} /></Field>}
      <Field label="Notes (optional)"><Input maxLength={2000} value={notes} onChange={(e) => setNotes(e.target.value)} /></Field>
      {deposit?.back_minor != null && deposit.back_on && (
        <label className="flex min-h-11 items-start gap-3 rounded-xl bg-surface-2 px-3 py-2 text-sm">
          <input type="checkbox" className="mt-0.5 size-5 shrink-0" checked={back} onChange={(e) => setBack(e.target.checked)} />
          <span>It came back on {fmtDate(deposit.back_on, { day: "numeric", month: "short", year: "numeric" })}: {formatMoney(deposit.back_minor, deposit.currency, profile.locale)}<span className="block text-xs text-muted">Only what is above the deposit counts as income.</span></span>
        </label>
      )}
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Creating…" : deposit ? "Add this deposit" : "Create plan"}</Button>
    </form>
  );
}

/** Records money that came back from a plan: all of it when it matures or is sold, or a part. */
export function WithdrawForm({ plan, accounts, onSaved }: { plan: InvestmentPlan; accounts: Account[]; onSaved: () => void }) {
  const { profile } = useSession();
  const places = accounts.filter((a) => inUse(a) && a.type !== "investment" && a.type !== "loan" && a.type !== "credit_card" && a.currency === plan.currency);
  const deposit = plan.kind === "fd" || plan.kind === "rd";
  const [part, setPart] = useState<"all" | "part">("all");
  const [to, setTo] = useState(places.find((a) => a.id === plan.from_account_id)?.id ?? (places.length === 1 ? places[0].id : ""));
  const [amount, setAmount] = useState("");
  const [on, setOn] = useState(plan.maturity_on && plan.maturity_on < todayStr() ? plan.maturity_on : todayStr());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const minor = parseAmount(amount, plan.currency);
  const earned = minor === null ? 0 : minor - plan.invested_minor;
  const fmt = (m: number) => formatMoney(m, plan.currency, profile.locale);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    if (minor === null || minor <= 0) return setError("Enter the amount that reached your account, using digits and one decimal point, for example 1,07,000.00.");
    setBusy(true);
    try {
      await api(`/investments/${plan.id}/withdraw`, { method: "POST", body: { to_account_id: to, amount_minor: minor, on, close: part === "all" } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t record that. Try again."));
    } finally {
      setBusy(false);
    }
  }

  if (places.length === 0) return <p className="text-sm text-muted">Add a bank or cash account in {plan.currency} first. The money needs an account to go to.</p>;
  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      <p className="text-sm text-muted">You have put {fmt(plan.invested_minor)} into {plan.name}. Enter what your bank received.</p>
      <Segmented label="How much came back" value={part} onChange={setPart} options={[{ value: "all", label: "All of it" }, { value: "part", label: "A part" }]} />
      <Field label={`Amount received (${plan.currency})`} hint={deposit ? "With the interest, after any tax the bank took." : "With any growth, after charges."}>
        <AmountInput currency={plan.currency} required data-autofocus data-missing="Enter the amount that reached your account." value={amount} onChange={(e) => setAmount(e.target.value)} placeholder={minorDigits(plan.currency) === 0 ? "0" : "0.00"} />
      </Field>
      <Field label="Received in">
        <Select required data-missing="Pick the account that received the money." value={to} onChange={(e) => setTo(e.target.value)}>
          <option value="">Choose an account</option>
          {places.map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
        </Select>
      </Field>
      <Field label="Received on" hint="If your statement already shows this money, we use that entry and don’t add a second one."><DateField required data-missing="Choose the day the money arrived." value={on} onChange={setOn} /></Field>
      {minor !== null && minor > 0 && (earned > 0 || part === "all") && (
        <p role="status" className="rounded-xl bg-surface-2 px-3 py-2 text-sm">
          {earned > 0 ? <>{fmt(earned)} is {deposit ? "interest" : "profit"} and counts as income. The rest is your own money.</>
            : earned < 0 ? <>{fmt(-earned)} less than you put in. It counts as a loss.</>
            : <>This is exactly what you put in, so nothing counts as income.</>}
        </p>
      )}
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : part === "all" ? "Record and close the plan" : "Record"}</Button>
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
