"use client";
import Link from "next/link";
import { DateField } from "@/components/date-field";
import { useSearchParams } from "next/navigation";
import { Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, downloadFile, errMsg, type Account, type Category, type Txn, type TxnList, type TxnTotals } from "@/lib/api";
import { useApi, useDebounced } from "@/lib/hooks";
import { fmtDate, minorToInput, parseAmount } from "@/lib/format";
import { useSession } from "@/components/session";
import { AmountInput, Button, Card, cx, Empty, ErrorNote, Input, Money, PageHeader, Select } from "@/components/ui";
import { GroupBar } from "@/components/group-bar";
import { TxnRow } from "@/components/txn-row";
import { TxnEditModal } from "@/components/txn-edit-modal";
import { CardListSkeleton, ListSkeleton } from "@/components/skeletons";

const PAGE = 50;
/** The most rows the API returns at once. */
const MAX_PAGE = 200;

interface Filters { q: string; account_id: string; category_id: string; kind: string; from: string; to: string; tag: string; amount_from: string; amount_to: string; rule_id: string; uncounted: string; sort: string }
const EMPTY: Filters = { q: "", account_id: "", category_id: "", kind: "", from: "", to: "", tag: "", amount_from: "", amount_to: "", rule_id: "", uncounted: "", sort: "" };

