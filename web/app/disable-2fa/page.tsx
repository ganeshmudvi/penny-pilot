"use client";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { Suspense, useEffect, useRef, useState } from "react";
import { api } from "@/lib/api";

export default function DisablePage() {
  return (
    <Suspense>
      <Disable />
    </Suspense>
  );
}

function Disable() {
  const token = useSearchParams().get("token") ?? "";
  const [state, setState] = useState<"working" | "ok" | string>(token ? "working" : "This link is missing its token. Open the link from the email again.");

  const sent = useRef(false); // the token is single-use, so never send it twice (React dev mode runs effects twice)
  useEffect(() => {
    if (!token || sent.current) return;
    sent.current = true;
    api("/auth/2fa/disable-confirm", { method: "POST", body: { token } })
      .then(() => setState("ok"))
      .catch((e) => setState(e instanceof Error ? e.message : "Something went wrong"));
  }, [token]);

  return (
    <main className="mx-auto grid min-h-dvh w-full max-w-sm content-center gap-6 px-5 py-10">
      <h1 className="text-3xl font-bold tracking-tight">Fin Tracker</h1>
      <div className="space-y-3 rounded-2xl border border-border bg-surface p-5 text-sm">
        {state === "working" && <p className="text-muted">Turning off two-factor…</p>}
        {state === "ok" && <><p className="font-semibold">Two-factor is off</p><p className="text-muted">You can turn it back on any time from Settings.</p></>}
        {state !== "working" && state !== "ok" && <p role="alert" className="text-expense">{state}</p>}
        <Link href="/" className="inline-flex min-h-11 w-full items-center justify-center rounded-xl bg-brand px-4 font-medium text-brand-fg">Open Fin Tracker</Link>
      </div>
    </main>
  );
}
