"use client";
import { useState } from "react";
import { api, errMsg, type Repeats, type Suggestion } from "@/lib/api";
import { useFresh } from "@/lib/hooks";
import { fmtDate, formatMoney, minorDigits, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { DateField } from "./date-field";
import { RepeatFields } from "./schedule-fields";
import { useSession } from "./session";
import { FormSkeleton } from "./skeletons";
import { AmountInput, Button, ErrorNote, Field, Input, Money, Segmented, Select } from "./ui";

const EVERY: Record<string, string> = { daily: "every day", weekly: "every week", monthly: "every month", yearly: "every year" };
const UNITS: Record<string, string> = { daily: "days", weekly: "weeks", monthly: "months", yearly: "years" };
export const cadence = (s: Suggestion) => (s.interval_n === 1 ? EVERY[s.frequency] : `every ${s.interval_n} ${UNITS[s.frequency]}`);
const long = (d: string) => fmtDate(d, { month: "short", day: "numeric", year: "numeric" });

export type SaveAs = "subscription" | "regular" | "sip" | "rd" | "other";
const SAVE_AS: { value: SaveAs; label: string }[] = [
  { value: "subscription", label: "Subscription" },
  { value: "regular", label: "Regular payment (rent, bill, EMI)" },
  { value: "sip", label: "SIP" },
  { value: "rd", label: "RD (recurring deposit)" },
  { value: "other", label: "Other investment" },
];

/**
 * Makes a payment that is already recorded into a subscription, a regular item or an investment, running or ended. The
 * payments that belong with it become its history. Every place that offers this uses this form.
 */
export function RepeatForm({ txnId, start, usual = "subscription", onDone }: { txnId: string; start?: Suggestion; usual?: SaveAs; onDone: () => void }) {
  const [rhythm, setRhythm] = useState(start ? { frequency: start.frequency as string, interval: String(start.interval_n) } : null);
  const every = Number(rhythm?.interval);
  // While the number is being typed, stay with the last one that made sense.
  const [asked, setAsked] = useState(rhythm);
  const { data, error } = useFresh<Repeats>(`/transactions/${txnId}/repeats${asked ? `?frequency=${asked.frequency}&interval_n=${asked.interval}` : ""}`);
  if (error) return <ErrorNote message={error} />;
  if (!data) return <FormSkeleton />;
  const shown = rhythm ?? { frequency: data.found.frequency as string, interval: String(data.found.interval_n) };
  const there = data.existing.find((x) => x.same);
  if (there) return <AddToExisting txnId={txnId} found={data.found} there={there} onDone={onDone} />;
  return (
    <Loaded
      {...data}
      // Rent or a bill already has its category. A subscription is a service, such as Netflix.
      usual={start?.service ? "subscription" : start?.category_id && usual === "subscription" ? "regular" : usual}
      onDone={onDone}
      settled={!rhythm || (rhythm.frequency === data.found.frequency && every === data.found.interval_n)}
      rhythm={
        <RepeatFields daily frequency={shown.frequency} interval={shown.interval} onChange={(p) => {
          const next = { ...shown, ...p };
          setRhythm(next);
          const n = Number(next.interval);
          if (Number.isInteger(n) && n >= 1 && n <= 365) setAsked(next);
        }} />
      }
    />
  );
}

/** It is tracked already, so these payments join it. A second one would record every payment twice. */
function AddToExisting({ txnId, found, there, onDone }: { txnId: string; found: Suggestion; there: Repeats["existing"][number]; onDone: () => void }) {
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const many = found.dates.length > 1;
  async function add() {
    setBusy(true);
    try {
      await api(`/transactions/${txnId}/repeats`, { method: "POST", body: { rule_id: there.rule_id } });
      onDone();
    } catch (e) {
      setError(errMsg(e, "Couldn’t add it. Try again."));
      setBusy(false);
    }
  }
  return (
    <div className="grid grid-cols-1 gap-4">
      <p className="text-sm">You already track <span className="font-semibold">{there.name || "this"}</span> at <Money minor={there.amount_minor} currency={there.currency} className="font-semibold" />.</p>
      <p className="text-sm text-muted">{many ? `${found.dates.length} payments, from ${long(found.first_on)} to ${long(found.last_on)}, are not part of it yet.` : `The payment on ${long(found.last_on)} is not part of it yet.`} No amounts or balances change when you add {many ? "them" : "it"}.</p>
      <ErrorNote message={error} />
      <Button className="w-full" disabled={busy} onClick={add}>{busy ? "Adding…" : many ? `Add these ${found.dates.length} payments to it` : "Add this payment to it"}</Button>
    </div>
  );
}

function Loaded({ found: s, related, existing, usual, settled, rhythm, onDone }: Repeats & { usual: SaveAs; settled: boolean; rhythm: React.ReactNode; onDone: () => void }) {
  const { profile, notify } = useSession();
  const income = s.kind === "income";
  const [as, setAs] = useState<SaveAs>(income ? "regular" : s.investment ?? usual);
  const [name, setName] = useState(s.payee);
  // Null until the user says: then what was found is shown, and follows a change of rhythm.
  const [answer, setAnswer] = useState<"yes" | "no" | null>(null);
  const [lastOn, setLastOn] = useState<string | null>(null);
  const [nextOn, setNextOn] = useState<string | null>(null);
  const [already, setAlready] = useState("");
  const [left, setLeft] = useState<string[]>([]);
  // Ending something is only ticked beforehand when it is plainly the same service and wasn’t paid since the new price began.
  const [keep, setKeep] = useState(() => existing.filter((x) => x.name.trim().toLowerCase() !== s.payee.toLowerCase() || x.close_on >= s.first_on).map((x) => x.rule_id));
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const invest = as === "sip" || as === "rd" || as === "other";
  // A newer price for the same thing means this one is over.
  const going = answer ?? (s.lapsed || related.some((r) => r.first_on > s.last_on) ? "no" : "yes");
  const last = lastOn ?? s.last_on;
  const next = nextOn ?? s.next_on;
  // The price from before is still running: ending it stops it from being recorded next to the new one.
  const old = invest || going === "no" ? [] : existing;
  const others = invest ? [] : related.filter((r) => !left.includes(r.transaction_id));
  /** An earlier price ended when the next one began. */
  const over = (r: Suggestion) => r.lapsed || r.last_on < s.first_on;
  const mine = going === "no" ? s.dates.filter((d) => d <= last) : s.dates;

  async function create(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    if (going === "no" && last > todayStr()) return setError("The last payment can’t be in the future.");
    if (going === "no" && mine.length === 0) return setError(`The last payment can’t be before the first one found, on ${long(s.first_on)}.`);
    if (going === "yes" && next < todayStr()) return setError("The next payment can’t be in the past. If you no longer pay it, choose “No, it ended”.");
    const prior = !invest || already.trim() === "" ? 0 : parseAmount(already, s.currency);
    if (prior === null || prior < 0) return setError("The amount already invested doesn’t look right. Use digits and one decimal point, or leave it empty.");
    const save = (x: Suggestion, ended: string | null, from: string) => {
      const rule = {
        kind: x.kind, amount_minor: x.amount_minor, account_id: x.account_id, category_id: x.category_id, frequency: x.frequency, interval_n: x.interval_n,
        start_on: from, from_transaction: x.transaction_id, ended_on: ended,
      };
      // One that seems to have stopped asks before recording anything, so it can’t fill the records with payments nobody made.
      return as === "subscription"
        ? api("/subscriptions", { method: "POST", body: { ...rule, mode: x.lapsed ? "confirm" : "auto_post", subscription: { service_name: name.trim() } } })
        : api("/recurring", { method: "POST", body: { ...rule, payee: name.trim(), mode: "confirm" } });
    };
    const ended = going === "no" ? last : null;
    setBusy(true);
    try {
      if (invest) {
        await api("/investments", {
          method: "POST",
          body: {
            kind: as, name: name.trim(), from_account_id: s.account_id, amount_minor: s.amount_minor, frequency: s.frequency, interval_n: s.interval_n, start_on: next,
            already_invested_minor: prior || undefined, from_past_payments: true, from_transaction: s.transaction_id, ended: going === "no", ended_on: ended,
          },
        });
      } else {
        await save(s, ended, next);
        for (const x of old.filter((x) => !keep.includes(x.rule_id))) {
          try {
            await api(`/recurring/${x.rule_id}`, { method: "PATCH", body: { closed_on: x.close_on } });
          } catch (err) {
            notify(`${name.trim()} was saved, but the one at ${formatMoney(x.amount_minor, x.currency, profile.locale)} is still running. ${errMsg(err, "Edit it and choose “No, it ended”.")}`);
          }
        }
        for (const r of others) {
          try {
            await save(r, over(r) ? r.last_on : null, r.next_on);
          } catch (err) {
            notify(`${name.trim()} was saved, but not the one at ${formatMoney(r.amount_minor, r.currency, profile.locale)}. ${errMsg(err, "Open that payment and try again.")}`);
          }
        }
      }
      onDone();
    } catch (err) {
      setError(errMsg(err, "Couldn’t add it. Try again."));
    } finally {
      setBusy(false);
    }
  }

  const question = income ? "Do you still receive it?" : invest ? "Are you still paying into it?" : "Do you still pay it?";
  const one = mine.length === 1;
  const count = one ? "The payment found" : `The ${mine.length} payments found`;
  return (
    <form onSubmit={create} noValidate className="grid grid-cols-1 gap-4">
      <div className="rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
        <p><Money minor={s.amount_minor} currency={s.currency} className="font-semibold text-fg" /> {cadence(s)} {income ? "into" : "from"} {s.account_name}</p>
        <p className="mt-1 text-xs">{s.dates.length === 1 ? "Found one payment: " : `Found ${s.dates.length} payments: `}{s.dates.length > 6 ? `${s.dates.slice(0, 2).map(long).join(", ")} … ${s.dates.slice(-3).map(long).join(", ")}` : s.dates.map(long).join(", ")}</p>
      </div>
      {!income && (
        <Field label="What is it?">
          <Select value={as} onChange={(e) => { setAs(e.target.value as SaveAs); setError(null); }}>
            {SAVE_AS.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
          </Select>
        </Field>
      )}
      <Field label="Name" hint="Rename it if the bank’s text is hard to read."><Input required data-missing={invest ? "Name this plan so you can tell it apart, for example “Axis Bluechip SIP”." : "Who or what is this for? Add a name such as Netflix or House rent."} maxLength={100} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      {rhythm}
      <Field group label={question}><Segmented label={question} value={going} onChange={setAnswer} options={[{ value: "yes", label: "Yes, still running" }, { value: "no", label: "No, it ended" }]} /></Field>
      {going === "yes"
        ? <Field label="Next payment"><DateField required data-missing="Choose the date of the next one." value={next} onChange={setNextOn} /></Field>
        : <Field label="Last payment on" hint="Payments after this day are left as ordinary transactions."><DateField required data-missing="Choose the day of the last payment." value={last} onChange={setLastOn} /></Field>}
      {invest && (
        <Field label={`Invested before ${long(s.first_on)} (${s.currency}, optional)`} hint="What you had put in before the first payment found here.">
          <AmountInput currency={s.currency} value={already} onChange={(e) => setAlready(e.target.value)} placeholder={minorDigits(s.currency) === 0 ? "0" : "0.00"} />
        </Field>
      )}
      {old.length > 0 && (
        <fieldset className="rounded-xl border border-border px-3 pb-2">
          <legend className="px-1 text-xs font-medium text-muted">Still running at another price</legend>
          {old.map((x) => (
            <label key={x.rule_id} className="flex min-h-11 items-start gap-3 py-2 text-sm">
              <input type="checkbox" className="mt-0.5 size-5 shrink-0" checked={!keep.includes(x.rule_id)} onChange={(e) => setKeep(e.target.checked ? keep.filter((k) => k !== x.rule_id) : [...keep, x.rule_id])} />
              <span>
                End {x.name} at <Money minor={x.amount_minor} currency={x.currency} className="font-semibold" />
                <span className="block text-xs text-muted">Last payment on {long(x.close_on)}. Leave this off if you pay for both.</span>
              </span>
            </label>
          ))}
        </fieldset>
      )}
      {!invest && related.length > 0 && (
        <fieldset className="rounded-xl border border-border px-3 pb-2">
          <legend className="px-1 text-xs font-medium text-muted">Same service, different price</legend>
          {related.map((r) => (
            <label key={r.transaction_id} className="flex min-h-11 items-start gap-3 py-2 text-sm">
              <input type="checkbox" className="mt-0.5 size-5 shrink-0" checked={!left.includes(r.transaction_id)} onChange={(e) => setLeft(e.target.checked ? left.filter((x) => x !== r.transaction_id) : [...left, r.transaction_id])} />
              <span>
                Also save <Money minor={r.amount_minor} currency={r.currency} className="font-semibold" /> {cadence(r)} {over(r) ? "as ended" : "as running"}
                <span className="block text-xs text-muted">{r.dates.length === 1 ? `Paid once, on ${long(r.last_on)}` : `${r.dates.length} payments, ${long(r.first_on)} to ${long(r.last_on)}`}{!over(r) && `. Next around ${long(r.next_on)}`}</span>
              </span>
            </label>
          ))}
        </fieldset>
      )}
      <p className="text-xs text-muted">
        {invest
          ? `${count} ${one ? "moves into this plan and stops" : "move into this plan and stop"} counting as spending. Your bank balance doesn’t change.`
          : `${count} ${one ? "becomes" : "become"} its history. No amounts or balances change.`}{" "}
        {going === "no" ? "Nothing more is scheduled." : invest || (as === "subscription" && !s.lapsed) ? "Later ones are added automatically when they are due." : "You’ll be asked to confirm each later one."}
      </p>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy || !settled}>{busy ? "Saving…" : `Save as ${going === "no" ? "ended " : ""}${invest ? "investment" : as === "subscription" ? "subscription" : income ? "regular income" : "regular payment"}`}</Button>
    </form>
  );
}
