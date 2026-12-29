"use client";
import { DateField } from "@/components/date-field";
import { useSearchParams } from "next/navigation";
import { Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, errMsg, type Account, type Category, type Txn, type TxnList } from "@/lib/api";
import { useApi, useDebounced } from "@/lib/hooks";
import { fmtDate } from "@/lib/format";
import { useSession } from "@/components/session";
import { Button, Card, Empty, ErrorNote, Input, Modal, PageHeader, Select } from "@/components/ui";
import { TxnRow } from "@/components/txn-row";
import { TxnForm } from "@/components/txn-form";
import { CardListSkeleton, ListSkeleton } from "@/components/skeletons";

const PAGE = 50;
/** The most rows the API returns at once. */
const MAX_PAGE = 200;

interface Filters { q: string; account_id: string; category_id: string; kind: string; from: string; to: string; tag: string }
const EMPTY: Filters = { q: "", account_id: "", category_id: "", kind: "", from: "", to: "", tag: "" };

/** Initial filters from the URL, so dashboard charts can drill down into transactions. */
function filtersFrom(p: URLSearchParams): Filters {
  const out = { ...EMPTY };
  (Object.keys(EMPTY) as (keyof Filters)[]).forEach((k) => {
    out[k] = p.get(k) ?? "";
  });
  return out;
}

export default function TransactionsPage() {
  return (
    <Suspense fallback={<CardListSkeleton rows={8} />}>
      <Transactions />
    </Suspense>
  );
}

