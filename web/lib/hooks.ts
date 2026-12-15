"use client";
import { useCallback, useContext, useEffect, useRef, useState } from "react";
import { SessionContext } from "@/components/session";
import { api, apiCache, errMsg } from "./api";

interface State<T> { path: string | null; data: T | null; error: string | null; loading: boolean }

/**
 * GET `path` and keep it fresh. Stale-while-revalidate: the last result for a path paints immediately while a
 * fresh one loads. Changing `path` swaps to that path's cached data (or nothing) and shows loading, so one path's
 * data is never shown under another's. Inside the app shell it also refetches (without remounting the page)
 * whenever something calls `bump()` on the session.
 */
export function useApi<T>(path: string | null) {
  const refreshKey = useContext(SessionContext)?.refreshKey ?? 0;
  const [st, setSt] = useState<State<T>>(() => ({ path, data: path !== null ? ((apiCache.get(path) as T | undefined) ?? null) : null, error: null, loading: path !== null }));
  const seq = useRef(0);

  const load = useCallback(async () => {
    if (path === null) return;
    const mine = ++seq.current;
    setSt((s) => (s.path === path ? { ...s, loading: true } : { path, data: (apiCache.get(path) as T | undefined) ?? null, error: null, loading: true }));
    try {
      const d = await api<T>(path);
      if (mine !== seq.current) return;
      apiCache.set(path, d);
      setSt({ path, data: d, error: null, loading: false });
    } catch (e) {
      if (mine !== seq.current) return;
      setSt((s) => ({ path, data: s.path === path ? s.data : null, error: errMsg(e), loading: false }));
    }
  }, [path]);

  useEffect(() => {
    // Fetch-on-mount/path-change/refresh.
    load();
  }, [load, refreshKey]);

  // Until the effect runs for a new path, show that path's cache instead of the previous path's data.
  if (st.path !== path) {
    const cached = path !== null ? ((apiCache.get(path) as T | undefined) ?? null) : null;
    return { data: cached, error: null, loading: path !== null, reload: load };
  }
  return { data: st.data, error: st.error, loading: st.loading, reload: load };
}
