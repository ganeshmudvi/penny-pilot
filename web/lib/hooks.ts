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
