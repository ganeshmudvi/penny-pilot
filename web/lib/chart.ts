/** Categorical colours shared by every chart, in the order slices are assigned. */
export const PALETTE = ["#2563eb", "#f97316", "#10b981", "#a855f7", "#ef4444", "#14b8a6", "#eab308", "#ec4899", "#64748b"];

/** Short axis labels: 12,50,00,000 becomes 12.5Cr (or 125M), so they fit beside a chart. */
export function compactNumber(v: number, locale?: string): string {
  return new Intl.NumberFormat(locale, { notation: "compact", maximumFractionDigits: 1 }).format(v);
}
