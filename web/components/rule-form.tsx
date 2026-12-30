"use client";
import { useState } from "react";
import { api, inUse, type Account, type Category } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { httpUrl, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { categoryOptions } from "./txn-form";
import { DateField } from "./date-field";
import { RemindField } from "./schedule-fields";
import { AmountInput, Button, ErrorNote, Field, Input, Segmented, Select } from "./ui";
import { FormSkeleton } from "@/components/skeletons";

export function RuleForm({ subscription, onSaved }: { subscription?: boolean; onSaved: () => void }) {
  const accounts = useApi<Account[]>("/accounts");
  const categories = useApi<Category[]>("/categories");
  const [kind, setKind] = useState<"expense" | "income" | "transfer">("expense");
  const [service, setService] = useState("");
  const [amount, setAmount] = useState("");
  const [accountId, setAccountId] = useState("");
  const [toAccountId, setToAccountId] = useState("");
  const [categoryId, setCategoryId] = useState("");
  const [payee, setPayee] = useState("");
  const [frequency, setFrequency] = useState("monthly");
  const [interval, setIntervalN] = useState("1");
  const [startOn, setStartOn] = useState(todayStr());
  const [endMode, setEndMode] = useState<"never" | "date" | "count">("never");
  const [endOn, setEndOn] = useState("");
  const [maxOcc, setMaxOcc] = useState("12");
  const [lastDay, setLastDay] = useState(false);
  const [mode, setMode] = useState<"auto_post" | "confirm">(subscription ? "auto_post" : "confirm");
  const [variable, setVariable] = useState(false);
  const [trialEnds, setTrialEnds] = useState("");
  const [cancelUrl, setCancelUrl] = useState("");
  const [remind, setRemind] = useState("3");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  if (!accounts.data || !categories.data) return <FormSkeleton />;
  const accs = accounts.data.filter(inUse);
  if (accs.length === 0) return <p className="py-6 text-center text-sm text-muted">Create an account first.</p>;
  const acctId = accountId || (accs.find((a) => a.type !== "investment" && a.type !== "loan") ?? accs[0]).id;
  const acct = accs.find((a) => a.id === acctId)!;
  // The destination can never equal the source: fall back to the first other account when they collide.
  const toId = toAccountId && toAccountId !== acctId && accs.some((a) => a.id === toAccountId) ? toAccountId : (accs.find((a) => a.id !== acctId)?.id ?? "");
  const k = subscription ? "expense" : kind;
  // A regular credit on a card (cashback, say) reduces spending, so it takes a spending category.
  const catKindFor = (a: Account) => (k === "income" && a.type !== "credit_card" ? "income" : "expense");
  const groups = k === "transfer" ? [] : categoryOptions(categories.data, catKindFor(acct));

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, acct.currency);
    if (minor === null) return setError("That doesn’t look like a number. Use digits and one decimal point, for example 649.00.");
    if (minor <= 0) return setError("A payment of zero won’t ever move a balance. Enter the amount you actually pay.");
    if (k === "transfer" && !toId) return setError("A transfer needs two accounts, and you only have one. Add another account first.");
    if (cancelUrl.trim() && !httpUrl(cancelUrl)) return setError("That cancellation link needs to start with http:// or https:// so it opens as a real web page.");
    if (subscription && !service.trim()) return setError("Which service is this? Add a name such as Netflix or iCloud so you can spot it later.");
    setBusy(true);
    try {
      const body = {
        kind: k,
        amount_minor: minor,
        account_id: acctId,
        to_account_id: k === "transfer" ? toId : null,
        category_id: k === "transfer" ? null : categoryId || null,
        payee: payee || null,
        frequency,
        interval_n: Number(interval) || 1,
        last_day_of_month: frequency === "monthly" && lastDay,
        start_on: startOn,
        end_on: endMode === "date" && endOn ? endOn : null,
        max_occurrences: endMode === "count" ? Number(maxOcc) || null : null,
        mode: variable ? "confirm" : mode,
        variable,
        remind_days: subscription || k === "income" ? undefined : Number(remind) || 0,
        subscription: subscription
          ? { service_name: service, trial_ends_on: trialEnds || null, cancel_url: cancelUrl.trim() || null, remind_days_before: Number(remind) || 3 }
          : null,
      };
      await api(subscription ? "/subscriptions" : "/recurring", { method: "POST", body });
      onSaved();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not save");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="space-y-4">
      {!subscription && (
        <Segmented label="Type" value={kind} onChange={(v) => { setKind(v); setCategoryId(""); }} options={[{ value: "expense", label: "Expense" }, { value: "income", label: "Income" }, { value: "transfer", label: "Transfer" }]} />
      )}
      {subscription && (
        <Field label="Service name"><Input required data-autofocus data-missing="Which service is this? Add a name such as Netflix or iCloud so you can spot it later." value={service} onChange={(e) => setService(e.target.value)} placeholder="Netflix, iCloud, Gym…" /></Field>
      )}
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field label={`Amount (${acct.currency})`}><AmountInput currency={acct.currency} required data-missing="Enter what each payment costs. If the price varies, use your best estimate and adjust when it posts." value={amount} onChange={(e) => setAmount(e.target.value)} placeholder="0.00" /></Field>
        <Field label={k === "transfer" ? "From account" : subscription ? "Paid from" : "Account"}>
          <Select value={acctId} onChange={(e) => { const next = accs.find((a) => a.id === e.target.value); if (next && catKindFor(next) !== catKindFor(acct)) setCategoryId(""); setAccountId(e.target.value); }}>{accs.filter((a) => k === "transfer" || (a.type !== "investment" && a.type !== "loan") || a.id === acctId).map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</Select>
        </Field>
        {k === "transfer" ? (
          <Field label="To account">
            <Select value={toId} onChange={(e) => setToAccountId(e.target.value)}>{accs.filter((a) => a.id !== acctId).map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</Select>
          </Field>
        ) : (
          <Field label="Category">
            <Select value={categoryId} onChange={(e) => setCategoryId(e.target.value)}>
              <option value="">Uncategorized</option>
              {groups.map(({ parent, children }) =>
                children.length === 0 ? (
                  <option key={parent.id} value={parent.id}>{parent.name}</option>
                ) : (
                  <optgroup key={parent.id} label={parent.name}>
                    <option value={parent.id}>{parent.name} (general)</option>
                    {children.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
                  </optgroup>
                ),
              )}
            </Select>
          </Field>
        )}
        {!subscription && <Field label="Payee / name"><Input value={payee} onChange={(e) => setPayee(e.target.value)} placeholder="Rent, Salary…" /></Field>}
      </div>

      <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
        <Field label="Repeats">
          <Select value={frequency} onChange={(e) => setFrequency(e.target.value)}>
            <option value="daily">Daily</option>
            <option value="weekly">Weekly</option>
            <option value="monthly">Monthly</option>
            <option value="yearly">Yearly</option>
          </Select>
        </Field>
        <Field label="Every" hint={`${frequency === "daily" ? "days" : frequency === "weekly" ? "weeks" : frequency === "monthly" ? "months (3 = quarterly)" : "years"}`}>
          <Input type="number" min={1} max={365} data-range="Repeat every 1 to 365 units. For example, every 2 weeks or every 3 months." data-mismatch="Enter a whole number for how often this repeats." value={interval} onChange={(e) => setIntervalN(e.target.value)} />
        </Field>
        <Field label="First date" hint={startOn && startOn < todayStr() ? "Payments older than the first transaction of the account do not change its balance." : undefined}><DateField required data-missing="Choose when the first payment is due." value={startOn} onChange={setStartOn} /></Field>
      </div>
      {frequency === "monthly" && (
        <label className="flex items-center gap-2 text-sm">
          <input type="checkbox" checked={lastDay} onChange={(e) => setLastDay(e.target.checked)} className="size-5" />
          Always the last day of the month
        </label>
      )}
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field label="Ends">
          <Select value={endMode} onChange={(e) => setEndMode(e.target.value as typeof endMode)}>
            <option value="never">Never</option>
            <option value="date">On a date</option>
            <option value="count">After a number of times</option>
          </Select>
        </Field>
        {endMode === "date" && <Field label="End date"><DateField required data-missing="Choose the last date, or switch the end option to “Never”." value={endOn} onChange={setEndOn} /></Field>}
        {endMode === "count" && <Field label="Occurrences"><Input type="number" min={1} data-range="Enter at least 1 occurrence, or switch the end option to “Never”." value={maxOcc} onChange={(e) => setMaxOcc(e.target.value)} /></Field>}
      </div>
      {!subscription && k === "expense" && (
        <label className="flex items-start gap-3 text-sm"><input type="checkbox" className="mt-0.5 size-5" checked={variable} onChange={(e) => setVariable(e.target.checked)} /><span>The amount changes each time<span className="block text-xs text-muted">Electricity, water, a card bill. This amount is an estimate, and you’ll be asked for the real figure when it’s due.</span></span></label>
      )}
      {!variable && <Field group label="When it comes due" hint={mode === "auto_post" ? "A transaction is recorded automatically on the due date." : "It appears in Upcoming and waits for you to confirm, change the amount, or skip."}>
        <Segmented label="Mode" value={mode} onChange={setMode} options={[{ value: "auto_post", label: "Post automatically" }, { value: "confirm", label: "Ask me first" }]} />
      </Field>}
      {!subscription && k !== "income" && (frequency === "monthly" || frequency === "yearly") && <RemindField value={remind} onChange={setRemind} />}
      {subscription && (
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <Field label="Free trial ends (optional)"><DateField value={trialEnds} onChange={setTrialEnds} /></Field>
          <Field label="Remind me (days before)"><Input type="number" min={0} max={60} data-range="Reminders can go out 0 to 60 days ahead. Use 0 for the day itself." value={remind} onChange={(e) => setRemind(e.target.value)} /></Field>
          <Field label="Cancellation link (optional)"><Input type="url" data-mismatch="That doesn’t look like a web address. Paste the full link, starting with https://." value={cancelUrl} onChange={(e) => setCancelUrl(e.target.value)} placeholder="https://" /></Field>
        </div>
      )}
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">{busy ? "Saving…" : subscription ? "Add subscription" : "Create recurring"}</Button>
    </form>
  );
}
