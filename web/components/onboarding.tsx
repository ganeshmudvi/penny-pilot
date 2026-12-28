"use client";

import { useEffect, useMemo, useState } from "react";
import { api, errMsg, type CurrenciesResp, type Profile } from "@/lib/api";
import { LOCALES, formatMoney, parseAmount, setFormatPrefs, suggestedLocale } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { LogoMark } from "./logo";
import { SessionContext } from "./session";
import { AmountInput, Button, ErrorNote, Field, Input, Select } from "./ui";

// Regions whose currency isn't obvious from the code alone. Anything not listed here and not in the euro area falls back to USD.
const REGION_CURRENCY: Record<string, string> = {
  IN: "INR", US: "USD", GB: "GBP", CA: "CAD", AU: "AUD", NZ: "NZD", JP: "JPY", BR: "BRL", MX: "MXN", CH: "CHF",
  CN: "CNY", KR: "KRW", SG: "SGD", AE: "AED", ZA: "ZAR", SE: "SEK", NO: "NOK", DK: "DKK", PL: "PLN", TR: "TRY",
  HK: "HKD", TH: "THB", ID: "IDR", MY: "MYR", PH: "PHP", IL: "ILS", CZ: "CZK", HU: "HUF", RO: "RON",
};
const EURO_REGIONS = new Set(["DE", "FR", "ES", "IT", "NL", "BE", "AT", "PT", "IE", "FI", "GR", "SK", "SI", "LT", "LV", "EE", "LU", "MT", "CY", "HR"]);
const TZ_ALIASES: Record<string, string> = { "Asia/Calcutta": "Asia/Kolkata", "Asia/Katmandu": "Asia/Kathmandu", "Asia/Saigon": "Asia/Ho_Chi_Minh", "Europe/Kiev": "Europe/Kyiv" };
const ACCOUNT_TYPES = [
  { value: "bank", label: "Bank account" },
  { value: "cash", label: "Cash" },
  { value: "wallet", label: "Wallet" },
  { value: "savings", label: "Savings" },
];

// The device's timezone is a stronger hint than its display language (an en-GB laptop in Mumbai is still in India).
const TZ_REGION: Record<string, string> = {
  "Asia/Kolkata": "IN", "Asia/Calcutta": "IN", "Europe/London": "GB", "Asia/Tokyo": "JP", "America/Sao_Paulo": "BR",
  "Asia/Singapore": "SG", "Asia/Dubai": "AE", "Africa/Johannesburg": "ZA", "America/Toronto": "CA", "America/Vancouver": "CA",
  "America/Mexico_City": "MX", "Europe/Zurich": "CH", "Asia/Shanghai": "CN", "Asia/Seoul": "KR", "Pacific/Auckland": "NZ",
  "America/New_York": "US", "America/Chicago": "US", "America/Denver": "US", "America/Los_Angeles": "US",
  "Europe/Berlin": "DE", "Europe/Paris": "FR", "Europe/Madrid": "ES", "Europe/Rome": "IT", "Europe/Amsterdam": "NL",
};
function browserRegion(): string | null {
  try {
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (TZ_REGION[tz]) return TZ_REGION[tz];
    if (tz.startsWith("Australia/")) return "AU";
  } catch { /* fall through to the language */ }
  try {
    const l = new Intl.Locale(navigator.language);
    return (l.region ?? l.maximize().region ?? null)?.toUpperCase() ?? null;
  } catch {
    return null;
  }
}
function guessCurrency(codes: string[]): string {
  const r = browserRegion();
  const g = r ? (EURO_REGIONS.has(r) ? "EUR" : REGION_CURRENCY[r]) : undefined;
  return g && codes.includes(g) ? g : "USD";
}
function guessLocale(currency: string): string {
  const fromCurrency = suggestedLocale(currency);
  if (fromCurrency) return fromCurrency;
  const lang = typeof navigator !== "undefined" ? navigator.language : "en-US";
  return LOCALES.find((l) => l === lang) ?? LOCALES.find((l) => l.split("-")[0] === lang.split("-")[0]) ?? "en-US";
}
function guessWeekStart(locale: string): number {
  try {
    const info = (new Intl.Locale(locale) as unknown as { weekInfo?: { firstDay: number }; getWeekInfo?: () => { firstDay: number } });
    const d = (info.getWeekInfo?.() ?? info.weekInfo)?.firstDay; // 1 = Monday ... 7 = Sunday
    if (d === 6) return 6;
    if (d === 7) return 0;
    if (d === 1) return 1;
  } catch { /* older browsers */ }
  return 1;
}
const localeName = (l: string) => {
  try { return new Intl.DisplayNames([l], { type: "region" }).of(l.split("-")[1] ?? "US") ?? l; } catch { return l; }
};

