import Link from "next/link";
import { Card, PageHeader } from "@/components/ui";

const LINKS = [
  { href: "/recurring", label: "Upcoming & recurring", hint: "Bills, income and what's due next" },
  { href: "/subscriptions", label: "Subscriptions", hint: "Monthly and yearly cost, renewals" },
  { href: "/accounts", label: "Accounts", hint: "Balances and account setup" },
  { href: "/investments", label: "Investments", hint: "SIPs, RDs, FDs and what you have put into each" },
  { href: "/loans", label: "Loans", hint: "What you owe, the interest and when each loan ends" },
  { href: "/networth", label: "Net worth", hint: "Assets, liabilities and the trend" },
  { href: "/goals", label: "Goals", hint: "Savings targets, sinking funds and progress" },
  { href: "/envelopes", label: "Envelopes", hint: "Give income a job, spend from the envelope" },
  { href: "/forecast", label: "Forecast", hint: "What your balance will be in the next 30 to 90 days" },
  { href: "/summary", label: "Month in review", hint: "Income, spending, top categories and budgets for a month" },
  { href: "/insights", label: "Insights", hint: "What changed, and month-to-month comparisons" },
  { href: "/import", label: "Import a statement", hint: "Bring in a bank or card CSV, review it, then add" },
  { href: "/settings", label: "Settings", hint: "Profile, currency, sign out" },
  { href: "/settings/categories", label: "Categories", hint: "Organize income and spending" },
  { href: "/transactions/deleted", label: "Deleted transactions", hint: "See them and bring them back" },
];

export default function MorePage() {
  return (
    <>
      <PageHeader title="More" />
      <Card className="!px-2 !py-0">
        <ul className="divide-y divide-border">
          {LINKS.map((l) => (
            <li key={l.href} className="py-2">
              <Link href={l.href} className="flex min-h-14 items-center justify-between rounded-xl px-3 py-3 hover:bg-surface-2">
                <span><span className="block font-medium">{l.label}</span><span className="text-sm text-muted">{l.hint}</span></span>
                <span aria-hidden className="text-muted">›</span>
              </Link>
            </li>
          ))}
        </ul>
      </Card>
    </>
  );
}
