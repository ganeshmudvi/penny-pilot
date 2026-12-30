"use client";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { Suspense, useState } from "react";
import { api, errMsg, type Account, type CurrenciesResp, type CurrencyMode, type CurrencyPreview, type Profile } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { LOCALES, formatMoney, fmtDate, suggestedLocale } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { SignInCard } from "@/components/signin-card";
import { DevicesCard } from "@/components/devices-card";
import { TwoFactorCard } from "@/components/twofa-card";
import { DataCard } from "@/components/data-card";
import { Button, Card, CardTitle, ErrorNote, Field, Input, Modal, PageHeader, Select } from "@/components/ui";

const TZ_ALIASES: Record<string, string> = {
  "Asia/Calcutta": "Asia/Kolkata", "Asia/Katmandu": "Asia/Kathmandu", "Asia/Rangoon": "Asia/Yangon", "Asia/Saigon": "Asia/Ho_Chi_Minh",
  "Asia/Dacca": "Asia/Dhaka", "Europe/Kiev": "Europe/Kyiv", "America/Buenos_Aires": "America/Argentina/Buenos_Aires",
  "America/Indianapolis": "America/Indiana/Indianapolis", "Atlantic/Faeroe": "Atlantic/Faroe", "Pacific/Truk": "Pacific/Chuuk",
};

