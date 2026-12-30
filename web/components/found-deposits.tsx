"use client";
import { useState } from "react";
import { api, errMsg, type Account, type FoundDeposit } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate } from "@/lib/format";
import { NewPlanForm } from "./investment-forms";
import { useSession } from "./session";
import { Button, Card, CardTitle, Modal, Money } from "./ui";

const day = (d: string) => fmtDate(d, { day: "numeric", month: "short", year: "numeric" });

/** Fixed deposits that an import recorded as spending, offered as plans. Nothing is shown when there are none. */
export function FoundDeposits({ className }: { className?: string }) {
  const { bump, notify } = useSession();
  const { data, optimistic } = useApi<FoundDeposit[]>("/investments/found");
  const accounts = useApi<Account[]>("/accounts");
  const [adding, setAdding] = useState<FoundDeposit | null>(null);
  if (!data || (data.length === 0 && !adding)) return null;

  async function ignore(d: FoundDeposit) {
    try {
      await optimistic((all) => all.filter((x) => x.transaction_id !== d.transaction_id), () => api("/recurring/suggestions/dismiss", { method: "POST", body: { key: `fd:${d.transaction_id}` } }));
    } catch (e) {
      notify(errMsg(e, "Couldn’t hide that one. Try again."));
    }
  }

  return (
    <Card className={className}>
      <CardTitle>{data.length === 1 ? "Is this a fixed deposit?" : "Are these fixed deposits?"}</CardTitle>
      <p className="mb-2 text-sm text-muted">Money in a fixed deposit is still yours, but it counts as spending now. Add it as an investment to correct that.</p>
      <ul className="divide-y divide-border">
        {data.map((d) => (
          <li key={d.transaction_id} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-3">
            <div className="flex min-w-0 grow basis-full items-center gap-3 sm:basis-0">
              <div className="min-w-0 flex-1">
                <p className="truncate font-medium">{d.payee}</p>
                <p className="text-xs text-muted">{day(d.opened_on)} from {d.account_name}{d.back_minor !== null && d.back_on && <> · <Money minor={d.back_minor} currency={d.currency} /> came back {day(d.back_on)}</>}</p>
              </div>
              <Money minor={d.amount_minor} currency={d.currency} className="font-semibold" />
            </div>
            <div className="flex gap-2">
              <Button variant="soft" onClick={() => setAdding(d)} aria-label={`Add ${d.payee}`}>Add</Button>
              <Button variant="ghost" onClick={() => ignore(d)} aria-label={`Ignore ${d.payee}`}>Ignore</Button>
            </div>
          </li>
        ))}
      </ul>
      <Modal open={adding !== null} onClose={() => setAdding(null)} title="Add this fixed deposit">
        {adding && accounts.data && <NewPlanForm key={adding.transaction_id} deposit={adding} accounts={accounts.data} onSaved={() => { setAdding(null); bump(); }} />}
      </Modal>
    </Card>
  );
}
