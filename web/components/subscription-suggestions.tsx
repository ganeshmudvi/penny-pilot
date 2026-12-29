"use client";
import { useId, useState } from "react";
import { api, errMsg, type Suggestion } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, minorDigits, parseAmount } from "@/lib/format";
import { useSession } from "./session";
import { ListSkeleton } from "./skeletons";
import { AmountInput, Button, Card, CardTitle, ErrorNote, Field, Input, Modal, Money, Segmented, Select, cx } from "./ui";

const EVERY: Record<string, string> = { weekly: "every week", monthly: "every month", yearly: "every year" };
const cadence = (s: Suggestion) => (s.interval_n === 1 ? EVERY[s.frequency] : s.frequency === "monthly" && s.interval_n === 3 ? "every 3 months" : `every ${s.interval_n} ${s.frequency === "weekly" ? "weeks" : s.frequency}`);

/** Loaded by the page, so it can wait for them and lay everything out once. */
export const useSuggestions = () => useApi<Suggestion[]>("/recurring/suggestions");
type SuggestionSource = ReturnType<typeof useSuggestions>;

export function LoadedSubscriptionSuggestions() {
  return <SubscriptionSuggestions source={useSuggestions()} />;
}

/**
 * Suggestions in the order they are worth settling: charges still running, then, folded away until those are dealt with,
 * the ones that missed their last expected charge.
 */
function SuggestionList({ items, title, intro, actions }: { items: Suggestion[]; title: string; intro: string; actions: (s: Suggestion) => React.ReactNode }) {
  const [opened, setOpened] = useState(false);
  const listId = useId();
  const running = items.filter((s) => !s.lapsed);
  const lapsed = items.filter((s) => s.lapsed);
  const show = opened || running.length === 0;
  const row = (s: Suggestion) => (
    <li key={s.key} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-3">
      <div className="flex min-w-0 grow basis-full items-center gap-3 sm:basis-0">
        <div className="min-w-0 flex-1">
          <p className="truncate font-medium">{s.payee}</p>
          <p className="text-xs text-muted">
            {s.lapsed ? "was " : ""}{cadence(s)} · seen {s.occurrences} times · from {s.account_name} · {s.lapsed ? `last paid ${fmtDate(s.last_on, { month: "short", day: "numeric", year: "numeric" })}` : `next around ${fmtDate(s.next_on)}`}
          </p>
        </div>
        <Money minor={s.amount_minor} currency={s.currency} sign="expense" className="font-semibold" />
      </div>
      <div className="flex gap-2">{actions(s)}</div>
    </li>
  );
  return (
    <>
      {running.length > 0 && (
        <>
          <CardTitle>{title}</CardTitle>
          <p className="mb-2 text-sm text-muted">{intro}</p>
          <ul className="divide-y divide-border">{running.map(row)}</ul>
        </>
      )}
      {lapsed.length > 0 && (
        <div className={cx(running.length > 0 && "mt-2 border-t border-border pt-2")}>
          {running.length > 0 ? (
            <button type="button" aria-expanded={show} aria-controls={listId} onClick={() => setOpened(!opened)} className="-mx-2 flex min-h-11 w-[calc(100%+1rem)] items-center justify-between gap-3 rounded-lg px-2 text-left text-sm font-medium hover:bg-surface-2">
              <span>{lapsed.length === 1 ? "1 payment that may have ended" : `${lapsed.length} payments that may have ended`}</span>
              <span className="text-brand">{show ? "Hide" : "Show"}</span>
            </button>
          ) : (
            <CardTitle>These may have ended</CardTitle>
          )}
          {show && (
            <div id={listId}>
              <p className="mb-2 text-sm text-muted">They used to repeat, but the next payment never showed up. They may have stopped, or your latest statement isn’t imported yet. Add one if you still pay it, or to keep an investment’s history.</p>
              <ul className="divide-y divide-border">{lapsed.map(row)}</ul>
            </div>
          )}
        </div>
      )}
    </>
  );
}