function ProfileCard() {
  const { profile, setProfile } = useSession();
  const [p, setP] = useState(profile);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  // Browsers list some legacy names (Asia/Calcutta) that the server's tz database spells differently.
  const tzs = [...new Set((typeof Intl.supportedValuesOf === "function" ? Intl.supportedValuesOf("timeZone") : [profile.timezone]).map((t) => TZ_ALIASES[t] ?? t))].sort();
  const set = <K extends keyof Profile>(k: K, v: Profile[K]) => setP({ ...p, [k]: v });

  async function save(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    if (problem) return setMsg({ ok: false, text: problem });
    try {
      const updated = await api<Profile>("/me", {
        method: "PATCH",
        body: { display_name: p.display_name, timezone: p.timezone, locale: p.locale, date_format: p.date_format, first_day_of_week: p.first_day_of_week },
      });
      setProfile(updated);
      setMsg({ ok: true, text: "Saved" });
    } catch (err) {
      setMsg({ ok: false, text: errMsg(err, "Couldn’t save your profile. Try again.") });
    }
  }
  return (
    <Card>
      <CardTitle>Profile</CardTitle>
      <form onSubmit={save} noValidate className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field label="Name"><Input required data-missing="Your name can’t be blank. It appears in the header and your dashboard greeting." value={p.display_name} onChange={(e) => set("display_name", e.target.value)} /></Field>
        <Field label="Email"><Input disabled value={p.email} /></Field>
        <Field label="Timezone" hint="Used to decide when recurring items are due.">
          <Select value={p.timezone} onChange={(e) => set("timezone", e.target.value)}>
            {!tzs.includes(p.timezone) && <option>{p.timezone}</option>}
            {tzs.map((t) => <option key={t}>{t}</option>)}
          </Select>
        </Field>
        <Field label="Number format" hint="How amounts and dates are written.">
          <Select value={p.locale} onChange={(e) => set("locale", e.target.value)}>
            {!LOCALES.includes(p.locale) && <option value={p.locale}>{p.locale}</option>}
            {LOCALES.map((l) => <option key={l} value={l}>{l} · {new Intl.NumberFormat(l).format(1234567.89)}</option>)}
          </Select>
        </Field>
        <Field label="First day of week">
          <Select value={p.first_day_of_week} onChange={(e) => set("first_day_of_week", Number(e.target.value))}>
            <option value={0}>Sunday</option><option value={1}>Monday</option><option value={6}>Saturday</option>
          </Select>
        </Field>
        <div className="flex items-center gap-3 sm:col-span-2">
          <Button type="submit">Save profile</Button>
          {msg && <span role="status" className={msg.ok ? "text-sm text-income" : "text-sm text-expense"}>{msg.text}</span>}
        </div>
      </form>
    </Card>
  );
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

const MODE_COPY: Record<CurrencyMode, { title: string; body: (to: string, from: string) => string }> = {
  convert: {
    title: "Convert everything at today's rate",
    body: (to, from) => `Your accounts, transactions, recurring items and budgets are converted from ${from} to ${to}. Use this if you really moved your money into ${to}.`,
  },
  relabel: {
    title: "Just change the currency label",
    body: (to) => `Every amount keeps its number and is simply shown in ${to}, with no exchange rate applied. Use this if ${to} was what you meant all along.`,
  },
  keep: {
    title: "Keep my accounts as they are",
    body: (to, from) => `Existing accounts stay in ${from}. New accounts default to ${to}, and the dashboard, budgets and totals are reported in ${to} using the daily rate.`,
  },
};

function BaseCurrencyCard() {
  const { profile, setProfile, bump } = useSession();
  const currencies = useApi<CurrenciesResp>("/fx/currencies");
  const accounts = useApi<Account[]>("/accounts");
  const mismatched = (accounts.data ?? []).filter((a) => !a.archived && a.currency !== profile.base_currency);
  const [target, setTarget] = useState(profile.base_currency);
  const [preview, setPreview] = useState<CurrencyPreview | null>(null);
  const [mode, setMode] = useState<CurrencyMode>("convert");
  const [useLocale, setUseLocale] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function open(currency = target) {
    setError(null);
    try {
      const pv = await api<CurrencyPreview>("/me/base-currency/preview", { method: "POST", body: { currency } });
      setPreview(pv);
      // No accounts to touch => the only sensible choice is to just switch.
      setMode(pv.accounts.length === 0 ? "keep" : "convert");
      setUseLocale(true);
    } catch (e) {
      setError(errMsg(e, "Couldn’t load the conversion preview. Try again."));
    }
  }

  async function apply() {
    if (!preview) return;
    setBusy(true);
    setError(null);
    try {
      await api("/me/base-currency", { method: "POST", body: { currency: preview.to, mode } });
    } catch (e) {
      setError(errMsg(e, "Couldn’t change the currency. Nothing was changed."));
      setBusy(false);
      return;
    }
    // The change is committed. Everything below is best-effort so the modal can never be
    // left open offering to run a second (double) conversion.
    try {
      const loc = suggestedLocale(preview.to);
      if (useLocale && loc && loc !== profile.locale) await api("/me", { method: "PATCH", body: { locale: loc } });
    } catch {
      // keep the previous number format; the user can change it under Profile
    }
    try {
      setProfile(await api<Profile>("/me"));
    } catch {
      // The switch itself succeeded; the next page load picks up the new profile.
    } finally {
      setPreview(null);
      setBusy(false);
      bump(); // reload whatever page data is on screen
    }
  }

  function closePreview() {
    setPreview(null);
    setError(null);
  }

  const suggested = preview ? suggestedLocale(preview.to) : null;
  const money = (minor: number | null, cur: string) => (minor === null ? "n/a" : formatMoney(minor, cur, profile.locale));

  return (
    <Card>
      <CardTitle>Currency</CardTitle>
      <div className="max-w-md">
        <label htmlFor="base-currency" className="mb-1 block text-xs font-medium text-muted">Base currency</label>
        {/* Control and button share one row so they line up; the hint sits below the pair. */}
        <div className="flex items-center gap-2">
          <Select id="base-currency" className="min-w-0 flex-1" value={target} onChange={(e) => setTarget(e.target.value)} aria-describedby="base-currency-hint">
            {(currencies.data?.items ?? [{ code: profile.base_currency, name: "" }]).map((c) => (
              <option key={c.code} value={c.code}>{c.code}{c.name ? ` · ${c.name}` : ""}</option>
            ))}
          </Select>
          <Button type="button" className="shrink-0" disabled={target === profile.base_currency} onClick={() => open()}>Change…</Button>
        </div>
        {target === profile.base_currency && <p className="mt-1.5 text-xs text-muted">Pick a different currency to change your base currency.</p>}
        <p id="base-currency-hint" className="mt-1.5 text-xs text-muted">
          Used for new accounts, budgets and dashboard totals.
          {currencies.data?.rates_as_of && ` Rates from Frankfurter, as of ${fmtDate(currencies.data.rates_as_of, { month: "short", day: "numeric", year: "numeric" })}; refreshed daily.`}
        </p>
      </div>
      {mismatched.length > 0 && (
        <div role="status" className="mt-3 rounded-xl border border-warn/40 bg-warn/10 p-3 text-sm">
          <p>
            <span className="font-medium">{mismatched.length === 1 ? `${mismatched[0].name} is` : `${mismatched.length} accounts are`} in {[...new Set(mismatched.map((a) => a.currency))].join(", ")}</span>{" "}
            but your base currency is {profile.base_currency}. Convert them (at today&apos;s rate), or relabel them as {profile.base_currency} if only the label was wrong.
          </p>
          <Button variant="soft" className="mt-2" onClick={() => open(profile.base_currency)}>Fix account currencies…</Button>
        </div>
      )}
      {!preview && <div className="mt-3"><ErrorNote message={error} /></div>}

      <Modal open={!!preview} locked={busy} onClose={closePreview} title={preview ? (preview.to === profile.base_currency ? `Bring accounts into ${preview.to}` : `Change base currency to ${preview.to}`) : ""}>
        {preview && (
          <div className="space-y-4">
            {preview.accounts.length === 0 && preview.rate !== null && (
              <p className="rounded-xl bg-surface-2 px-3 py-2 text-sm">
                1 {preview.from} = <span className="font-semibold">{preview.rate.toLocaleString(profile.locale, { maximumFractionDigits: 6 })} {preview.to}</span>
                {preview.rate_as_of && <span className="text-muted"> · rate of {fmtDate(preview.rate_as_of, { month: "short", day: "numeric", year: "numeric" })}</span>}
              </p>
            )}

            {preview.accounts.length === 0 ? (
              <p className="text-sm text-muted">All your accounts are already in {preview.to}. Only the default and reporting currency will change (budgets are converted).</p>
            ) : (
              <fieldset className="space-y-2">
                <legend className="mb-1 text-sm font-medium">What should happen to your existing data?</legend>
                {(["convert", "relabel", "keep"] as CurrencyMode[]).filter((m) => m !== "keep" || preview.to !== profile.base_currency).map((m) => (
                  <label key={m} className={`flex cursor-pointer gap-3 rounded-xl border p-3 ${mode === m ? "border-brand bg-brand/5" : "border-border"}`}>
                    <input type="radio" name="mode" value={m} checked={mode === m} onChange={() => setMode(m)} className="mt-1 size-4 accent-[var(--brand)]" />
                    <span>
                      <span className="block text-sm font-medium">{MODE_COPY[m].title}</span>
                      <span className="block text-sm text-muted">{MODE_COPY[m].body(preview.to, [...new Set(preview.accounts.map((a) => a.currency))].join(", ") || preview.from)}</span>
                    </span>
                  </label>
                ))}
              </fieldset>
            )}

            {preview.accounts.length > 0 && mode !== "keep" && (
              <div>
                <p className="mb-1 text-sm font-medium">Account balances after the change</p>
                <ul className="divide-y divide-border rounded-xl border border-border text-sm">
                  {preview.accounts.map((a) => (
                    <li key={a.id} className="px-3 py-2">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <span>{a.name}</span>
                        <span className="tabular">
                          <span className="text-muted">{money(a.balance_minor, a.currency)}</span>
                          <span aria-hidden> → </span>
                          <span className="sr-only"> becomes </span>
                          <span className="font-semibold">{money(mode === "convert" ? a.converted_balance_minor : a.relabeled_balance_minor, preview.to)}</span>
                        </span>
                      </div>
                      <p className="mt-0.5 text-xs text-muted">
                        {mode === "convert"
                          ? a.rate !== null
                            ? `Rate: 1 ${a.currency} = ${a.rate.toLocaleString(profile.locale, { maximumFractionDigits: 6 })} ${preview.to}${a.rate_as_of ? ` · ${fmtDate(a.rate_as_of, { month: "short", day: "numeric", year: "numeric" })}` : ""}`
                            : "No exchange rate available"
                          : `No conversion: ${a.currency} amounts are kept as-is and relabelled ${preview.to}`}
                      </p>
                    </li>
                  ))}
                </ul>
                <p className="mt-2 text-xs text-muted">
                  {plural(preview.transactions, "transaction")}, {plural(preview.recurring_rules, "recurring item")} and {plural(preview.budgets, "budget")} will be updated.
                  {mode === "convert" && " Every past transaction uses today's rate, not the rate on its own date. Converting back later may differ slightly because of rounding."}
                </p>
              </div>
            )}

            {suggested && suggested !== profile.locale && (
              <label className="flex items-center gap-2 text-sm">
                <input type="checkbox" checked={useLocale} onChange={(e) => setUseLocale(e.target.checked)} className="size-5 accent-[var(--brand)]" />
                Also use {suggested} number formatting ({new Intl.NumberFormat(suggested, { style: "currency", currency: preview.to }).format(1234567.89)})
              </label>
            )}

<div role="alert"><ErrorNote message={error} /></div>
            <div className="flex gap-2">
              <Button variant="ghost" className="flex-1" disabled={busy} onClick={closePreview}>Cancel</Button>
              <Button className="flex-1" disabled={busy} onClick={apply}>
                {busy
                  ? "Applying…"
                  : preview.to === profile.base_currency
                    ? `Update accounts to ${preview.to}`
                    : mode === "convert"
                      ? `Convert everything to ${preview.to}`
                      : mode === "relabel"
                        ? `Relabel as ${preview.to}`
                        : `Switch to ${preview.to}`}
              </Button>
            </div>
          </div>
        )}
      </Modal>
    </Card>
  );
}

export default function SettingsPage() {
  const router = useRouter();
  const { profile } = useSession();
  const [signOutError, setSignOutError] = useState<string | null>(null);
  const [signingOut, setSigningOut] = useState(false);
  async function signOut() {
    setSigningOut(true);
    setSignOutError(null);
    try {
      await api("/auth/logout", { method: "POST", body: {} });
      try { localStorage.removeItem("fin.signedin"); } catch { /* storage blocked */ }
      router.replace("/login");
    } catch (e) {
      setSignOutError(errMsg(e, "Couldn’t sign you out. Try again."));
      setSigningOut(false);
    }
  }
  return (
    <>
      <PageHeader title="Settings" />
      <div className="grid grid-cols-1 max-w-3xl gap-4">
        <ProfileCard />
        <BaseCurrencyCard />
        <Suspense><SignInCard /></Suspense>
        <TwoFactorCard />
        <DevicesCard />
        <Card className="!p-2">
          {[
            { href: "/settings/categories", title: "Categories", about: "Organize how income and spending are grouped" },
            { href: "/settings/import-rules", title: "Import rules", about: "Which category a payee gets when you import a statement" },
            { href: "/settings/tags", title: "Tags", about: "Rename, combine or remove tags" },
            { href: "/transactions/deleted", title: "Deleted transactions", about: "See them and bring them back" },
          ].map((l) => (
            <Link key={l.href} href={l.href} className="flex min-h-14 items-center justify-between gap-3 rounded-xl px-3 py-2 hover:bg-surface-2">
              <span>
                <span className="block font-medium">{l.title}</span>
                <span className="text-sm text-muted">{l.about}</span>
              </span>
              <span aria-hidden className="text-muted">›</span>
            </Link>
          ))}
        </Card>
        <DataCard profile={profile} />
        <Card>
          <CardTitle>Session</CardTitle>
          <ErrorNote message={signOutError} />
          <Button variant="soft" disabled={signingOut} onClick={signOut} className={signOutError ? "mt-3" : undefined}>{signingOut ? "Signing out…" : "Sign out"}</Button>
        </Card>
      </div>
    </>
  );
}
