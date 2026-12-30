"use client";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { useCallback, useEffect, useId, useRef, useState, useSyncExternalStore } from "react";
import { ApiError, api, errMsg, type Notification, type Profile } from "@/lib/api";
import { setFormatPrefs } from "@/lib/format";
import { useApi } from "@/lib/hooks";
import { LogoMark } from "./logo";
import { Onboarding } from "./onboarding";
import { PasswordForm } from "./password-form";
import { SessionContext } from "./session";
import { Bone, CardListSkeleton } from "./skeletons";
import { TxnForm } from "./txn-form";
import { Button, ErrorNote, Modal, cx } from "./ui";

const ICONS: Record<string, string> = {
  dashboard: "M3 3h7v7H3z M14 3h7v7h-7z M14 14h7v7h-7z M3 14h7v7H3z",
  transactions: "M8 6h13 M8 12h13 M8 18h13 M3 6h.01 M3 12h.01 M3 18h.01",
  budgets: "M21.21 15.89A10 10 0 1 1 8 2.83 M22 12A10 10 0 0 0 12 2v10z",
  upcoming: "M17 2l4 4-4 4 M3 11v-1a4 4 0 0 1 4-4h14 M7 22l-4-4 4-4 M21 13v1a4 4 0 0 1-4 4H3",
  subscriptions: "M2 5h20v14H2z M2 10h20",
  networth: "M3 17l6-6 4 4 8-8 M15 7h6v6",
  investments: "M12 2v20 M17 6.5C17 4.6 14.8 3 12 3S7 4.6 7 6.5 9.2 10 12 10s5 1.6 5 3.5S14.8 17 12 17s-5-1.6-5-3.5",
  loans: "M3 21h18 M5 21V10l7-6 7 6v11 M10 21v-6h4v6",
  forecast: "M3 3v18h18 M7 15l4-4 3 3 5-6",
  insights: "M9 18h6 M10 22h4 M12 2a7 7 0 0 0-4 12.7c.6.5 1 1.2 1 2V17h6v-.3c0-.8.4-1.5 1-2A7 7 0 0 0 12 2z",
  import: "M12 3v12 M7 10l5 5 5-5 M4 21h16",
  goals: "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20z M12 18a6 6 0 1 0 0-12 6 6 0 0 0 0 12z M12 14a2 2 0 1 0 0-4 2 2 0 0 0 0 4z",
  accounts: "M3 10h18 M5 6l7-3 7 3 M4 10v11 M20 10v11 M8 14v3 M12 14v3 M16 14v3 M2 21h20",
  settings: "M4 21v-7 M4 10V3 M12 21v-9 M12 8V3 M20 21v-5 M20 12V3 M1 14h6 M9 8h6 M17 16h6",
  more: "M5 12h.01 M12 12h.01 M19 12h.01",
  plus: "M12 5v14 M5 12h14",
  sidebar: "M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2z M9 4v16",
  bell: "M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9 M10.3 21a1.94 1.94 0 0 0 3.4 0",
  sun: "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8z M12 2v2 M12 20v2 M4.93 4.93l1.41 1.41 M17.66 17.66l1.41 1.41 M2 12h2 M20 12h2 M6.34 17.66l-1.41 1.41 M19.07 4.93l-1.41 1.41",
  moon: "M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9z",
};

// One row style for every sidebar entry. px-3.5 (14px) centers the 20px icon inside the 48px-wide
// collapsed row, and keeps the icon at exactly the same x when expanded.
const ROW = "flex h-11 w-full shrink-0 items-center gap-3 overflow-hidden whitespace-nowrap rounded-xl px-3.5 text-sm font-medium";
const LABEL = "truncate transition-opacity duration-150";

export function Icon({ name, className }: { name: string; className?: string }) {
  return (
    <svg aria-hidden viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" className={cx("size-5 shrink-0", className)}>
      <path d={ICONS[name]} />
    </svg>
  );
}

