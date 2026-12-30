"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, type Account, type Holding, type Loan, type LoanSchedule, type Rule } from "@/lib/api";
import { useApi, useDebounced } from "@/lib/hooks";
import { fmtDate, formatMoney, minorDigits, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { DateField } from "./date-field";
import { useSession } from "./session";
import { Bone } from "./skeletons";
import { AmountInput, Button, ErrorNote, Field, Input, Segmented, Select } from "./ui";

/** Accounts an EMI can be paid from. */
const payers = (accounts: Account[], currency?: string) => accounts.filter((a) => !a.archived && !["investment", "loan", "credit_card"].includes(a.type) && (!currency || a.currency === currency));
const zeros = (cur: string) => (minorDigits(cur) === 0 ? "0" : "0.00");

function PayerField({ label, list, value, onChange }: { label: string; list: Account[]; value: string; onChange: (id: string) => void }) {
  return (
    <Field label={label}>
      <Select required data-missing="Pick the bank account the money comes from." value={value} onChange={(e) => onChange(e.target.value)}>
        <option value="">Choose an account</option>
        {list.map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
      </Select>
    </Field>
  );
}

/** Adds a loan, or changes one from now on. */
export function LoanForm({ loan, accounts, onSaved, onDelete }: { loan?: Loan; accounts: Account[]; onSaved: () => void; onDelete?: () => void }) {
  const { profile, notify } = useSession();
  const rules = useApi<Rule[]>(loan ? null : "/recurring");
  const holdings = useApi<Holding[]>(loan ? null : "/holdings");
  const list = payers(accounts, loan?.currency);
  const [name, setName] = useState(loan?.name ?? "");
  const [from, setFrom] = useState(loan?.from_account_id ?? (list.length === 1 ? list[0].id : ""));
  const cur = loan?.currency ?? list.find((a) => a.id === from)?.currency ?? profile.base_currency;
  const text = (m: number | null | undefined) => (m ? minorToInput(m, cur) : "");
  const [owed, setOwed] = useState(loan ? minorToInput(loan.owed_minor, cur) : "");
  const [rate, setRate] = useState(loan ? String(loan.annual_rate) : "");
  const [by, setBy] = useState<"rate" | "left">("rate");
  const [count, setCount] = useState("");
  const [emi, setEmi] = useState(text(loan?.emi_minor));
  const [next, setNext] = useState(loan?.next_emi_on ?? "");
  const [borrowed, setBorrowed] = useState(text(loan?.borrowed_minor));
  const [notes, setNotes] = useState(loan?.notes ?? "");
  const [usePast, setUsePast] = useState(true);
  const [end, setEnd] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const emiMinor = parseAmount(emi, cur);
  // The same EMI, recorded until now as an ordinary bill, would count twice.
  const same = (rules.data ?? []).filter((r) => r.status !== "ended" && r.kind === "expense" && r.account_id === from && emiMinor !== null && r.amount_minor === emiMinor);
  // EMIs that count as spending until now, although most of each only paid the loan off.
  const past = useApi<{ count: number; first_on: string | null; last_on: string | null }>(!loan && from && emiMinor && emiMinor > 0 && next ? `/loans/past-emis?account_id=${from}&amount_minor=${emiMinor}&next_on=${next}` : null).data;
  const manual = (holdings.data ?? []).filter((h) => h.is_liability && !h.archived && h.class === "loan");

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const owes = parseAmount(owed, cur);
    if (owes === null || (!loan && owes <= 0)) return setError("Enter what you still owe, using digits and one decimal point. The lender’s app or last statement calls it the outstanding principal.");
    const percent = Number(rate.replace(/,/g, ".").replace(/%$/, ""));
    const left = Number(count);
    if (by === "left" && (!Number.isInteger(left) || left < 1)) return setError("Enter how many EMIs are left, as a whole number, for example 36.");
    if (by === "rate" && (!rate.trim() || !Number.isFinite(percent) || percent < 0 || percent > 100)) return setError("Enter the interest rate for a year, for example 8.65. For a loan without interest, enter 0.");
    if (emiMinor === null || emiMinor <= 0) return setError("Enter the amount of one EMI, for example 12,500.00.");
    const took = borrowed.trim() === "" ? null : parseAmount(borrowed, cur);
    if (borrowed.trim() !== "" && (took === null || took <= 0)) return setError("The amount borrowed doesn’t look right. Use digits and one decimal point, or leave it empty.");
    setBusy(true);
    try {
      const body = { name: name.trim(), ...(by === "left" ? { emis_left: left } : { annual_rate: percent }), borrowed_minor: took, notes: notes.trim() || null };
      if (loan) {
        const put = <T,>(key: string, now: T, was: T) => (now === was ? {} : { [key]: now });
        await api(`/loans/${loan.id}`, { method: "PATCH", body: {
          ...body, ...put("owed_minor", owes, loan.owed_minor), ...put("emi_minor", emiMinor, loan.emi_minor),
          ...put("from_account_id", from, loan.from_account_id), ...(next ? put("next_emi_on", next, loan.next_emi_on) : {}),
        } });
      } else {
        await api("/loans", { method: "POST", body: { ...body, owed_minor: owes, emi_minor: emiMinor, next_emi_on: next, from_account_id: from, past_emis: usePast && !!past?.count } });
        if (usePast && past?.count) notify(`${past.count === 1 ? "1 past EMI is now a repayment" : `${past.count} past EMIs are now repayments`} of this loan. Only the interest counts as spending, so your totals for those months are lower.`);
        if (end) for (const r of same) await api(`/recurring/${r.id}`, { method: "DELETE" });
      }
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save the loan. Try again."));
    } finally {
      setBusy(false);
    }
  }

  if (list.length === 0) return <p className="text-sm text-muted">Add a bank account first. An EMI needs an account to come from. <Link href="/accounts" className="font-medium text-brand underline">Go to Accounts</Link></p>;
  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      {!loan && <p className="text-sm text-muted">Start from what you owe today, after the last EMI you paid.</p>}
      <Field label="Name"><Input required data-autofocus={loan ? undefined : true} maxLength={100} data-missing="Name the loan, for example “Home loan” or “Car loan”." value={name} onChange={(e) => setName(e.target.value)} placeholder="Home loan" /></Field>
      <PayerField label="EMI is paid from" list={list} value={from} onChange={setFrom} />
      <Field label={`You still owe (${cur})`} hint={loan ? "Change it to match the lender’s app or statement." : "The outstanding principal today, from the lender’s app or statement."}><AmountInput currency={cur} required data-missing="Enter what you still owe on the loan." value={owed} onChange={(e) => setOwed(e.target.value)} placeholder={zeros(cur)} /></Field>
      {!loan && <Segmented label="What you know about the loan" value={by} onChange={setBy} options={[{ value: "rate", label: "I know the rate" }, { value: "left", label: "I know the EMIs left" }]} />}
      <div className="grid grid-cols-2 gap-3">
        {by === "left" ? <Field label="EMIs left"><Input required inputMode="numeric" autoComplete="off" data-missing="Enter how many EMIs are left. The lender’s app shows the number." value={count} onChange={(e) => setCount(e.target.value)} placeholder="36" /></Field> : <Field label="Interest rate (% a year)"><Input required inputMode="decimal" autoComplete="off" data-missing="Enter the interest rate for a year, for example 8.65." value={rate} onChange={(e) => setRate(e.target.value)} placeholder="8.65" /></Field>}
        <Field label={`One EMI (${cur})`}><AmountInput currency={cur} required data-missing="Enter the amount of one EMI." value={emi} onChange={(e) => setEmi(e.target.value)} placeholder={zeros(cur)} /></Field>
      </div>
      {(!loan || loan.next_emi_on) && <Field label="Next EMI on" hint="It repeats on this day each month."><DateField required data-missing="Choose the date of the next EMI." value={next} onChange={setNext} /></Field>}
      <Field label={`Amount borrowed (${cur}, optional)`} hint="The full loan at the start. It shows how much is paid off."><AmountInput currency={cur} value={borrowed} onChange={(e) => setBorrowed(e.target.value)} placeholder={zeros(cur)} /></Field>
      <Field label="Notes (optional)"><Input maxLength={2000} value={notes} onChange={(e) => setNotes(e.target.value)} placeholder="Loan number, lender…" /></Field>
      {!!past?.count && past.first_on && past.last_on && (
        <label className="flex items-start gap-3 rounded-xl bg-surface-2 px-3 py-2 text-sm"><input type="checkbox" className="mt-0.5 size-5 shrink-0" checked={usePast} onChange={(e) => setUsePast(e.target.checked)} /><span>{past.count === 1 ? `Use the EMI you paid on ${fmtDate(past.last_on, { day: "numeric", month: "short", year: "numeric" })}` : `Use the ${past.count} EMIs you paid from ${fmtDate(past.first_on, { month: "short", year: "numeric" })} to ${fmtDate(past.last_on, { month: "short", year: "numeric" })}`}<span className="block text-xs text-muted">They count fully as spending now. With this, only their interest does. What you owe today stays as you entered it.</span></span></label>
      )}
      {same.length > 0 && (
        <label className="flex items-start gap-3 rounded-xl bg-surface-2 px-3 py-2 text-sm"><input type="checkbox" className="mt-0.5 size-5 shrink-0" checked={end} onChange={(e) => setEnd(e.target.checked)} /><span>End the repeating item “{same[0].payee ?? same[0].category_name ?? "without a name"}”<span className="block text-xs text-muted">It has the same amount and account. If both run, the EMI counts twice.</span></span></label>
      )}
      {manual.length > 0 && <p className="rounded-xl bg-surface-2 px-3 py-2 text-sm">Net worth already has “{manual[0].name}”, which you added by hand. If it is this loan, delete it there, so that it doesn’t count twice.</p>}
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : loan ? "Save changes" : "Add loan"}</Button>
      {onDelete && <Button type="button" variant="danger" className="w-full" disabled={busy} onClick={onDelete}>Delete loan</Button>}
    </form>
  );
}

