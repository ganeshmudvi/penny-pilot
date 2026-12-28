"use client";
import { useState } from "react";
import { api, errMsg, type Suggestion } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate } from "@/lib/format";
import { useSession } from "./session";
import { Button, Card, CardTitle, ErrorNote, Field, Input, Modal, Money } from "./ui";

const EVERY: Record<string, string> = { weekly: "every week", monthly: "every month", yearly: "every year" };
const cadence = (s: Suggestion) => (s.interval_n === 1 ? EVERY[s.frequency] : s.frequency === "monthly" && s.interval_n === 3 ? "every 3 months" : `every ${s.interval_n} ${s.frequency === "weekly" ? "weeks" : s.frequency}`);

/** Loaded by the page, so it can wait for them and lay everything out once. */
export const useSuggestions = () => useApi<Suggestion[]>("/recurring/suggestions");
type SuggestionSource = ReturnType<typeof useSuggestions>;

export function LoadedSubscriptionSuggestions() {
  return <SubscriptionSuggestions source={useSuggestions()} />;
}

/** Charges that repeat on a steady rhythm (same payee, or same amount on the same day), offered as subscriptions. */
export function SubscriptionSuggestions({ source }: { source: SuggestionSource }) {
  const { bump, notify } = useSession();
  const { data, optimistic } = source;
  const [picked, setPicked] = useState<Suggestion | null>(null);
  if (!data || data.length === 0) return null;

  async function dismiss(s: Suggestion) {
    try {
      await optimistic((all) => all.filter((x) => x.key !== s.key), () => api("/recurring/suggestions/dismiss", { method: "POST", body: { key: s.key } }));
    } catch (e) {
      notify(errMsg(e, "Couldn’t hide that one. Try again."));
    }
  }

  return (
    <Card className="mb-4">
      <CardTitle>Is this a subscription?</CardTitle>
      <p className="mb-2 text-sm text-muted">These charges keep coming at the same amount on about the same day. Add the ones that are subscriptions to get renewal reminders and see their yearly cost.</p>
      <ul className="divide-y divide-border">
        {data.map((s) => (
          <li key={s.key} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-3">
            <div className="min-w-0 flex-1 basis-56">
              <p className="truncate font-medium">{s.payee}</p>
              <p className="text-xs text-muted">{cadence(s)} · seen {s.occurrences} times · from {s.account_name} · next around {fmtDate(s.next_on)}</p>
            </div>
            <Money minor={s.amount_minor} currency={s.currency} sign="expense" className="font-semibold" />
            <div className="flex gap-2">
              <Button variant="soft" onClick={() => setPicked(s)}>Add subscription</Button>
              <Button variant="ghost" onClick={() => dismiss(s)}>Not one</Button>
            </div>
          </li>
        ))}
      </ul>
      <Modal open={picked !== null} onClose={() => setPicked(null)} title="Add as a subscription">
        {picked && <AddFromSuggestion key={picked.key} s={picked} onDone={() => { setPicked(null); bump(); }} />}
      </Modal>
    </Card>
  );
}

function AddFromSuggestion({ s, onDone }: { s: Suggestion; onDone: () => void }) {
  const [name, setName] = useState(s.payee);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function create(e: React.FormEvent) {
    e.preventDefault();
    if (!name.trim()) return setError("Which service is this? Add a name such as Netflix or iCloud.");
    setBusy(true);
    try {
      // Starts at the next expected charge: the earlier ones are already in your records and stay as they are.
      await api("/subscriptions", {
        method: "POST",
        body: { kind: "expense", amount_minor: s.amount_minor, account_id: s.account_id, category_id: s.category_id, frequency: s.frequency, interval_n: s.interval_n, start_on: s.next_on, mode: "auto_post", subscription: { service_name: name.trim() } },
      });
      onDone();
    } catch (err) {
      setError(errMsg(err, "Couldn’t add the subscription. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={create} noValidate className="grid grid-cols-1 gap-4">
      <Field label="Service" hint="Rename it if the bank’s text is hard to read."><Input maxLength={120} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      <p className="rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
        <Money minor={s.amount_minor} currency={s.currency} /> {cadence(s)} from {s.account_name}. It starts with the next charge, around {fmtDate(s.next_on)}, and is posted automatically. Earlier charges stay as they are. You can edit the details afterwards.
      </p>
      <ErrorNote message={error} />
      <Button type="submit" className="w-full" disabled={busy}>{busy ? "Adding…" : "Add subscription"}</Button>
    </form>
  );
}
