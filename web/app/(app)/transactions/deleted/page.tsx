"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, type DeletedTxn } from "@/lib/api";
import { useApi, useMore } from "@/lib/hooks";
import { fmtDate } from "@/lib/format";
import { useSession } from "@/components/session";
import { Button, Card, Empty, ErrorNote, Money, MoreButton, PageHeader } from "@/components/ui";
import { ListSkeleton } from "@/components/skeletons";

type Page = { items: DeletedTxn[]; more: boolean };
const SIZE = 50;

export default function DeletedPage() {
  const { bump, notify, profile } = useSession();
  const { data, error, loading } = useApi<Page>("/transactions/deleted");
  const [back, setBack] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState<string | null>(null);
  const list = useMore(data?.items ?? null, SIZE, async (shown) => (await api<Page>(`/transactions/deleted?offset=${shown.length}`)).items);
  const items = list.items.filter((t) => !back.has(t.id));

  async function restore(t: DeletedTxn) {
    setBusy(t.id);
    try {
      await api(`/transactions/${t.id}/restore`, { method: "POST", body: {} });
      setBack((s) => new Set(s).add(t.id));
      bump();
      notify(`${t.payee || "The transaction"} is back in your transactions.`, { label: "OK", run: () => {} });
    } catch (e) {
      notify(errMsg(e, "It couldn’t be brought back. Try again."));
    } finally {
      setBusy(null);
    }
  }

  return (
    <>
      <Link href="/transactions" className="mb-2 inline-flex min-h-11 items-center gap-1 rounded-lg text-sm text-muted hover:text-fg"><span aria-hidden>‹</span> Transactions</Link>
      <PageHeader title="Deleted transactions" />
      <p className="mb-4 text-sm text-muted">These don’t count in any balance or report. Bring one back and it counts again, with its category and tags.</p>
      <ErrorNote message={error} />
      <Card>
        {loading && !data && <ListSkeleton rows={6} />}
        {data && items.length === 0 && <Empty title="Nothing here" hint="A transaction that you delete is kept here, so you can bring it back." />}
        <ul className="divide-y divide-border">
          {items.map((t) => (
            <li key={t.id} className="flex items-center gap-3 py-2.5">
              <div className="min-w-0 flex-1">
                <p className="truncate font-medium">{t.payee || t.category_name || (t.kind === "transfer" ? "Transfer" : "Uncategorized")}</p>
                <p className="text-xs text-muted">{fmtDate(t.occurred_on, { day: "numeric", month: "short", year: "numeric" })} · {t.account_name}</p>
                <p className="text-xs text-muted">Deleted {new Date(t.deleted_at).toLocaleDateString(profile.locale, { day: "numeric", month: "short", year: "numeric", timeZone: profile.timezone })}</p>
              </div>
              <div className="flex shrink-0 flex-col items-end gap-1 sm:flex-row sm:items-center sm:gap-3">
                <Money minor={t.amount_minor} currency={t.currency} sign={t.kind} className="font-semibold" />
                <Button variant="soft" disabled={busy !== null} aria-label={`Bring back ${t.payee || "this transaction"}`} onClick={() => restore(t)}>{busy === t.id ? "…" : "Bring back"}</Button>
              </div>
            </li>
          ))}
        </ul>
        <MoreButton list={{ ...list, hasMore: list.hasMore && items.length > 0 }} />
      </Card>
    </>
  );
}