/** First-run setup shown once after the first sign-in: the four settings (prefilled from the browser) and an optional first account. */
export function Onboarding({ profile, onDone }: { profile: Profile; onDone: (p: Profile) => void }) {
  const [step, setStep] = useState<"settings" | "account">("settings");
  const [currencies, setCurrencies] = useState<CurrenciesResp["items"]>([]);
  const [currency, setCurrency] = useState(profile.base_currency);
  const [locale, setLocale] = useState(profile.locale);
  const [localeTouched, setLocaleTouched] = useState(false);
  const [timezone, setTimezone] = useState(profile.timezone);
  const [week, setWeek] = useState(profile.first_day_of_week);
  const [saved, setSaved] = useState<Profile | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [acct, setAcct] = useState({ name: "", type: "bank", opening: "" });

  const tzs = useMemo(() => {
    const list = typeof Intl.supportedValuesOf === "function" ? Intl.supportedValuesOf("timeZone") : [];
    return [...new Set(list.map((t) => TZ_ALIASES[t] ?? t))].sort();
  }, []);

  useEffect(() => {
    let live = true;
    api<CurrenciesResp>("/fx/currencies")
      .then((r) => {
        if (!live) return;
        setCurrencies(r.items);
        const c = guessCurrency(r.items.map((i) => i.code));
        const l = guessLocale(c);
        // A timezone already set on the account (the default admin gets the server's TZ) beats the device's guess.
        let tz = profile.timezone;
        if (tz === "UTC") {
          try { tz = TZ_ALIASES[Intl.DateTimeFormat().resolvedOptions().timeZone] ?? Intl.DateTimeFormat().resolvedOptions().timeZone; } catch { /* keep default */ }
        }
        setCurrency(c); setLocale(l); setTimezone(tz); setWeek(guessWeekStart(l));
      })
      .catch(() => live && setLoadFailed(true));
    return () => { live = false; };
  }, [profile.timezone]);

  const locales = LOCALES.includes(locale) ? LOCALES : [locale, ...LOCALES];
  const tzList = tzs.includes(timezone) ? tzs : [timezone, ...tzs];

  function pickCurrency(c: string) {
    setCurrency(c);
    if (!localeTouched) {
      const l = guessLocale(c);
      setLocale(l);
      setWeek(guessWeekStart(l));
    }
  }

  const preview = (() => {
    try { return `${formatMoney(123456789, currency, locale)} · ${new Date(2026, 11, 15).toLocaleDateString(locale, { day: "numeric", month: "short", year: "numeric" })}`; } catch { return ""; }
  })();

  async function saveSettings(e: React.FormEvent<HTMLFormElement>) {
    const problem = checkForm(e);
    if (problem) return setError(problem);
    setBusy(true);
    setError(null);
    try {
      const p = await api<Profile>("/me/onboarding", { method: "POST", body: { base_currency: currency, locale, timezone, first_day_of_week: week } });
      setFormatPrefs(p.locale, p.timezone);
      setSaved(p);
      setStep("account");
    } catch (err) {
      setError(errMsg(err, "Couldn’t save your setup. Nothing was changed, so try once more."));
    } finally {
      setBusy(false);
    }
  }

  async function addAccount(e: React.FormEvent<HTMLFormElement>) {
    const problem = checkForm(e);
    if (problem) return setError(problem);
    if (!saved) return;
    setBusy(true);
    setError(null);
    try {
      const opening = acct.opening.trim() === "" ? 0 : parseAmount(acct.opening.replace(/^-/, ""), saved.base_currency);
      if (opening === null) {
        setError("That opening balance doesn’t look like an amount. Try something like 25,000.00.");
        setBusy(false);
        return;
      }
      await api("/accounts", { method: "POST", body: { name: acct.name.trim(), type: acct.type, currency: saved.base_currency, opening_balance_minor: opening } });
      onDone(saved);
    } catch (err) {
      setError(errMsg(err, "Couldn’t add that account. Your settings are saved; you can add it from Accounts instead."));
      setBusy(false);
    }
  }

  return (
    // The amount field reads the signed-in profile, so give it the settings just chosen.
    <SessionContext.Provider value={{ profile: saved ?? profile, setProfile: () => {}, refreshKey: 0, bump: () => {}, notify: () => {}, openAdd: () => {} }}>
    <main className="mx-auto grid min-h-dvh w-full max-w-md content-center gap-5 px-5 py-10 pb-[max(2.5rem,env(safe-area-inset-bottom))]">
      <div>
        <LogoMark className="mb-4 size-12" />
        <p className="text-xs font-medium uppercase tracking-wide text-muted">Step {step === "settings" ? 1 : 2} of 2</p>
        <h1 className="mt-1 text-2xl font-bold tracking-tight">{step === "settings" ? `Welcome, ${profile.display_name}` : "Add your first account"}</h1>
        <p className="mt-1 text-sm text-muted">
          {step === "settings"
            ? "We’ve guessed these from your device. Check them now, because your currency decides how everything is totalled."
            : "Optional. Add an account so the dashboard has something to show, or skip and add one later from Accounts."}
        </p>
      </div>

      {step === "settings" && (
        <form onSubmit={saveSettings} noValidate className="grid grid-cols-1 gap-4 rounded-2xl border border-border bg-surface p-5">
          {loadFailed && <ErrorNote message="We couldn’t load the currency list. Check your connection and refresh to try again." />}
          <Field label="Base currency" hint="Totals and budgets are shown in this currency.">
            <Select value={currency} onChange={(e) => pickCurrency(e.target.value)} disabled={currencies.length === 0}>
              {currencies.length === 0 && <option value={currency}>{currency}</option>}
              {currencies.map((c) => <option key={c.code} value={c.code}>{c.code} · {c.name}</option>)}
            </Select>
          </Field>
          <Field label="Number and date format">
            <Select value={locale} onChange={(e) => { setLocale(e.target.value); setLocaleTouched(true); setWeek(guessWeekStart(e.target.value)); }}>
              {locales.map((l) => <option key={l} value={l}>{localeName(l)} ({l})</option>)}
            </Select>
          </Field>
          {preview && <p className="-mt-2 rounded-xl bg-surface-2 px-3 py-2 text-sm" aria-live="polite">Looks like: <span className="font-medium">{preview}</span></p>}
          <Field label="Timezone" hint="Decides when recurring items fall due.">
            <Select value={timezone} onChange={(e) => setTimezone(e.target.value)}>
              {tzList.map((t) => <option key={t} value={t}>{t}</option>)}
            </Select>
          </Field>
          <Field label="Week starts on">
            <Select value={week} onChange={(e) => setWeek(Number(e.target.value))}>
              <option value={0}>Sunday</option><option value={1}>Monday</option><option value={6}>Saturday</option>
            </Select>
          </Field>
          {error && <ErrorNote message={error} />}
          <Button type="submit" disabled={busy || currencies.length === 0}>{busy ? "Saving…" : "Continue"}</Button>
        </form>
      )}

      {step === "account" && saved && (
        <form onSubmit={addAccount} noValidate className="grid grid-cols-1 gap-4 rounded-2xl border border-border bg-surface p-5">
          <Field label="Account name">
            <Input required data-autofocus maxLength={100} data-missing="Name the account so you can tell it apart later, for example “HDFC Savings”." value={acct.name} onChange={(e) => setAcct({ ...acct, name: e.target.value })} placeholder="Everyday checking" />
          </Field>
          <Field label="Type">
            <Select value={acct.type} onChange={(e) => setAcct({ ...acct, type: e.target.value })}>
              {ACCOUNT_TYPES.map((t) => <option key={t.value} value={t.value}>{t.label}</option>)}
            </Select>
          </Field>
          <Field label={`Balance today (${saved.base_currency})`} hint="What the account holds right now. Leave blank for zero.">
            <AmountInput currency={saved.base_currency} value={acct.opening} onChange={(e) => setAcct({ ...acct, opening: e.target.value })} placeholder="0.00" />
          </Field>
          {error && <ErrorNote message={error} />}
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <Button type="submit" disabled={busy}>{busy ? "Adding…" : "Add account"}</Button>
            <Button type="button" variant="ghost" disabled={busy} onClick={() => onDone(saved)}>Skip for now</Button>
          </div>
          <p className="text-center text-xs text-muted">Credit cards need a limit, so add those from Accounts.</p>
        </form>
      )}
    </main>
    </SessionContext.Provider>
  );
}
