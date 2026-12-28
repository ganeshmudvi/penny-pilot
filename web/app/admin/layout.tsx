"use client";
import Link from "next/link";
import { usePathname, useRouter } from "next/navigation";
import { useEffect, useState } from "react";
import { ApiError, api, errMsg, type Profile } from "@/lib/api";
import { CardListSkeleton } from "@/components/skeletons";
import { Button, ErrorNote, cx } from "@/components/ui";
import { LogoMark } from "@/components/logo";

const TABS = [
  { href: "/admin", label: "Overview" },
  { href: "/admin/users", label: "People" },
  { href: "/admin/activity", label: "Activity" },
  { href: "/admin/settings", label: "Settings" },
];

/** The operator's own app: separate from the money app, only for administrators. */
export default function AdminLayout({ children }: { children: React.ReactNode }) {
  const router = useRouter();
  const path = usePathname();
  const [me, setMe] = useState<Profile | null>(null);

  const [loadError, setLoadError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    // A 401 is handled inside api() (redirect to sign-in); other failures get a retry rather than a misleading sign-in bounce.
    api<Profile>("/me")
      .then((p) => (p.is_admin ? setMe(p) : router.replace("/")))
      .catch((e) => { if (!(e instanceof ApiError && e.status === 401)) setLoadError(errMsg(e)); });
  }, [router, attempt]);

  if (!me && loadError) {
    return (
      <main className="mx-auto grid min-h-dvh w-full max-w-sm content-center gap-4 px-5 py-10 text-center">
        <h1 className="text-xl font-semibold tracking-tight">We couldn’t open the admin area</h1>
        <ErrorNote message={loadError} />
        <Button onClick={() => { setLoadError(null); setAttempt((n) => n + 1); }}>Try again</Button>
      </main>
    );
  }
  if (!me) return <main className="mx-auto w-full max-w-5xl px-4 pt-20"><CardListSkeleton rows={6} /></main>;
  const active = (h: string) => (h === "/admin" ? path === "/admin" : path.startsWith(h));
  return (
    <div className="min-h-dvh">
      <header className="sticky top-0 z-20 border-b border-border bg-bg">
        <div className="mx-auto flex h-[61px] max-w-5xl items-center justify-between gap-3 px-4">
          <div className="flex items-center gap-2">
            <span className="flex items-center gap-2 font-bold tracking-tight"><LogoMark className="size-8" />Penny Pilot</span>
            <span className="rounded-full bg-brand/10 px-2 py-0.5 text-xs font-semibold text-brand">Admin</span>
          </div>
          <Link href="/" className="inline-flex min-h-11 items-center rounded-xl bg-surface-2 px-4 text-sm font-medium hover:bg-border sm:min-h-10">Back to app</Link>
        </div>
        <nav aria-label="Admin" className="mx-auto flex max-w-5xl gap-1 overflow-x-auto px-3">
          {TABS.map((t) => (
            <Link key={t.href} href={t.href} aria-current={active(t.href) ? "page" : undefined}
              className={cx("inline-flex min-h-11 shrink-0 items-center border-b-2 px-3 text-sm font-medium", active(t.href) ? "border-brand text-brand" : "border-transparent text-muted hover:text-fg")}>
              {t.label}
            </Link>
          ))}
        </nav>
      </header>
      <main className="mx-auto w-full max-w-5xl px-4 pb-16 pt-5">{children}</main>
    </div>
  );
}