const NAV = [
  { href: "/", label: "Dashboard", icon: "dashboard" },
  { href: "/transactions", label: "Transactions", icon: "transactions" },
  { href: "/budgets", label: "Budgets", icon: "budgets" },
  { href: "/recurring", label: "Upcoming", icon: "upcoming" },
  { href: "/subscriptions", label: "Subscriptions", icon: "subscriptions" },
  { href: "/accounts", label: "Accounts", icon: "accounts" },
  { href: "/investments", label: "Investments", icon: "investments" },
  { href: "/loans", label: "Loans", icon: "loans" },
  { href: "/networth", label: "Net worth", icon: "networth" },
  { href: "/goals", label: "Goals", icon: "goals" },
  { href: "/envelopes", label: "Envelopes", icon: "budgets" },
  { href: "/forecast", label: "Forecast", icon: "forecast" },
  { href: "/insights", label: "Insights", icon: "insights" },
  { href: "/summary", label: "Month in review", icon: "transactions" },
  { href: "/import", label: "Import", icon: "import" },
  { href: "/settings", label: "Settings", icon: "settings" },
];
const MOBILE_NAV = [
  ...NAV.filter((n) => ["/", "/transactions", "/budgets"].includes(n.href)),
  { href: "/more", label: "More", icon: "more" },
];

function ThemeToggle() {
  // The theme class is set by a pre-paint script. The shell only renders after the profile loads on the client,
  // so the class can be read directly with no first-frame flip.
  const [dark, setDark] = useState(() => typeof document !== "undefined" && document.documentElement.classList.contains("dark"));
  return (
    <button
      aria-label={dark ? "Switch to light theme" : "Switch to dark theme"}
      onClick={() => {
        const next = !dark;
        document.documentElement.classList.toggle("dark", next);
        localStorage.setItem("fin.theme", next ? "dark" : "light");
        setDark(next);
      }}
      className="grid size-11 place-items-center rounded-full text-muted hover:bg-surface-2"
    >
      <Icon name={dark ? "sun" : "moon"} />
    </button>
  );
}

/** Where notifications from before they carried a link lead. */
const LEADS: Record<string, string> = { renewal: "/subscriptions", trial_end: "/subscriptions", budget: "/budgets", goal: "/goals", system: "/admin" };

