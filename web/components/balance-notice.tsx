"use client";
import { useState } from "react";
import { api, errMsg, type UnconfirmedPayments } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { useSession } from "./session";
import { Button, ErrorNote, Money } from "./ui";

/** Says which balances include old payments that nothing confirms, and corrects them if the user agrees. */
export function BalanceNotice() {
  const { data } = useApi<UnconfirmedPayments[]>("/accounts/unconfirmed");
  if (!data?.length) return null;
  return <div className="mb-4 grid gap-3">{data.map((u) => <Notice key={u.account_id} u={u} />)}</div>;
}

function Notice({ u }: { u: UnconfirmedPayments }) {
  const { bump, notify } = useSession();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function answer(count: boolean) {
    setBusy(true);
    setError(null);
    try {
      const { changed } = await api<{ changed: string[] }>(`/accounts/${u.account_id}/unconfirmed`, { method: "POST", body: { count } });
      bump();
      if (count) return notify(`The balance of ${u.name} stays as it is.`);
      notify(`The balance of ${u.name} is corrected.`, {
        label: "Undo",
        run: async () => {
          try {
            // The API takes up to 1,000 at a time.
            for (let i = 0; i < changed.length; i += 1000) await api("/transactions/count", { method: "POST", body: { ids: changed.slice(i, i + 1000), count: true } });
          } catch (e) {
            notify(errMsg(e, "That couldn’t be undone. Try again."));
          }
          bump();
        },
      });
    } catch (e) {
      setError(errMsg(e, "The balance wasn’t changed. Try again."));
      setBusy(false);
    }
  }

  const one = u.count === 1;
  return (
    <section aria-label={`Balance of ${u.name}`} className="rounded-2xl border border-warn/40 bg-surface p-4 text-sm">
      <p className="font-medium">{one ? "1 old payment changes" : `${u.count.toLocaleString()} old payments change`} the balance of {u.name}</p>
      <p className="mt-1 text-muted">
        The app added {one ? "it" : "them"} for {one ? "a past date" : "past dates"} from a plan or a repeating item. {one ? "It is" : "They are"} not in your transactions, or {one ? "it is" : "they are"} older than your first one.
      </p>
      <dl className="mt-2 grid grid-cols-[1fr_auto] gap-x-4 gap-y-1">
        <dt className="text-muted">Balance now</dt><dd className="text-right"><Money minor={u.balance_minor} currency={u.currency} /></dd>
        <dt className="text-muted">Without {one ? "this payment" : "these payments"}</dt><dd className="text-right font-semibold"><Money minor={u.balance_without_minor} currency={u.currency} /></dd>
      </dl>
      <div className="mt-3 flex flex-wrap gap-2">
        <Button disabled={busy} onClick={() => answer(false)}>{busy ? "Saving…" : "Correct the balance"}</Button>
        <Button variant="ghost" disabled={busy} onClick={() => answer(true)}>Keep it as it is</Button>
      </div>
      <ErrorNote message={error} />
    </section>
  );
}
