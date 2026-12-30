"use client";
import { useState } from "react";
import type { Account, Category, Txn, TxnChange } from "@/lib/api";
import { useApi, useFresh } from "@/lib/hooks";
import { fmtDate, formatMoney } from "@/lib/format";
import { useSession } from "./session";
import { Bone } from "./skeletons";
import { Button, ErrorNote } from "./ui";

const KINDS = { income: "Income", expense: "Expense", transfer: "Transfer" };
const DID: Record<string, string> = {
  create: "Added", delete: "Deleted", restore: "Brought back", rule_delete: "Removed with its repeating item", rule_edit: "Changed with its repeating item", currency_change: "Changed to another currency",
};

/** What was changed in a transaction, and when. */
export function TxnHistory({ txn }: { txn: Txn }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="mt-3">
      <Button type="button" variant="ghost" className="w-full" aria-expanded={open} onClick={() => setOpen((o) => !o)}>{open ? "Hide the changes" : "See earlier changes"}</Button>
      {open && <Changes txn={txn} />}
    </div>
  );
}

function Changes({ txn }: { txn: Txn }) {
  const { profile } = useSession();
  const { data, error } = useFresh<TxnChange[]>(`/transactions/${txn.id}/history`);
  const categories = useApi<Category[]>("/categories");
  const accounts = useApi<Account[]>("/accounts");
  if (error) return <ErrorNote message={error} />;
  if (!data || !categories.data || !accounts.data) return <Bone className="mt-2 h-16 w-full" />;
  if (data.length === 0) return <p className="mt-1 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">Nothing has changed since it was added.</p>;

  const name = (list: { id: string; name: string }[] | null, id: string | null, none: string) => (id === null ? none : list?.find((x) => x.id === id)?.name ?? "one that was deleted");
  const facts = (s: TxnChange["snapshot"]): [string, string][] => [
    ["Amount", formatMoney(s.amount_minor, s.currency, profile.locale)],
    ["Date", fmtDate(s.occurred_on, { day: "numeric", month: "short", year: "numeric" })],
    ["Payee", s.payee || "none"],
    ["Type", KINDS[s.kind] ?? s.kind],
    // A transfer has no category, so losing it isn’t a change of its own.
    ["Category", s.kind === "transfer" ? "" : name(categories.data, s.category_id, "none")],
    ["Account", name(accounts.data, s.account_id, "none")],
    ["Note", s.note || "none"],
  ];
  const steps = data.map((h, i) => {
    const now = facts(h.snapshot);
    const was = i > 0 ? facts(data[i - 1].snapshot) : null;
    const changed = was ? now.map(([k, v], n) => ({ k, from: was[n][1], to: v })).filter((c) => c.from !== c.to && c.from && c.to) : [];
    return { h, now, changed };
  });
  return (
    <ol className="mt-1 divide-y divide-border rounded-xl border border-border text-sm">
      {steps.map(({ h, now, changed }, i) => (
        <li key={i} className="px-3 py-2">
          <p className="flex justify-between gap-3"><span className="font-medium">{DID[h.action] ?? (i === 0 ? "Before the first change" : "Changed")}</span><span className="shrink-0 text-xs leading-5 text-muted">{new Date(h.changed_at).toLocaleString(profile.locale, { day: "numeric", month: "short", year: "numeric", hour: "numeric", minute: "2-digit", timeZone: profile.timezone })}</span></p>
          {i === 0 && <p className="text-muted">{now.filter(([, v]) => v && v !== "none").map(([, v]) => v).join(" · ")}</p>}
          {changed.map((c) => <p key={c.k} className="text-muted [overflow-wrap:anywhere]">{c.k}: <span className="line-through">{c.from}</span> → <span className="text-fg">{c.to}</span></p>)}
          {i > 0 && changed.length === 0 && !DID[h.action] && <p className="text-muted">Tags, parts or its link to another transaction</p>}
        </li>
      )).reverse()}
    </ol>
  );
}
