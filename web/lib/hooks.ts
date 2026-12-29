"use client";
import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { SessionContext } from "@/components/session";
import { api, apiCache, errMsg } from "./api";

interface State<T> { path: string | null; data: T | null; error: string | null; loading: boolean }
interface Change<T> { id: number; path: string; apply: (d: T) => T }

/**
 * True once every source has answered (or failed) for the first time, and from then on. A page made of several stacked
 * parts waits for this before its first paint, so a slow part can't push the others down when it arrives.
 */
export function useAllLoaded(...sources: { data: unknown; error: string | null }[]): boolean {
  const [loaded, setLoaded] = useState(false);
  const now = sources.every((s) => s.data !== null || s.error !== null);
  if (now && !loaded) setLoaded(true);
  return loaded || now;
}

/**
 * GET `path` for a form to start from. useApi may first give what it had from before, and a form keeps the values it
 * opens with, so it would show (and save back) old ones. This gives nothing until a fresh answer is in, then stays put
 * so a refresh elsewhere can't disturb what is being typed.
 */
export function useFresh<T>(path: string): { data: T | null; error: string | null } {
  const [st, setSt] = useState<{ data: T | null; error: string | null }>({ data: null, error: null });
  useEffect(() => {
    let live = true;
    api<T>(path)
      .then((data) => { if (live) setSt({ data, error: null }); })
      .catch((e) => { if (live) setSt({ data: null, error: errMsg(e) }); });
    return () => { live = false; };
  }, [path]);
  return st;
}

/** `value` once it has stopped changing for a moment, so typing in a search box sends one request rather than one a letter. */
export function useDebounced<T>(value: T, ms = 250): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setSettled(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return settled;
}

/**
 * The rest of a long list whose first page (`size` items) comes from useApi. `next` fetches the page after the items
 * already shown. When the first page is loaded afresh the later ones are let go, since they may be out of date too.
 */
export function useMore<T extends { id: string | number }>(first: T[] | null, size: number, next: (shown: T[]) => Promise<T[]>) {
  const [st, setSt] = useState<{ first: T[] | null; extra: T[]; last: number }>({ first: null, extra: [], last: 0 });
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState<{ first: T[] | null; message: string } | null>(null);
  const mine = st.first === first;
  const items = useMemo(() => {
    if (!first || !mine) return first ?? [];
    const seen = new Set(first.map((x) => x.id));
    return [...first, ...st.extra.filter((x) => !seen.has(x.id))];
  }, [first, mine, st.extra]);
  const hasMore = first !== null && (mine ? st.last : first.length) >= size;

  async function more() {
    setLoading(true);
    setFailed(null);
    try {
      const page = await next(items);
      setSt((s) => ({ first, extra: [...(s.first === first ? s.extra : []), ...page], last: page.length }));
    } catch (e) {
      setFailed({ first, message: errMsg(e, "Couldn’t load more. Try again.") });
    } finally {
      setLoading(false);
    }
  }
  return { items, hasMore, loading, more, error: failed?.first === first ? failed.message : null };
}

/**
 * GET `path` and keep it fresh. Stale-while-revalidate: the last result for a path paints immediately while a
 * fresh one loads. Changing `path` swaps to that path's cached data (or nothing) and shows loading, so one path's
 * data is never shown under another's. Inside the app shell it also refetches (without remounting the page)
 * whenever something calls `bump()` on the session.
 *
 * `optimistic(apply, request)` shows a change before the server answers. The change is layered over the server's data
 * rather than written into it, so if the request fails, dropping the layer is the whole rollback, even with several
 * changes in flight. It stays until a load that began after the server accepted it has arrived. `apply` must give the
 * same result when run twice (set or remove things, don't add to them). Rejects if the request does.
 */
export function useApi<T>(path: string | null) {
  const session = useContext(SessionContext);
  const refreshKey = session?.refreshKey ?? 0;
  const bump = session?.bump;
  const [st, setSt] = useState<State<T>>(() => ({ path, data: path !== null ? ((apiCache.get(path) as T | undefined) ?? null) : null, error: null, loading: path !== null }));
  const [changes, setChanges] = useState<Change<T>[]>([]);
  const accepted = useRef(new Set<number>());
  const nextId = useRef(0);
  const seq = useRef(0);

  const load = useCallback(async () => {
    if (path === null) return;
    const mine = ++seq.current;
    const covered = [...accepted.current];
    setSt((s) => (s.path === path ? { ...s, loading: true } : { path, data: (apiCache.get(path) as T | undefined) ?? null, error: null, loading: true }));
    try {
      const d = await api<T>(path);
      if (mine !== seq.current) return;
      apiCache.set(path, d);
      setSt({ path, data: d, error: null, loading: false });
      if (covered.length) {
        covered.forEach((id) => accepted.current.delete(id));
        setChanges((c) => c.filter((x) => !covered.includes(x.id)));
      }
    } catch (e) {
      if (mine !== seq.current) return;
      setSt((s) => ({ path, data: s.path === path ? s.data : null, error: errMsg(e), loading: false }));
    }
  }, [path]);

  useEffect(() => {
    // Fetch-on-mount/path-change/refresh.
    load();
  }, [load, refreshKey]);

  const optimistic = useCallback(async (apply: (d: T) => T, request: () => Promise<unknown>) => {
    if (path === null) return;
    const id = ++nextId.current;
    setChanges((c) => [...c, { id, path, apply }]);
    try {
      await request();
    } catch (e) {
      setChanges((c) => c.filter((x) => x.id !== id));
      throw e;
    }
    const cached = apiCache.get(path) as T | undefined;
    if (cached !== undefined) apiCache.set(path, apply(cached));
    accepted.current.add(id);
    if (bump) bump(); else load();
  }, [path, bump, load]);

  // Until the effect runs for a new path, show that path's cache instead of the previous path's data.
  const current = st.path === path;
  const base = current ? st.data : path !== null ? ((apiCache.get(path) as T | undefined) ?? null) : null;
  const data = useMemo(() => (base === null ? null : changes.reduce<T>((d, c) => (c.path === path ? c.apply(d) : d), base)), [base, changes, path]);
  return { data, error: current ? st.error : null, loading: current ? st.loading : path !== null, reload: load, optimistic };
}