function Transactions() {
  const { refreshKey, bump, notify, openAdd } = useSession();
  const accounts = useApi<Account[]>("/accounts");
  const categories = useApi<Category[]>("/categories");
  const params = useSearchParams();
  const [initial] = useState(() => filtersFrom(params));
  const [filters, setFilters] = useState<Filters>(initial);
  const debounced = useDebounced(filters);
  const [items, setItems] = useState<Txn[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState<Txn | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [offering, setOffering] = useState(false);
  // Deleted here and already gone from the list, before the server has confirmed it.
  const [removed, setRemoved] = useState<Set<string>>(new Set());

  const query = useMemo(() => {
    const p = new URLSearchParams();
    Object.entries(debounced).forEach(([k, v]) => v && p.set(k, v));
    p.set("limit", String(PAGE));
    return p;
  }, [debounced]);

  // Keep the filters in the address so a refresh or a shared link shows the same list.
  useEffect(() => {
    const p = new URLSearchParams(query);
    p.delete("limit");
    const qs = p.toString();
    window.history.replaceState(null, "", qs ? `?${qs}` : window.location.pathname);
  }, [query]);

  // Only the newest request may write to state, so a slow response for an old filter can't overwrite a newer list.
  const seq = useRef(0);
  const lastKey = useRef("");
  const shown = useRef(0);
  useEffect(() => { shown.current = items.length; }, [items]);
  const load = useCallback(
    async (more: boolean, cur: string | null) => {
      const mine = ++seq.current;
      const key = query.toString();
      // After an edit, load as many rows as were on screen, so "Load more" pages (and your place in them) aren't lost.
      const want = !more && lastKey.current === key ? shown.current : 0;
      if (!more && lastKey.current !== key) {
        // A different query: drop the old rows and cursor straight away rather than showing them under new filters.
        setItems([]);
        setCursor(null);
      }
      lastKey.current = key;
      setLoading(true);
      try {
        const p = new URLSearchParams(query);
        if (more && cur) p.set("cursor", cur);
        if (want > PAGE) p.set("limit", String(Math.min(want, MAX_PAGE)));
        const res = await api<TxnList>(`/transactions?${p}`);
        while (mine === seq.current && res.next_cursor && res.items.length < want) {
          p.set("cursor", res.next_cursor);
          p.set("limit", String(Math.min(want - res.items.length, MAX_PAGE)));
          const next = await api<TxnList>(`/transactions?${p}`);
          res.items = [...res.items, ...next.items];
          res.next_cursor = next.next_cursor;
        }
        if (mine !== seq.current) return;
        setItems((prev) => (more ? [...prev, ...res.items] : res.items));
        setCursor(res.next_cursor);
        setError(null);
      } catch (e) {
        if (mine === seq.current) setError(errMsg(e, "Couldn’t load your transactions. Give it another go."));
      } finally {
        if (mine === seq.current) setLoading(false);
      }
    },
    [query],
  );

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect
    load(false, null);
  }, [load, refreshKey]);

  const grouped = useMemo(() => {
    const m = new Map<string, Txn[]>();
    items.filter((t) => !removed.has(t.id)).forEach((t) => m.set(t.occurred_on, [...(m.get(t.occurred_on) ?? []), t]));
    return [...m.entries()];
  }, [items, removed]);

  const set = (k: keyof Filters) => (e: React.ChangeEvent<HTMLInputElement | HTMLSelectElement>) => setFilters({ ...filters, [k]: e.target.value });
  const setFilter = (k: keyof Filters, v: string) => setFilters((f) => ({ ...f, [k]: v }));
  const active = Object.values(filters).some(Boolean);

  async function remove() {
    if (!editing) return;
    const t = editing;
    setEditing(null);
    setConfirmDelete(false);
    setRemoved((s) => new Set(s).add(t.id));
    try {
      await api(`/transactions/${t.id}`, { method: "DELETE" });
      bump();
    } catch (e) {
      setRemoved((s) => { const n = new Set(s); n.delete(t.id); return n; });
      notify(`${t.payee || "That transaction"} is back in the list. ${errMsg(e, "It couldn’t be deleted. Try again.")}`);
    }
  }

  return (
    <>
      <PageHeader title="Transactions" />
      <Card className="mb-4">
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-4">
          <Input type="search" aria-label="Search payee or note" placeholder="Search payee or note" value={filters.q} onChange={set("q")} className="sm:col-span-2" />
          <Select aria-label="Account" value={filters.account_id} onChange={set("account_id")}>
            <option value="">All accounts</option>
            {accounts.data?.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
          </Select>
          <Select aria-label="Category" value={filters.category_id} onChange={set("category_id")}>
            <option value="">All categories</option>
            {categories.data?.filter((c) => !c.parent_id).flatMap((p) => [p, ...(categories.data ?? []).filter((c) => c.parent_id === p.id)]).map((c) => <option key={c.id} value={c.id}>{c.parent_id ? `\u2003${c.name}` : c.name}</option>)}
          </Select>
          <Select aria-label="Type" value={filters.kind} onChange={set("kind")}>
            <option value="">All types</option>
            <option value="expense">Expenses</option>
            <option value="income">Income</option>
            <option value="transfer">Transfers</option>
          </Select>
          <DateField aria-label="From date" placeholder="From" value={filters.from} onChange={(v) => setFilter("from", v)} />
          <DateField aria-label="To date" placeholder="To" value={filters.to} onChange={(v) => setFilter("to", v)} />
          <Input aria-label="Tag" placeholder="Tag" value={filters.tag} onChange={set("tag")} />
        </div>
        {active && <button className="-mx-2 mt-1 inline-flex min-h-11 items-center rounded-lg px-2 text-sm text-brand hover:bg-surface-2 sm:min-h-8" onClick={() => setFilters(EMPTY)}>Clear filters</button>}
      </Card>
      <ErrorNote message={error} />
      <Card>
        {grouped.length === 0 && !loading ? (
          <Empty title={active ? "No matching transactions" : "No transactions yet"} hint={active ? "Try changing or clearing the filters." : "Record something you bought, or import a statement from your bank."} action={active ? <Button variant="soft" onClick={() => setFilters(EMPTY)}>Clear filters</Button> : <Button variant="soft" onClick={openAdd}>Add a transaction</Button>} />
        ) : (
          <div className="space-y-4">
            {grouped.map(([date, rows]) => (
              <div key={date}>
                <h3 className="px-2 pb-1 text-xs font-semibold uppercase tracking-wide text-muted">{fmtDate(date, { weekday: "short", month: "short", day: "numeric", year: "numeric" })}</h3>
                <ul>{rows.map((t) => <TxnRow key={t.id} t={t} showDate={false} onClick={() => setEditing(t)} />)}</ul>
              </div>
            ))}
          </div>
        )}
        {loading && (items.length === 0 || cursor) && <ListSkeleton rows={items.length === 0 ? 8 : 2} icon />}
        {cursor && !loading && <Button variant="soft" className="mt-4 w-full" onClick={() => load(true, cursor)}>Load more</Button>}
      </Card>

      <Modal open={!!editing} onClose={() => { setEditing(null); setOffering(false); setConfirmDelete(false); }} title="Edit transaction">
        {editing && (
          <>
            <TxnForm initial={editing} onSaved={() => { setEditing(null); setOffering(false); bump(); }} onOffer={setOffering} />
            {!offering && <div className="mt-3 space-y-2 border-t border-border pt-3">
              {confirmDelete ? (
                <div className="flex items-center gap-2">
                  <span className="flex-1 text-sm">Delete this transaction?</span>
                  <Button variant="ghost" onClick={() => setConfirmDelete(false)}>Cancel</Button>
                  <Button variant="danger" onClick={remove}>Delete</Button>
                </div>
              ) : (
                <Button variant="danger" className="w-full" onClick={() => setConfirmDelete(true)}>Delete transaction</Button>
              )}
            </div>}
          </>
        )}
      </Modal>
    </>
  );
}
