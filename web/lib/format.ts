const digitsCache = new Map<string, number>();

export function minorDigits(currency: string): number {
  let d = digitsCache.get(currency);
  if (d === undefined) {
    try {
      d = new Intl.NumberFormat("en", { style: "currency", currency }).resolvedOptions().maximumFractionDigits ?? 2;
    } catch {
      d = 2;
    }
    digitsCache.set(currency, d ?? 2);
  }
  return d ?? 2;
}

export function formatMoney(minor: number, currency: string, locale?: string): string {
  const d = minorDigits(currency);
  return new Intl.NumberFormat(locale, { style: "currency", currency }).format(minor / 10 ** d);
}

/** Parses user input like "1,234.50" into integer minor units. Returns null when invalid. */
export function parseAmount(input: string, currency: string): number | null {
  const d = minorDigits(currency);
  const cleaned = input.trim().replace(/[,\s]/g, "");
  if (!/^\d*\.?\d*$/.test(cleaned) || cleaned === "" || cleaned === ".") return null;
  const [whole, frac = ""] = cleaned.split(".");
  if (frac.length > d) return null;
  const minor = Number(whole || "0") * 10 ** d + Number(frac.padEnd(d, "0") || "0");
  return Number.isSafeInteger(minor) ? minor : null;
}

function groupInt(digits: string, locale?: string): string {
  try {
    const nf = new Intl.NumberFormat(locale, { useGrouping: true, maximumFractionDigits: 0 });
    const groupSep = nf.formatToParts(1234567).find((p) => p.type === "group")?.value ?? ",";
    const out = nf.format(BigInt(digits));
    // The decimal key is always ".", so a "." group separator (de-DE, es-ES...) would be ambiguous: use "," instead.
    return groupSep === "." ? out.replace(/\./g, ",") : out;
  } catch {
    return digits.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  }
}

/** Largest whole number of digits the API accepts for a currency (amounts are capped at 1e14 minor units). */
const maxIntDigits = (currency: string) => 14 - minorDigits(currency);

/**
 * Sanitises and formats what the user typed into an amount field: digits and a single "." only
 * (plus a leading "-" when allowed), at most the currency's decimal places, locale digit grouping.
 * Idempotent, so it is safe to run on every keystroke and on stored values.
 */
export function formatAmountInput(raw: string, currency: string, locale?: string, allowNegative = false): string {
  const d = minorDigits(currency);
  let s = raw.replace(/[^\d.\-]/g, "");
  const neg = allowNegative && s.startsWith("-");
  s = s.replace(/-/g, "");
  const dot = s.indexOf(".");
  let int = dot === -1 ? s : s.slice(0, dot);
  const frac: string | null = dot === -1 || d === 0 ? null : s.slice(dot + 1).replace(/\./g, "").slice(0, d);
  int = int.replace(/^0+(?=\d)/, "").slice(0, maxIntDigits(currency));
  if (frac !== null && int === "") int = "0";
  return (neg ? "-" : "") + (int === "" ? "" : groupInt(int, locale)) + (frac !== null ? "." + frac : "");
}

export function minorToInput(minor: number, currency: string): string {
  const d = minorDigits(currency);
  return (minor / 10 ** d).toFixed(d);
}

// The signed-in user's locale and timezone, set by the app shell whenever the profile loads or changes.
let activeLocale: string | undefined;
let activeTz: string | undefined;
export function setFormatPrefs(locale?: string, timezone?: string) {
  activeLocale = locale || undefined;
  activeTz = timezone || undefined;
}

/** Today as YYYY-MM-DD in the user's profile timezone (what the server uses to decide what is due), else the device's. */
export function todayStr(): string {
  const n = new Date();
  if (activeTz) {
    try {
      // The "en-CA" locale formats dates as YYYY-MM-DD.
      return new Intl.DateTimeFormat("en-CA", { timeZone: activeTz, year: "numeric", month: "2-digit", day: "2-digit" }).format(n);
    } catch {
      // unknown timezone name: fall through to the device clock
    }
  }
  return `${n.getFullYear()}-${String(n.getMonth() + 1).padStart(2, "0")}-${String(n.getDate()).padStart(2, "0")}`;
}

export function fmtDate(iso: string, opts: Intl.DateTimeFormatOptions = { month: "short", day: "numeric" }): string {
  const [y, m, d] = iso.split("-").map(Number);
  return new Date(y, m - 1, d).toLocaleDateString(activeLocale, opts);
}

export function addDays(iso: string, days: number): string {
  const [y, m, d] = iso.split("-").map(Number);
  const dt = new Date(y, m - 1, d + days);
  return `${dt.getFullYear()}-${String(dt.getMonth() + 1).padStart(2, "0")}-${String(dt.getDate()).padStart(2, "0")}`;
}

/** The Transactions screen with these filters on. Empty ones are left out. */
export function txnsHref(filters: Record<string, string | null | undefined>): string {
  const p = new URLSearchParams();
  Object.entries(filters).forEach(([k, v]) => v && p.set(k, v));
  return `/transactions?${p}`;
}

export function monthStart(iso: string): string {
  return iso.slice(0, 7) + "-01";
}

export function monthEnd(iso: string): string {
  const [y, m] = iso.split("-").map(Number);
  const dt = new Date(y, m, 0);
  return `${dt.getFullYear()}-${String(dt.getMonth() + 1).padStart(2, "0")}-${String(dt.getDate()).padStart(2, "0")}`;
}

/** Narrow currency symbol for a code in the user's locale, e.g. INR -> "₹", USD -> "$". */
export function currencySymbol(currency: string, locale?: string): string {
  try {
    const parts = new Intl.NumberFormat(locale, { style: "currency", currency, currencyDisplay: "narrowSymbol" }).formatToParts(0);
    return parts.find((p) => p.type === "currency")?.value ?? currency;
  } catch {
    return currency;
  }
}

/** Number-format locales offered in settings, with the one usually paired with each currency. */
export const LOCALES = ["en-US", "en-GB", "en-IN", "en-CA", "en-AU", "de-DE", "fr-FR", "es-ES", "pt-BR", "ja-JP"];
const CURRENCY_LOCALE: Record<string, string> = {
  USD: "en-US", GBP: "en-GB", INR: "en-IN", CAD: "en-CA", AUD: "en-AU", JPY: "ja-JP", BRL: "pt-BR",
};
export function suggestedLocale(currency: string): string | null {
  return CURRENCY_LOCALE[currency] ?? null;
}

/** The URL as a string only when it is http(s); anything else (javascript:, data:, relative) is rejected. */
export function httpUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  try {
    const u = new URL(raw.trim());
    return u.protocol === "http:" || u.protocol === "https:" ? u.href : null;
  } catch {
    return null;
  }
}
