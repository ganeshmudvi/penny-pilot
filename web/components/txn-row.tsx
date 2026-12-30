"use client";
import type { Txn } from "@/lib/api";
import { fmtDate } from "@/lib/format";
import { Money } from "./ui";

/** `select` adds a checkbox in front, for changing several at once. */
export function TxnRow({ t, onClick, showDate = true, select }: { t: Txn; onClick?: () => void; showDate?: boolean; select?: { checked: boolean; onChange: (checked: boolean) => void } }) {
  const title = t.payee || t.category_name || (t.kind === "transfer" ? "Transfer" : "Uncategorized");
  const sub =
    t.kind === "transfer"
      ? t.transfer_dir === "in"
        ? `${t.counterpart_account_name ?? "?"} → ${t.account_name}`
        : `${t.account_name} → ${t.counterpart_account_name ?? "?"}`
      : [t.card_credit === "refund" ? "Refund" : t.card_credit === "payment" ? "Card payment, paying account not set" : null, t.split_category_names?.length ? `Split: ${t.split_category_names.join(", ")}` : t.category_name ?? (t.payee && t.card_credit !== "payment" ? "No category" : null), t.account_name].filter(Boolean).join(" · ");
  return (
    <li className="flex items-center">
      {select && (
        <label className="grid size-11 shrink-0 cursor-pointer place-items-center">
          <input type="checkbox" className="size-5" aria-label={`Select ${title}`} checked={select.checked} onChange={(e) => select.onChange(e.target.checked)} />
        </label>
      )}
      <button onClick={onClick} className="flex min-w-0 flex-1 items-center gap-3 rounded-xl px-2 py-2.5 text-left hover:bg-surface-2">
        <span aria-hidden className="grid size-10 shrink-0 place-items-center rounded-full bg-surface-2 text-sm">
          {t.kind === "income" ? "↓" : t.kind === "expense" ? "↑" : "⇄"}
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1.5 font-medium">
            <span className="truncate">{title}</span>
            {t.recurring_rule_id && <span title="Recurring" aria-label="Recurring" className="shrink-0 text-xs text-muted">↻</span>}
          </span>
          <span className="block truncate text-xs text-muted">
            {t.uncounted && <span className="text-warn">Not in balance · </span>}
            {showDate && `${fmtDate(t.occurred_on)} · `}
            {sub}
            {t.tags.length > 0 && ` · ${t.tags.map((x) => "#" + x).join(" ")}`}
          </span>
        </span>
        <Money minor={t.amount_minor} currency={t.currency} sign={t.kind} className="font-semibold" />
      </button>
    </li>
  );
}
