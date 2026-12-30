"use client";
import { useId, useState } from "react";
import { api, errMsg, type Suggestion } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate } from "@/lib/format";
import { useSession } from "./session";
import { ListSkeleton } from "./skeletons";
import { RepeatForm, cadence, type SaveAs } from "./repeat-form";
import { Button, Card, CardTitle, ErrorNote, Modal, Money, cx } from "./ui";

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
            {s.lapsed ? "was " : ""}{cadence(s)} · {s.occurrences === 1 ? "seen once" : `seen ${s.occurrences} times`} · {s.kind === "income" ? "into" : "from"} {s.account_name} · {s.lapsed ? `last paid ${fmtDate(s.last_on, { month: "short", day: "numeric", year: "numeric" })}` : `next around ${fmtDate(s.next_on)}`}
          </p>
        </div>
        <Money minor={s.amount_minor} currency={s.currency} sign={s.kind} className="font-semibold" />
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
              <p className="mb-2 text-sm text-muted">They used to repeat, but the next payment never showed up. They may have stopped, or your latest statement isn’t imported yet. Add one to keep it as an ended item, or to keep it running if you still pay it.</p>
              <ul className="divide-y divide-border">{lapsed.map(row)}</ul>
            </div>
          )}
        </div>
      )}
    </>
  );
}

/** Charges that repeat on a steady rhythm (the same amount on the same day), offered as what they might be. */
export function SubscriptionSuggestions({ source, title = "Is this a subscription or an investment?", usual = "subscription", payments = false, className = "mb-4" }: { source: SuggestionSource; title?: string; usual?: SaveAs; /** Leave out income. */ payments?: boolean; className?: string }) {
  const { bump, notify } = useSession();
  const { optimistic } = source;
  const data = source.data?.filter((s) => !payments || s.kind === "expense");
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
        intro={data.some((s) => s.kind === "income") ? "These amounts repeat on about the same day. Add your salary or other income to make the forecast correct. Add a payment as a subscription, a regular payment, or an investment such as a SIP or RD." : "These payments keep going out at the same amount on about the same day. Add each one as a subscription, a regular payment, or an investment such as a SIP or RD."}
        actions={(s) => (
          <>
            <Button variant="soft" onClick={() => setPicked(s)} aria-label={`Add ${s.payee}`}>Add</Button>
            <Button variant="ghost" onClick={() => dismiss(s)} aria-label={`Ignore ${s.payee}`}>Ignore</Button>
          </>
        )}
      />
      <Modal open={picked !== null} onClose={() => setPicked(null)} title={picked?.kind === "income" ? "Add regular income" : "Add repeating payment"}>
        {picked && <RepeatForm key={picked.key} txnId={picked.transaction_id} start={picked} usual={usual} onDone={() => { setPicked(null); bump(); }} />}
      </Modal>
    </Card>
  );
}

/** Looks through the transactions again, on request, including what was ignored before. */
export function FindSubscriptions() {
  const { bump } = useSession();
  const { data: found, error } = useApi<Suggestion[]>("/recurring/suggestions?all=true");
  const data = found?.filter((s) => s.kind === "expense");
  const [picked, setPicked] = useState<Suggestion | null>(null);
  if (error) return <ErrorNote message={error} />;
  if (!data) return <ListSkeleton rows={4} />;
  if (picked) {
    return (
      <div className="grid grid-cols-1 gap-4">
        <Button variant="ghost" className="-ml-4 justify-self-start" onClick={() => setPicked(null)}><span aria-hidden>‹</span> Back to the list</Button>
        <RepeatForm key={picked.key} txnId={picked.transaction_id} start={picked} onDone={() => { setPicked(null); bump(); }} />
      </div>
    );
  }
  if (data.length === 0) {
    return <p className="text-sm text-muted">Nothing new was found. We looked through all your transactions for the same amount leaving the same account on about the same day, and for payments to well-known services. Subscriptions, bills and investments you already track are left out. You can also open any transaction and choose “Make it a subscription”.</p>;
  }
  return (
    <>
      <p className="text-sm text-muted">From all your transactions: the same amount on about the same day, or a payment to a well-known service. What you already track, investments included, is left out. Ones you ignored before are listed again.</p>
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