/** Records a payment on top of the EMIs, or the one that closes the loan. */
export function LoanPayForm({ loan, accounts, onSaved }: { loan: Loan; accounts: Account[]; onSaved: () => void }) {
  const { profile } = useSession();
  const list = payers(accounts, loan.currency);
  const [part, setPart] = useState<"part" | "all">("part");
  const [amount, setAmount] = useState("");
  const [from, setFrom] = useState(list.find((a) => a.id === loan.from_account_id)?.id ?? "");
  const [on, setOn] = useState(todayStr());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const typed = useDebounced(parseAmount(amount, loan.currency) ?? 0);
  const saves = useApi<LoanSchedule>(part === "part" && loan.next_emi_on && typed > 0 && typed < loan.owed_minor ? `/loans/${loan.id}/schedule?once_minor=${typed}` : null).data;

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, loan.currency);
    if (minor === null || minor <= 0) return setError("Enter the amount you paid, using digits and one decimal point.");
    setBusy(true);
    try {
      await api(`/loans/${loan.id}/pay`, { method: "POST", body: { amount_minor: minor, from_account_id: from, on, close: part === "all" } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t record that payment. Try again."));
    } finally {
      setBusy(false);
    }
  }
  return (
    <form onSubmit={submit} noValidate className="grid grid-cols-1 gap-4">
      <p className="text-sm text-muted">You owe {formatMoney(loan.owed_minor, loan.currency, profile.locale)}. The EMI stays the same, so an extra payment ends the loan sooner.</p>
      <Segmented label="What it does" value={part} onChange={setPart} options={[{ value: "part", label: "Lowers the loan" }, { value: "all", label: "It closes the loan" }]} />
      <Field label={`Amount paid (${loan.currency})`} hint={part === "all" ? "The full amount the lender asked for. What is above the loan counts as interest and charges." : undefined}><AmountInput currency={loan.currency} required data-autofocus data-missing="Enter the amount you paid." value={amount} onChange={(e) => setAmount(e.target.value)} placeholder={zeros(loan.currency)} /></Field>
      {saves && <p role="status" className="rounded-xl bg-surface-2 px-3 py-2 text-sm">{saves.emis_saved > 0 && <>{saves.emis_saved === 1 ? "1 EMI less" : `${saves.emis_saved} EMIs less`}, and </>}{formatMoney(saves.interest_saved_minor, loan.currency, profile.locale)} less interest.</p>}
      <PayerField label="Paid from" list={list} value={from} onChange={setFrom} />
      <Field label="Paid on" hint="If your transactions already show it, we use that entry and don’t add a second one."><DateField required data-missing="Choose the day you paid." value={on} onChange={setOn} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : "Record payment"}</Button>
    </form>
  );
}