type SaveAs = "subscription" | "regular" | "sip" | "rd" | "other";
const SAVE_AS: { value: SaveAs; label: string }[] = [
  { value: "subscription", label: "Subscription" },
  { value: "regular", label: "Regular payment (rent, salary, bill)" },
  { value: "sip", label: "SIP" },
  { value: "rd", label: "RD (recurring deposit)" },
  { value: "other", label: "Other investment" },
];

/** Charges that repeat on a steady rhythm (the same amount on the same day), offered as what they might be. */
export function SubscriptionSuggestions({ source, title = "Is this a subscription or an investment?", usual = "subscription", className = "mb-4" }: { source: SuggestionSource; title?: string; usual?: SaveAs; className?: string }) {
  const { bump, notify } = useSession();
  const { data, optimistic } = source;
  const [picked, setPicked] = useState<Suggestion | null>(null);
  if (!data || (data.length === 0 && !picked)) return null;

  async function dismiss(s: Suggestion) {
    try {
      await optimistic((all) => all.filter((x) => x.key !== s.key), () => api("/recurring/suggestions/dismiss", { method: "POST", body: { key: s.key } }));
    } catch (e) {
      notify(errMsg(e, "Couldn’t hide that one. Try again."));
    }
  }

  return (
    <Card className={className}>
      <SuggestionList
        items={data}
        title={title}
        intro="These payments keep going out at the same amount on about the same day. Add each one as a subscription, a regular payment, or an investment such as a SIP or RD."
        actions={(s) => (
          <>
            <Button variant="soft" onClick={() => setPicked(s)} aria-label={`Add ${s.payee}`}>Add</Button>
            <Button variant="ghost" onClick={() => dismiss(s)} aria-label={`Ignore ${s.payee}`}>Ignore</Button>
          </>
        )}
      />
      <Modal open={picked !== null} onClose={() => setPicked(null)} title="Add repeating payment">
        {picked && <AddFromSuggestion key={picked.key} s={picked} usual={usual} onDone={() => { setPicked(null); bump(); }} />}
      </Modal>
    </Card>
  );
}

/** Looks through the transactions again, on request, including what was ignored before. */
export function FindSubscriptions() {
  const { bump } = useSession();
  const { data, error } = useApi<Suggestion[]>("/recurring/suggestions?all=true");
  const [picked, setPicked] = useState<Suggestion | null>(null);
  if (error) return <ErrorNote message={error} />;
  if (!data) return <ListSkeleton rows={4} />;
  if (picked) {
    return (
      <div className="grid grid-cols-1 gap-4">
        <Button variant="ghost" className="-ml-4 justify-self-start" onClick={() => setPicked(null)}><span aria-hidden>‹</span> Back to the list</Button>
        <AddFromSuggestion key={picked.key} s={picked} usual="subscription" onDone={() => { setPicked(null); bump(); }} />
      </div>
    );
  }
  if (data.length === 0) {
    return <p className="text-sm text-muted">Nothing new was found. We look back 14 months for the same amount leaving the same account on about the same day, at least twice. Import more statements to give it more to go on, or add a subscription yourself.</p>;
  }
  return (
    <>
      <p className="text-sm text-muted">Payments of the same amount on about the same day, from the last 14 months. Ones you ignored before are included.</p>
      <ul className="mt-2 divide-y divide-border">
        {data.map((s) => (
          <li key={s.key} className="flex items-center gap-3 py-3">
            <div className="min-w-0 flex-1">
              <p className="truncate font-medium">{s.payee}</p>
              <p className="text-xs text-muted"><Money minor={s.amount_minor} currency={s.currency} /> {cadence(s)} from {s.account_name}</p>
              <p className="text-xs text-muted">{s.dismissed ? "Ignored before · " : ""}{s.lapsed ? "may have ended, last paid" : "last paid"} {fmtDate(s.last_on, { month: "short", day: "numeric", year: "numeric" })}</p>
            </div>
            <Button variant="soft" onClick={() => setPicked(s)} aria-label={`Add ${s.payee}`}>Add</Button>
          </li>
        ))}
      </ul>
    </>
  );
}

