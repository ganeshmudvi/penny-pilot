import { parseAmount } from "./format";

const MONTHS = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/**
 * Card statements print a summary above the transactions: "Total Amount Due" and a statement date. Reads both from the
 * rows the preview returns so the screen can offer to match the card's balance to what the issuer says. Returns null
 * when either is missing or unreadable (never guesses).
 */
export function statementOutstanding(rows: string[][], currency: string): { owedMinor: number; asOf: string } | null {
  let owed: number | null = null;
  let asOf: string | null = null;
  for (const row of rows.slice(0, 40)) {
    const cells = row.map((c) => (c ?? "").toString().trim());
    cells.forEach((c, i) => {
      const label = c.toLowerCase();
      const next = cells.slice(i + 1).find((x) => x !== "");
      if (next === undefined) return;
      if (owed === null && /^total (amount )?dues?( amount)?$/.test(label)) {
        const v = parseAmount(next.replace(/[^\d.,]/g, ""), currency);
        if (v !== null && v >= 0) owed = v;
      }
      if (asOf === null && /^statement date$/.test(label)) {
        const m = next.match(/(\d{1,2})[\s\-/]+([A-Za-z]{3})[A-Za-z]*[\s,\-/]+(\d{4})/);
        const mi = m ? MONTHS.indexOf(m[2].toLowerCase()) : -1;
        if (m && mi >= 0) asOf = `${m[3]}-${String(mi + 1).padStart(2, "0")}-${m[1].padStart(2, "0")}`;
      }
    });
  }
  return owed !== null && asOf !== null ? { owedMinor: owed, asOf } : null;
}