/** The category filter’s value for entries without one. */
const NONE = "none";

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
  const { profile, refreshKey, openAdd, notify } = useSession();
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
  // Deleted here and already gone from the list, before the server has confirmed it.
  const [removed, setRemoved] = useState<Set<string>>(new Set());

  const waiting = useApi<{ count: number }>("/transactions/uncategorized");
  const list = useRef<HTMLDivElement>(null);
  const [chosen, setChosen] = useState<Set<string>>(new Set());

  // Amounts are typed in the chosen account's currency, or the base currency.
  const cur = accounts.data?.find((a) => a.id === filters.account_id)?.currency ?? profile.base_currency;
  const query = useMemo(() => {
    const p = new URLSearchParams();
    Object.entries(debounced).forEach(([k, v]) => {
      if (k === "amount_from" || k === "amount_to") {
        const minor = parseAmount(v, cur);
        if (minor !== null) p.set(k, minorToInput(minor, cur));
      } else if (v) p.set(k, v);
    });
    p.set("limit", String(PAGE));
    return p;
  }, [debounced, cur]);
  /** The same filters without paging or order: what the totals and the export are about. */
  const matching = useMemo(() => {
    const p = new URLSearchParams(query);
    p.delete("limit");
    p.delete("sort");
    return p.toString();
  }, [query]);
  const totals = useApi<TxnTotals>(`/transactions/totals?${matching}`);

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
  const { sort, ...narrowing } = filters;
  const inUse = Object.values(narrowing).filter(Boolean).length;
  const active = inUse > 0;
  // On a phone the filters would push the list off the screen, so they open on request.
  const [showFilters, setShowFilters] = useState(false);
  const [selecting, setSelecting] = useState(false);
  const byAmount = debounced.sort === "largest" || debounced.sort === "smallest";
  // The list of entries without a category is there to file them, so its checkboxes are always on.
  const filing = debounced.category_id === NONE;
  const choosing = filing || selecting;
  const listed = choosing ? items.filter((t) => !removed.has(t.id)) : [];
  const picked = listed.filter((t) => chosen.has(t.id));
  const choose = (ids: string[], on: boolean) => setChosen((s) => { const n = new Set(s); ids.forEach((id) => (on ? n.add(id) : n.delete(id))); return n; });
  const count = waiting.data?.count ?? 0;
  const tags = useApi<string[]>("/tags");
  const [exporting, setExporting] = useState(false);
  async function exportList() {
    setExporting(true);
    try {
      await downloadFile(`/transactions/export.csv?${matching}${matching ? "&" : ""}as_listed=true`, "transactions.csv");
    } catch (e) {
      notify(errMsg(e, "Couldn’t prepare that export. Try again."));
    } finally {
      setExporting(false);
    }
  }
  // What the closed filters are set to, in words.
  const day = (d: string) => fmtDate(d, { month: "short", day: "numeric", year: "numeric" });
  const described = [
    filters.account_id && accounts.data?.find((a) => a.id === filters.account_id)?.name,
    filters.category_id && (filters.category_id === NONE ? "No category" : filters.category_id.includes(",") ? `${filters.category_id.split(",").length} categories` : categories.data?.find((c) => c.id === filters.category_id)?.name),
    { income: "Income", expense: "Expenses", transfer: "Transfers" }[filters.kind],
    filters.from && filters.to ? `${day(filters.from)} to ${day(filters.to)}` : filters.from ? `From ${day(filters.from)}` : filters.to && `Until ${day(filters.to)}`,
    { true: "Not in the balance", false: "In the balance" }[filters.uncounted],
    filters.tag && `#${filters.tag.replace(/^#/, "")}`,
    filters.amount_from && `At least ${filters.amount_from}`,
    filters.amount_to && `At most ${filters.amount_to}`,
  ].filter(Boolean);
  const row = (t: Txn, showDate: boolean) => (
    <TxnRow key={t.id} t={t} showDate={showDate} onClick={() => setEditing(t)} select={choosing ? { checked: chosen.has(t.id), onChange: (on) => choose([t.id], on) } : undefined} />
  );
  // A report's "Other" is several categories at once.
  const several = filters.category_id.includes(",") ? filters.category_id.split(",").length : 0;

  return (
    <>
      <PageHeader title="Transactions" />
      <Card className="mb-4">
        <div className="flex gap-2 sm:hidden">
          <Input type="search" aria-label="Search payee or note" placeholder="Search payee or note" value={filters.q} onChange={set("q")} />
          <Button variant="soft" className="shrink-0" aria-expanded={showFilters} aria-controls="filters" onClick={() => setShowFilters((v) => !v)}>Filters{inUse > 0 ? ` (${inUse})` : ""}</Button>
        </div>
        <div id="filters" className={cx("grid-cols-1 gap-2 max-sm:mt-2 sm:grid sm:grid-cols-2 lg:grid-cols-4", showFilters ? "grid" : "hidden")}>
          <Input type="search" aria-label="Search payee or note" placeholder="Search payee or note" value={filters.q} onChange={set("q")} className="hidden sm:col-span-2 sm:block" />
          <Select aria-label="Account" value={filters.account_id} onChange={set("account_id")}>
            <option value="">All accounts</option>
            {accounts.data?.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
          </Select>
          <Select aria-label="Category" value={filters.category_id} onChange={set("category_id")}>
            <option value="">All categories</option>
            <option value={NONE}>No category</option>
            {several > 0 && <option value={filters.category_id}>{several} categories</option>}
            {categories.data?.filter((c) => !c.parent_id).flatMap((p) => [p, ...(categories.data ?? []).filter((c) => c.parent_id === p.id)]).map((c) => <option key={c.id} value={c.id}>{c.parent_id ? `\u2003${c.name}` : c.name}</option>)}
          </Select>
          <Select aria-label="Type" value={filters.kind} onChange={set("kind")}>
            <option value="">All types</option>
            <option value="expense">Expenses</option>
            <option value="income">Income</option>
            <option value="transfer">Transfers</option>
          </Select>
          <Select aria-label="In the balance" value={filters.uncounted} onChange={set("uncounted")}>
            <option value="">In the balance or not</option>
            <option value="false">In the balance</option>
            <option value="true">Not in the balance</option>
          </Select>
          <DateField aria-label="From date" placeholder="From" value={filters.from} onChange={(v) => setFilter("from", v)} />
          <DateField aria-label="To date" placeholder="To" value={filters.to} onChange={(v) => setFilter("to", v)} />
          <Input aria-label="Tag" placeholder="Tag" list="filter-tags" autoCapitalize="none" value={filters.tag} onChange={set("tag")} />
          <datalist id="filter-tags">{tags.data?.map((t) => <option key={t} value={t} />)}</datalist>
          <div><AmountInput currency={cur} aria-label="Smallest amount" placeholder="Min amount" value={filters.amount_from} onChange={(e) => setFilter("amount_from", e.target.value)} /></div>
          <div><AmountInput currency={cur} aria-label="Largest amount" placeholder="Max amount" value={filters.amount_to} onChange={(e) => setFilter("amount_to", e.target.value)} /></div>
        </div>
        {filters.rule_id && <p className="mt-2 text-sm">Only payments of <span className="font-medium">{items[0]?.recurring_name || "one repeating item"}</span></p>}
        {!showFilters && described.length > 0 && <p className="mt-2 text-sm text-muted sm:hidden">{described.join(" · ")}</p>}
        {active && <button className="-mx-2 mt-1 inline-flex min-h-11 items-center rounded-lg px-2 text-sm text-brand hover:bg-surface-2 sm:min-h-8" onClick={() => setFilters({ ...EMPTY, sort })}>Clear filters</button>}
      </Card>
      <ErrorNote message={error} />
      {count > 0 && filters.category_id !== NONE && (
        <button type="button" onClick={() => { setFilters({ ...EMPTY, category_id: NONE }); list.current?.scrollIntoView({ block: "start" }); }} className="mb-4 flex min-h-11 w-full items-center justify-between gap-3 rounded-2xl border border-warn/40 bg-surface px-4 py-2 text-left text-sm hover:bg-surface-2">
          <span>{count === 1 ? "1 transaction has no category" : `${count} transactions have no category`}</span>
          <span className="shrink-0 font-medium text-brand">Show</span>
        </button>
      )}
      {/* On a phone the filters fill the screen, so "Show" brings the list up. The margin clears the fixed header. */}
      <div ref={list} className="scroll-mt-[77px]">
      <Card>
        <div className="mb-3 flex flex-wrap items-center justify-between gap-x-4 gap-y-2 border-b border-border pb-3">
          <div className="min-w-0 text-sm" aria-live="polite">{totals.data && <Sums t={totals.data} />}</div>
          <div className="flex gap-2 max-sm:w-full">
            <Select aria-label="Sort by" className="sm:!w-auto" value={sort || "newest"} onChange={(e) => setFilter("sort", e.target.value === "newest" ? "" : e.target.value)}>
              <option value="newest">Newest first</option>
              <option value="oldest">Oldest first</option>
              <option value="largest">Largest first</option>
              <option value="smallest">Smallest first</option>
            </Select>
            {!filing && <Button variant="soft" className="shrink-0" aria-pressed={selecting} disabled={items.length === 0} onClick={() => { setSelecting((v) => !v); setChosen(new Set()); }}>{selecting ? "Done" : "Select"}</Button>}
            <Button variant="soft" className="shrink-0" aria-label="Export this list as CSV" disabled={exporting || items.length === 0} onClick={exportList}>{exporting ? "…" : "Export"}</Button>
          </div>
        </div>
        {listed.length > 0 && (
          <label className="mb-2 flex min-h-11 cursor-pointer items-center border-b border-border pb-1 text-sm">
            <span className="grid size-11 shrink-0 place-items-center"><input type="checkbox" className="size-5" checked={picked.length === listed.length} onChange={(e) => choose(listed.map((t) => t.id), e.target.checked)} /></span>
            <span>Select all {listed.length} shown</span>
          </label>
        )}
        {grouped.length === 0 && !loading ? (
          <Empty title={filing && count === 0 ? "Every transaction has a category" : active ? "No matching transactions" : "No transactions yet"} hint={filing && count === 0 ? "Transfers and card bill payments don’t need one." : active ? "Try changing or clearing the filters." : "Record something you bought, or import a statement from your bank."} action={active ? <Button variant="soft" onClick={() => setFilters(EMPTY)}>Clear filters</Button> : <Button variant="soft" onClick={openAdd}>Add a transaction</Button>} />
        ) : byAmount ? (
          <ul>{items.filter((t) => !removed.has(t.id)).map((t) => row(t, true))}</ul>
        ) : (
          <div className="space-y-4">
            {grouped.map(([date, rows]) => (
              <div key={date}>
                <h3 className="px-2 pb-1 text-xs font-semibold uppercase tracking-wide text-muted">{fmtDate(date, { weekday: "short", month: "short", day: "numeric", year: "numeric" })}</h3>
                <ul>{rows.map((t) => row(t, false))}</ul>
              </div>
            ))}
          </div>
        )}
        {loading && (items.length === 0 || cursor) && <ListSkeleton rows={items.length === 0 ? 8 : 2} icon />}
        {cursor && !loading && <Button variant="soft" className="mt-4 w-full" onClick={() => load(true, cursor)}>Load more</Button>}
      </Card>
      <Link href="/transactions/deleted" className="mt-2 inline-flex min-h-11 items-center rounded-lg px-2 text-sm text-muted hover:bg-surface-2 hover:text-fg">Deleted transactions</Link>
      </div>

      {picked.length > 0 && <GroupBar key={filing ? "file" : "any"} first={filing ? "category" : null} picked={picked} categories={categories.data ?? []} accounts={accounts.data ?? []} tags={tags.data ?? []} onDone={() => setChosen(new Set())} />}

      <TxnEditModal
        txn={editing}
        onClose={() => setEditing(null)}
        onGone={(id, gone) => setRemoved((s) => { const n = new Set(s); if (gone) n.add(id); else n.delete(id); return n; })}
      />
    </>
  );
}

/** How many entries match, and what they add up to. */
function Sums({ t }: { t: TxnTotals }) {
  const moved = t.moved_in_minor + t.moved_out_minor;
  const parts = [
    { label: "Spent", minor: t.expense_minor },
    { label: "Income", minor: t.income_minor },
    { label: "Transfers", minor: moved },
  ].filter((p) => p.minor !== 0);
  return (
    <>
      <p className="font-medium">{t.count === 1 ? "1 transaction" : `${t.count.toLocaleString()} transactions`}</p>
      {parts.length > 0 && <p className="flex flex-wrap gap-x-3 text-muted">{parts.map((p) => <span key={p.label}>{p.label} <Money minor={p.minor} currency={t.currency} className="font-medium text-fg" /></span>)}</p>}
      {t.unconverted > 0 && <p className="text-xs text-warn">{t.unconverted === 1 ? "1 is" : `${t.unconverted} are`} not in these sums, because no exchange rate is stored for the currency.</p>}
    </>
  );
}