/** The EMIs to come, and what paying more each month would save. */
export function LoanPlan({ loan }: { loan: Loan }) {
  const { profile } = useSession();
  const [extra, setExtra] = useState("");
  const [all, setAll] = useState(false);
  const minor = useDebounced(extra.trim() === "" ? 0 : parseAmount(extra, loan.currency) ?? 0);
  const { data, error } = useApi<LoanSchedule>(`/loans/${loan.id}/schedule?extra_minor=${minor}`);
  const fmt = (m: number) => formatMoney(m, loan.currency, profile.locale);
  // Four columns fit a phone without the decimals. Nothing is recorded from here.
  const whole = (m: number) => { const unit = 10 ** minorDigits(loan.currency); return new Intl.NumberFormat(profile.locale, { maximumFractionDigits: 0 }).format(m / unit); };
  const items = data ? (all ? data.items : data.items.slice(0, 12)) : [];
  const last = data?.items.at(-1);
  return (
    <div className="grid grid-cols-1 gap-4">
      <Field label={`What if you pay more each month? (${loan.currency})`} hint="This only shows the effect. It changes nothing."><AmountInput currency={loan.currency} value={extra} onChange={(e) => setExtra(e.target.value)} placeholder={zeros(loan.currency)} /></Field>
      <ErrorNote message={error} />
      {!data && !error && <Bone className="h-40 w-full" />}
      {data && last && (
        <>
          <div role="status" className="rounded-xl bg-surface-2 px-3 py-2 text-sm">
            <p>Ends in {fmtDate(last.on, { month: "long", year: "numeric" })}, after {data.items.length === 1 ? "1 more EMI" : `${data.items.length} more EMIs`}. Interest still to pay: <span className="font-medium">{fmt(data.interest_minor)}</span>.</p>
            {minor > 0 && <p className="mt-1 text-income">{data.emis_saved === 0 ? "No EMI less" : data.emis_saved === 1 ? "1 EMI less" : `${data.emis_saved} EMIs less`}, and {fmt(data.interest_saved_minor)} less interest.</p>}
          </div>
          <table className="w-full text-sm">
            <thead className="text-xs text-muted"><tr><th className="py-1 text-left font-medium">Date</th><th className="py-1 text-right font-medium">EMI</th><th className="py-1 text-right font-medium">Interest</th><th className="py-1 text-right font-medium">Still owed</th></tr></thead>
            <tbody className="tabular divide-y divide-border">
              {items.map((i) => <tr key={i.on}><td className="py-2">{fmtDate(i.on, { day: "numeric", month: "short", year: "2-digit" })}</td><td className="py-2 pl-2 text-right">{whole(i.pays_minor)}</td><td className="py-2 pl-2 text-right">{whole(i.interest_minor)}</td><td className="py-2 pl-2 text-right">{whole(i.left_minor)}</td></tr>)}
            </tbody>
          </table>
          {data.items.length > 12 && <Button variant="soft" onClick={() => setAll((v) => !v)}>{all ? "Show the first 12" : `Show all ${data.items.length}`}</Button>}
        </>
      )}
      <p className="text-xs text-muted">Your lender can round differently or change the rate. Correct “You still owe” in Edit when the numbers differ.</p>
    </div>
  );
}