function Bell() {
  const { data, optimistic } = useApi<Notification[]>("/notifications");
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const wrap = useRef<HTMLDivElement>(null);
  const panelId = useId();
  const pathname = usePathname();
  const unread = data?.filter((n) => !n.read_at).length ?? 0;

  // Close on navigation, Esc, or a click/tap outside.
  const [lastPath, setLastPath] = useState(pathname);
  if (lastPath !== pathname) { setLastPath(pathname); setOpen(false); }
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
    const onDown = (e: PointerEvent) => { if (!wrap.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener("keydown", onKey);
    document.addEventListener("pointerdown", onDown);
    return () => { document.removeEventListener("keydown", onKey); document.removeEventListener("pointerdown", onDown); };
  }, [open]);

  async function markAll() {
    setError(null);
    try {
      const now = new Date().toISOString();
      await optimistic((all) => all.map((n) => ({ ...n, read_at: n.read_at ?? now })), () => api("/notifications/read-all", { method: "POST", body: {} }));
    } catch (e) {
      setError(errMsg(e));
    }
  }
  function follow(n: Notification) {
    setOpen(false);
    if (n.read_at) return;
    const now = new Date().toISOString();
    // Only the badge depends on it, so a failure isn’t worth a message.
    optimistic((all) => all.map((x) => (x.id === n.id ? { ...x, read_at: x.read_at ?? now } : x)), () => api(`/notifications/${n.id}/read`, { method: "POST", body: {} })).catch(() => {});
  }
  return (
    <div className="relative" ref={wrap}>
      <button
        aria-label={`Notifications${unread ? `, ${unread} unread` : ""}`}
        aria-expanded={open}
        aria-controls={open ? panelId : undefined}
        onClick={() => setOpen((o) => !o)}
        className="relative grid size-11 place-items-center rounded-full text-muted hover:bg-surface-2"
      >
        <Icon name="bell" />
        {unread > 0 && <span className="absolute right-1 top-1 grid min-w-4 place-items-center rounded-full bg-expense px-1 text-[0.6875rem] font-bold text-brand-fg dark:text-black">{unread}</span>}
      </button>
      {open && (
        <div id={panelId} role="region" aria-label="Notifications" className="fixed inset-x-4 top-[61px] z-30 rounded-2xl sm:absolute sm:inset-x-auto sm:right-0 sm:top-full sm:mt-2 sm:w-80 border border-border bg-surface p-2 shadow-xl">
          <div className="flex items-center justify-between px-2 py-1">
            <span className="text-sm font-semibold">Notifications</span>
            {unread > 0 && (
              <button className="min-h-11 rounded-lg px-3 text-xs text-brand sm:min-h-8 hover:bg-surface-2" onClick={markAll}>
                Mark all read
              </button>
            )}
          </div>
          {error && <div className="px-2 pb-2"><ErrorNote message={error} /></div>}
          {!data?.length ? (
            <p className="px-2 py-6 text-center text-sm text-muted">Nothing yet. Bills, renewals, card due dates and low balances appear here.</p>
          ) : (
            <ul className="max-h-80 overflow-y-auto">
              {data.map((n) => {
                const to = n.link ?? LEADS[n.kind];
                const cls = cx("flex min-h-11 items-center justify-between gap-3 rounded-xl px-2 py-2 text-sm", !n.read_at && "bg-brand/5");
                return (
                  <li key={n.id} className="mb-0.5">
                    {to ? (
                      <Link href={to} onClick={() => follow(n)} className={cx(cls, "hover:bg-surface-2")}><span className="min-w-0">{n.message}</span><span aria-hidden className="shrink-0 text-muted">›</span></Link>
                    ) : <p className={cls}>{n.message}</p>}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

/** The app's frame while the profile loads, laid out like the real one so nothing moves when it arrives. */
const never = () => () => {};
function AppSkeleton() {
  const collapsed = useSyncExternalStore(never, () => localStorage.getItem("fin.sidebar") === "collapsed", () => false);
  return (
    <div className="min-h-dvh lg:grid lg:grid-cols-[auto_1fr]">
      <div className={cx("hidden border-r border-border bg-surface px-3 lg:block lg:h-dvh", collapsed ? "w-[4.5rem]" : "w-60")}>
        <div className="mb-3 h-[61px]" />
        <Bone className="mb-4 h-11 w-full" />
        {Array.from({ length: 9 }, (_, i) => <Bone key={i} className="mb-4 ml-3 h-5 w-3/5" />)}
      </div>
      <div className="flex min-w-0 flex-col">
        <div className="flex h-[61px] items-center border-b border-border px-4"><span className="flex items-center gap-2 font-bold tracking-tight lg:hidden"><LogoMark className="size-8" />Penny Pilot</span></div>
        <main className="mx-auto w-full max-w-5xl flex-1 px-4 pt-5">
          <div className="mb-4 flex h-11 items-center sm:h-10"><Bone className="h-7 w-40" /></div>
          <CardListSkeleton rows={5} />
        </main>
        <div className="fixed inset-x-0 bottom-0 h-[calc(3.5rem+env(safe-area-inset-bottom))] border-t border-border bg-surface lg:hidden" />
      </div>
    </div>
  );
}

export function Shell({ children }: { children: React.ReactNode }) {
  const pathname = usePathname();
  const [profile, setProfileState] = useState<Profile | null>(null);
  // Keep the date/locale formatting helpers in step with the profile.
  const setProfile = useCallback((p: Profile) => { setFormatPrefs(p.locale, p.timezone); setProfileState(p); }, []);
  const [refreshKey, setRefreshKey] = useState(0);
  const [adding, setAdding] = useState(false);
  // Desktop sidebar collapse (icon rail). Persisted; safe to read here because the
  // sidebar only renders after the profile loads on the client.
  const [collapsed, setCollapsed] = useState(() => typeof window !== "undefined" && localStorage.getItem("fin.sidebar") === "collapsed");
  const toggleSidebar = () => {
    const next = !collapsed;
    localStorage.setItem("fin.sidebar", next ? "collapsed" : "expanded");
    setCollapsed(next);
  };
  const bump = useCallback(() => setRefreshKey((k) => k + 1), []);
  const [toast, setToast] = useState<{ id: number; text: string; action?: { label: string; run: () => void } } | null>(null);
  const notify = useCallback((text: string, action?: { label: string; run: () => void }) => setToast((t) => ({ id: (t?.id ?? 0) + 1, text, action })), []);
  const openAdd = useCallback(() => setAdding(true), []);
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 8000);
    return () => clearTimeout(t);
  }, [toast]);
  // An app kept open on a phone goes on running the version it was opened with, so look for a newer one on coming back.
  useEffect(() => {
    if (process.env.NODE_ENV !== "production") return;
    const look = () => {
      if (document.visibilityState !== "visible") return;
      fetch("/version", { cache: "no-store" })
        .then((r) => (r.ok ? r.text() : ""))
        .then((v) => { if (v && v !== process.env.NEXT_PUBLIC_BUILD) notify("A new version of Penny Pilot is ready.", { label: "Reload", run: () => location.reload() }); })
        .catch(() => {});
    };
    look();
    document.addEventListener("visibilitychange", look);
    return () => document.removeEventListener("visibilitychange", look);
  }, [notify]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    // A 401 is handled inside api() (it redirects to sign-in). Anything else (offline, server hiccup) gets a retry screen.
    let live = true;
    api<Profile>("/me")
      .then((p) => { if (!live) return; try { localStorage.setItem("fin.signedin", "1"); } catch { /* storage blocked */ } setLoadError(null); setProfile(p); })
      .catch((e) => { if (live && !(e instanceof ApiError && e.status === 401)) setLoadError(errMsg(e)); });
    return () => { live = false; };
  }, [attempt, setProfile]);

  useEffect(() => {
    if (!("serviceWorker" in navigator)) return;
    if (process.env.NODE_ENV === "production") {
      navigator.serviceWorker.register("/sw.js").catch(() => {});
    } else {
      // Dev chunk URLs are not content-hashed, so a cache-first worker would serve stale code.
      navigator.serviceWorker.getRegistrations().then((rs) => rs.forEach((r) => r.unregister()));
      caches.keys().then((ks) => ks.forEach((k) => caches.delete(k)));
    }
  }, []);

  if (!profile && loadError) {
    return (
      <main className="mx-auto grid min-h-dvh w-full max-w-sm content-center gap-4 px-5 py-10 text-center">
        <h1 className="text-xl font-semibold tracking-tight">We couldn’t load your account</h1>
        <ErrorNote message={loadError} />
        <Button onClick={() => { setLoadError(null); setAttempt((n) => n + 1); }}>Try again</Button>
      </main>
    );
  }
  if (!profile) return <AppSkeleton />;

  // A bootstrapped admin must replace the password it was created with before using the app.
  if (profile.must_change_password) {
    return (
      <main className="mx-auto grid min-h-dvh w-full max-w-sm content-center gap-5 px-5 py-10">
        <div>
          <h1 className="text-2xl font-bold tracking-tight">Choose your own password</h1>
          <p className="mt-1 text-sm text-muted">This account was created with a temporary password. Set a new one to continue.</p>
        </div>
        <div className="rounded-2xl border border-border bg-surface p-5">
          <PasswordForm profile={profile} submitLabel="Save and continue" onDone={setProfile} />
        </div>
      </main>
    );
  }

  // First-run setup: currency, formats and timezone are chosen once, before anything else is shown.
  if (!profile.onboarded) return <Onboarding profile={profile} onDone={setProfile} />;

  const isActive = (href: string) => (href === "/" ? pathname === "/" : pathname.startsWith(href));

  return (
    <SessionContext.Provider value={{ profile, setProfile, refreshKey, bump, notify, openAdd }}>
      <a href="#main" className="sr-only focus:not-sr-only focus:fixed focus:left-3 focus:top-3 focus:z-50 focus:rounded-lg focus:bg-brand focus:px-4 focus:py-2 focus:text-brand-fg">Skip to content</a>
      <div className="min-h-dvh lg:grid lg:grid-cols-[auto_1fr]">
        {/* Sticky to the viewport (not the page), so its controls are always in reach. */}
        <aside
          className={cx(
            "hidden overflow-hidden border-r border-border bg-surface px-3 transition-[width] duration-200 ease-out lg:sticky lg:top-0 lg:flex lg:h-dvh lg:flex-col",
            collapsed ? "w-[4.5rem]" : "w-60",
          )}
        >
          {/* Every row below shares ROW (same height, same icon x-position) in both states,
              so collapsing only animates the width and fades labels: nothing jumps. */}
          <div className="mb-3 flex h-[61px] shrink-0 items-center">
            <button
              onClick={toggleSidebar}
              aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
              aria-expanded={!collapsed}
              title={collapsed ? "Expand sidebar" : "Collapse sidebar"}
              className="grid h-11 w-12 shrink-0 place-items-center rounded-xl text-muted hover:bg-surface-2 hover:text-fg"
            >
              <Icon name="sidebar" />
            </button>
            <span aria-hidden={collapsed} className={cx("ml-1 truncate whitespace-nowrap text-lg font-bold tracking-tight transition-opacity duration-150", collapsed && "opacity-0")}>
              Penny Pilot
            </span>
          </div>

          <button
            onClick={() => setAdding(true)}
            title={collapsed ? "Add transaction" : undefined}
            className={cx(ROW, "mb-3 bg-brand text-brand-fg hover:opacity-90")}
          >
            <Icon name="plus" />
            <span className={cx(LABEL, collapsed && "opacity-0")}>Add transaction</span>
          </button>

          <nav aria-label="Main" className="-mx-1 flex flex-1 flex-col gap-1 overflow-y-auto overflow-x-hidden px-1 py-1 pb-4">
            {NAV.map((n) => (
              <Link
                key={n.href}
                href={n.href}
                title={collapsed ? n.label : undefined}
                aria-current={isActive(n.href) ? "page" : undefined}
                className={cx(ROW, isActive(n.href) ? "bg-brand/10 text-brand" : "text-muted hover:bg-surface-2 hover:text-fg")}
              >
                <Icon name={n.icon} />
                <span className={cx(LABEL, collapsed && "opacity-0")}>{n.label}</span>
              </Link>
            ))}
          </nav>
        </aside>

        <div className="flex min-w-0 flex-col">
          <header className="sticky top-0 z-20 flex h-[61px] items-center justify-between border-b border-border bg-bg px-4">
            <span className="flex items-center gap-2 font-bold tracking-tight lg:hidden"><LogoMark className="size-8" />Penny Pilot</span>
            <span className="hidden lg:block" />
            <div className="flex items-center gap-1">
              {profile.is_admin && <Link href="/admin" className="hidden min-h-10 items-center rounded-full bg-surface-2 px-3 text-sm font-medium hover:bg-border sm:inline-flex">Admin</Link>}
              <Bell />
              <ThemeToggle />
              <Link href="/settings" className="ml-1 hidden rounded-full bg-surface-2 px-3 py-2 text-sm sm:block">{profile.display_name}</Link>
            </div>
          </header>
          <main id="main" tabIndex={-1} className="mx-auto w-full max-w-5xl flex-1 px-4 pb-[calc(7rem+env(safe-area-inset-bottom))] pt-5 lg:pb-10">
            <div key={pathname} className="page-enter">{children}</div>
          </main>
        </div>

        <nav aria-label="Main" className="fixed inset-x-0 bottom-0 z-20 grid grid-cols-5 border-t border-border bg-surface pb-[env(safe-area-inset-bottom)] lg:hidden">
          {MOBILE_NAV.slice(0, 2).map((n) => <MobileTab key={n.href} n={n} active={isActive(n.href)} />)}
          <button onClick={() => setAdding(true)} aria-label="Add transaction" className="-mt-5 grid place-items-center">
            <span className="grid size-14 place-items-center rounded-full bg-brand text-brand-fg shadow-lg"><Icon name="plus" className="size-7" /></span>
          </button>
          {MOBILE_NAV.slice(2).map((n) => <MobileTab key={n.href} n={n} active={isActive(n.href)} />)}
        </nav>
      </div>

      {toast && (
        <div key={toast.id} role={toast.action ? "status" : "alert"} className={cx("toast fixed inset-x-4 bottom-[calc(6rem+env(safe-area-inset-bottom))] z-40 mx-auto flex max-w-md items-center gap-2 rounded-2xl border bg-surface py-1.5 pl-4 pr-1.5 text-sm shadow-xl lg:bottom-6", toast.action ? "border-border" : "border-expense/40")}>
          <span className="min-w-0 flex-1 py-1.5">{toast.text}</span>
          {toast.action && <Button variant="soft" onClick={() => { toast.action?.run(); setToast(null); }}>{toast.action.label}</Button>}
          <button type="button" aria-label="Dismiss message" onClick={() => setToast(null)} className="grid size-11 shrink-0 place-items-center rounded-full text-muted hover:bg-surface-2">✕</button>
        </div>
      )}

      <Modal open={adding} onClose={() => setAdding(false)} title="Add transaction">
        <TxnForm onSaved={() => { setAdding(false); bump(); }} />
      </Modal>
    </SessionContext.Provider>
  );
}

function MobileTab({ n, active }: { n: { href: string; label: string; icon: string }; active: boolean }) {
  return (
    <Link href={n.href} aria-current={active ? "page" : undefined} className={cx("flex min-h-14 flex-col items-center justify-center gap-0.5 text-[0.6875rem]", active ? "text-brand" : "text-muted")}>
      <Icon name={n.icon} />
      {n.label}
    </Link>
  );
}
