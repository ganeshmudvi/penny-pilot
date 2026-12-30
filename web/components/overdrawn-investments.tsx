"use client";
import { useState } from "react";
import { api, errMsg, inUse, type Account, type Category, type Txn } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { formatMoney, todayStr } from "@/lib/format";
import { useSession } from "./session";
import { Button, Card, CardTitle, ErrorNote, Field, Modal, Select } from "./ui";
import { DateField } from "./date-field";

/** More came out of an investment account than went in, so the difference is what it earned. Offers to record it. */
export function OverdrawnInvestments({ className }: { className?: string }) {
  const { profile } = useSession();
  const { data } = useApi<Account[]>("/accounts");
  const [fixing, setFixing] = useState<Account | null>(null);
  const over = (data ?? []).filter((a) => inUse(a) && a.type === "investment" && a.balance_minor < 0);
  if (over.length === 0 && !fixing) return null;
  const fmt = (a: Account) => formatMoney(-a.balance_minor, a.currency, profile.locale);
  return (
    <Card className={className}>
      <CardTitle>Interest or profit is missing</CardTitle>
      <ul className="divide-y divide-border">
        {over.map((a) => (
          <li key={a.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-2 text-sm">
            <p className="min-w-0 grow basis-60">{fmt(a)} more came out of {a.name} than you put in. That part is what it earned.</p>
            <Button variant="soft" onClick={() => setFixing(a)} aria-label={`Record what ${a.name} earned`}>Record it</Button>
          </li>
        ))}
      </ul>
      <Modal open={fixing !== null} onClose={() => setFixing(null)} title="Record what it earned">
        {fixing && <Earned key={fixing.id} account={fixing} amount={fmt(fixing)} onDone={() => setFixing(null)} />}
      </Modal>
    </Card>
  );
}

function Earned({ account, amount, onDone }: { account: Account; amount: string; onDone: () => void }) {
  const { bump } = useSession();
  const categories = useApi<Category[]>("/categories");
  const income = (categories.data ?? []).filter((c) => c.kind === "income");
  const [picked, setPicked] = useState<string | null>(null);
  const [day, setDay] = useState<string | null>(null);
  // It was earned by the day the money came back.
  const entries = useApi<{ items: Txn[] }>(`/transactions?account_id=${account.id}&kind=transfer&limit=50`);
  const on = day ?? entries.data?.items.find((t) => t.transfer_dir === "out")?.occurred_on ?? todayStr();
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const category = picked ?? income.find((c) => c.name.toLowerCase() === "interest")?.id ?? "";
  async function save() {
    setBusy(true);
    try {
      await api("/transactions", { method: "POST", body: { kind: "income", amount_minor: -account.balance_minor, account_id: account.id, category_id: category || null, occurred_on: on, payee: `${account.name} earnings`.slice(0, 200) } });
      bump();
      onDone();
    } catch (e) {
      setError(errMsg(e, "Couldn’t record it. Try again."));
      setBusy(false);
    }
  }
  return (
    <div className="grid grid-cols-1 gap-4">
      <p className="text-sm text-muted">{amount} is added as income on {account.name}, which then stands at zero. Your bank balance doesn’t change.</p>
      <Field label="Kind of income"><Select value={category} onChange={(e) => setPicked(e.target.value)}><option value="">Uncategorized</option>{income.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}</Select></Field>
      <Field label="Received on" hint="The day the money came back, so that it is in the correct month."><DateField value={on} onChange={setDay} /></Field>
      <ErrorNote message={error} />
      <Button className="w-full" disabled={busy || !on || !categories.data || (!entries.data && !entries.error)} onClick={save}>{busy ? "Saving…" : "Record as income"}</Button>
    </div>
  );
}