function AddFromSuggestion({ s, usual, onDone }: { s: Suggestion; usual: SaveAs; onDone: () => void }) {
  const [as, setAs] = useState<SaveAs>(s.investment ?? usual);
  const [name, setName] = useState(s.payee);
  const [going, setGoing] = useState<"yes" | "no">(s.lapsed ? "no" : "yes");
  const [already, setAlready] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const invest = as === "sip" || as === "rd" || as === "other";
  const long = (d: string) => fmtDate(d, { month: "short", day: "numeric", year: "numeric" });
  const last = `It was last paid on ${long(s.last_on)}. `;

  async function create(e: React.FormEvent) {
    e.preventDefault();
    if (!name.trim()) return setError(invest ? "Name this plan so you can tell it apart, for example “Axis Bluechip SIP”." : "Who or what is this for? Add a name such as Netflix or House rent.");
    const prior = !invest || already.trim() === "" ? 0 : parseAmount(already, s.currency);
    if (prior === null || prior < 0) return setError("The amount already invested doesn’t look right. Use digits and one decimal point, or leave it empty.");
    setBusy(true);
    // Everything starts at the next expected payment; the earlier ones are already in your records.
    const rule = { kind: "expense", amount_minor: s.amount_minor, account_id: s.account_id, category_id: s.category_id, frequency: s.frequency, interval_n: s.interval_n, start_on: s.next_on };
    try {
      if (invest) {
        await api("/investments", {
          method: "POST",
          body: {
            kind: as, name: name.trim(), from_account_id: s.account_id, amount_minor: s.amount_minor, frequency: s.frequency, interval_n: s.interval_n, start_on: s.next_on,
            already_invested_minor: prior || undefined, from_past_payments: true, ended: going === "no",
          },
        });
      } else if (as === "subscription") {
        // One that may have ended asks before recording anything, so it can't fill the records with payments nobody made.
        await api("/subscriptions", { method: "POST", body: { ...rule, mode: s.lapsed ? "confirm" : "auto_post", subscription: { service_name: name.trim() } } });
      } else {
        await api("/recurring", { method: "POST", body: { ...rule, payee: name.trim(), mode: "confirm" } });
      }
      onDone();
    } catch (err) {
      setError(errMsg(err, "Couldn’t add it. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={create} noValidate className="grid grid-cols-1 gap-4">
      <Field label="What is it?">
        <Select value={as} onChange={(e) => { setAs(e.target.value as SaveAs); setError(null); }}>
          {SAVE_AS.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
        </Select>
      </Field>
      <Field label="Name" hint="Rename it if the bank’s text is hard to read."><Input maxLength={100} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      {invest && (
        <>
          <div>
            <p className="mb-1 text-xs font-medium text-muted">Are you still paying into it?</p>
            <Segmented label="Are you still paying into it?" value={going} onChange={setGoing} options={[{ value: "yes", label: "Yes" }, { value: "no", label: "No, it ended" }]} />
          </div>
          <Field label={`Invested before ${long(s.first_on)} (${s.currency}, optional)`} hint="What you had put in before the first payment found here.">
            <AmountInput currency={s.currency} value={already} onChange={(e) => setAlready(e.target.value)} placeholder={minorDigits(s.currency) === 0 ? "0" : "0.00"} />
          </Field>
        </>
      )}
      <p className="rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
        <Money minor={s.amount_minor} currency={s.currency} /> {cadence(s)} from {s.account_name}.{" "}
        {invest
          ? `The ${s.occurrences} payments found move into this plan and stop counting as spending. Your bank balance doesn’t change. ${going === "yes" ? `The next one is added automatically around ${long(s.next_on)}.` : "Nothing more is scheduled."}`
          : as === "subscription" && !s.lapsed
            ? `It starts with the next charge, around ${long(s.next_on)}, and is posted automatically. Earlier charges stay as they are.`
            : `${s.lapsed ? last : ""}From ${long(s.next_on)}, you’ll be asked to confirm each payment before it’s recorded. Earlier ones stay as they are.`}
      </p>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Adding…" : invest ? "Add investment" : as === "subscription" ? "Add subscription" : "Add regular payment"}</Button>
    </form>
  );
}
