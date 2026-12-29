"use client";
import type { BalanceCheck, BillCheck, OtherBalance } from "@/lib/api";
import { addDays, fmtDate } from "@/lib/format";
import { Card, Money, cx } from "./ui";

export type OpeningChoice = "statement" | "keep";

const day = (d: string) => fmtDate(d, { month: "short", day: "numeric", year: "numeric" });

/** What the statement says about the account's balance. A question only when there are two possible answers. */
export function StatementBalance({ check: c, account, currency, choice, onChoose, missing }: {
  check: BalanceCheck; account: string; currency: string; choice: OpeningChoice | null; onChoose: (c: OpeningChoice) => void; missing: boolean;
}) {
  const money = (minor: number) => <Money minor={minor} currency={currency} className="font-semibold text-fg" />;

  const unclear = !c.adds_up && (
    <p className="mb-3 rounded-xl bg-warn/10 px-3 py-2 text-sm text-warn">The transactions we read don’t add up to the statement’s own opening and closing balance, so a row may be missing or misread. Check them below. We won’t use the statement’s opening balance.</p>
  );
  if (c.kind === "unclear") return unclear;
  if (c.kind === "differs") {
    return (
      <p className="mb-3 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
        On {day(c.to)} the statement ends with {money(c.statement_closing_minor ?? 0)}, but {account} will show {money(c.balance_at_end_minor)}. A transaction may be missing, skipped or added twice, or the opening balance may be off. Importing this statement doesn’t change your opening balance.
      </p>
    );
  }
  if (c.kind === "set") {
    const off = c.first_entry_on === null ? c.off_with_statement_minor : c.off_with_keep_minor;
    return (
      <>
        {unclear}
        <div className="mb-3 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
          <p>
            {c.first_entry_on === null
              ? <>{account} will start with the statement’s opening balance of {money(c.statement_opening_minor ?? 0)} on {day(c.from)}, so it holds {money(c.balance_with_statement_minor ?? 0)} after this import.</>
              : <>This statement starts before your first entry, so the opening balance of {account} moves back to {day(c.from)} and becomes {money(c.keep_opening_minor)}. The balance you had before those older entries stays the same.</>}
          </p>
          {off !== null && <p className="mt-2 text-warn">On {day(c.to)} that is {money(Math.abs(off))} {off > 0 ? "more" : "less"} than the statement’s closing balance. A transaction may be missing, skipped or added twice.</p>}
        </div>
      </>
    );
  }

  const empty = c.first_entry_on === null;
  const blank = empty && c.opening_now_minor === 0;
  const closing = c.statement_closing_minor;
  const options: { value: OpeningChoice; title: string; opening: number; after: number; off: number | null }[] = [
    { value: "statement", title: "Use the statement’s opening balance", opening: c.statement_opening_minor ?? 0, after: c.balance_with_statement_minor ?? 0, off: c.off_with_statement_minor },
    { value: "keep", title: blank ? "Start from zero" : empty ? "Keep the one you entered" : "Trust the balance you had", opening: c.keep_opening_minor, after: c.balance_with_keep_minor, off: c.off_with_keep_minor },
  ];
  return (
    <Card className={cx("mb-3", missing && "border-expense")}>
      <fieldset aria-describedby="opening-why">
        <legend className="text-sm font-semibold">Which opening balance is right for {account}?</legend>
        <p id="opening-why" className="mt-1 text-sm text-muted">
          {blank
            ? <>We read an opening balance of {money(c.statement_opening_minor ?? 0)} on {day(c.from)}.</>
            : empty
            ? <>You entered {money(c.opening_now_minor)}, but the statement opens with {money(c.statement_opening_minor ?? 0)} on {day(c.from)}.</>
            : <>Your opening balance of {money(c.opening_now_minor)} was for {day(c.first_entry_on!)}. This statement starts earlier, on {day(c.from)}, and opens with {money(c.statement_opening_minor ?? 0)}. The two don’t lead to the same balance.</>}
          {!c.checked && <> We found no closing balance to check it against, so compare it with your statement first.</>}
        </p>
        <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
          {options.map((o) => (
            <label key={o.value} className={cx("flex cursor-pointer items-start gap-3 rounded-xl border p-3", choice === o.value ? "border-brand bg-brand/5" : "border-border hover:bg-surface-2")}>
              <input type="radio" name="opening" className="mt-0.5 size-5 shrink-0" checked={choice === o.value} onChange={() => onChoose(o.value)} />
              <span className="min-w-0 text-sm">
                <span className="block font-medium">{o.title}</span>
                <span className="mt-1 block text-muted">Opens with {money(o.opening)} on {day(c.from)}</span>
                <span className="block text-muted">Balance after import {money(o.after)}</span>
                {closing !== null && (o.off === null
                  ? <span className="block text-muted">Matches the statement on {day(c.to)}</span>
                  : <span className="block text-warn">{money(Math.abs(o.off))} {o.off > 0 ? "more" : "less"} than the statement on {day(c.to)}</span>)}
              </span>
            </label>
          ))}
        </div>
        {closing !== null && c.off_with_statement_minor !== null && c.off_with_keep_minor !== null && (
          <p className="mt-3 text-sm text-warn">Neither matches the statement’s closing balance of {money(closing)}. A transaction may be missing, skipped or added twice, so check your entries up to {day(c.to)}.</p>
        )}
        {c.gap && c.first_entry_on && addDays(c.to, 1) < c.first_entry_on && (
          <p className="mt-3 text-sm text-warn">This statement ends on {day(c.to)} and your entries start on {day(c.first_entry_on)}. If there were transactions in between, use the statement’s opening balance and import those months too.</p>
        )}
        {missing && <p role="alert" className="mt-3 text-sm text-expense">Choose one of these first, so your balance comes out right.</p>}
      </fieldset>
    </Card>
  );
}

/** Transfers in the statement that reach back past what the other account has recorded. */
export function OtherBalances({ others, currency, included, onChoose, missing }: {
  others: OtherBalance[]; currency: string; included: Record<string, boolean>; onChoose: (account: string, included: boolean) => void; missing: boolean;
}) {
  const money = (minor: number) => <Money minor={minor} currency={currency} className="font-semibold text-fg" />;
  return others.map((o) => {
    const several = o.transfers !== 1;
    if (o.first_entry_on) {
      return (
        <p key={o.account_id} className="mb-3 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
          {o.transfers} transfer{several ? "s" : ""} with {o.name} {several ? "are" : "is"} from before its first entry on {day(o.first_entry_on)}. Its opening balance moves back to make room for {several ? "them" : "it"}, so {several ? "they don’t" : "it doesn’t"} change what {o.name} holds today.
        </p>
      );
    }
    const unanswered = missing && included[o.account_id] === undefined;
    return (
      <Card key={o.account_id} className={cx("mb-3", unanswered && "border-expense")}>
        <fieldset>
          <legend className="text-sm font-semibold">Does the balance you gave {o.name} already include {several ? `these ${o.transfers} transfers` : "this transfer"}?</legend>
          <p className="mt-1 text-sm text-muted">You set it to {money(o.balance_now_minor)}, and it has no entries yet.</p>
          <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
            {[{ value: true, title: "Yes, already included", after: o.balance_now_minor }, { value: false, title: "No, count them on top", after: o.balance_with_minor }].map((a) => (
              <label key={String(a.value)} className={cx("flex cursor-pointer items-start gap-3 rounded-xl border p-3", included[o.account_id] === a.value ? "border-brand bg-brand/5" : "border-border hover:bg-surface-2")}>
                <input type="radio" name={`included-${o.account_id}`} className="mt-0.5 size-5 shrink-0" checked={included[o.account_id] === a.value} onChange={() => onChoose(o.account_id, a.value)} />
                <span className="min-w-0 text-sm">
                  <span className="block font-medium">{a.value || several ? a.title : "No, count it on top"}</span>
                  <span className="mt-1 block text-muted">Balance after import {money(a.after)}</span>
                </span>
              </label>
            ))}
          </div>
          {unanswered && <p role="alert" className="mt-3 text-sm text-expense">Choose one of these first, so the balance of {o.name} comes out right.</p>}
        </fieldset>
      </Card>
    );
  });
}

/** What a card bill does to the amount owed. */
export function BillBalance({ bill: b, account, currency, use, onUse }: { bill: BillCheck | null; account: string; currency: string; use: boolean; onUse: (use: boolean) => void }) {
  const owed = (minor: number) => <><Money minor={Math.abs(minor)} currency={currency} className="font-semibold text-fg" />{minor < 0 && " in credit"}</>;
  if (!b) {
    return <p className="mb-3 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">We couldn’t find the amount due in this file, so what {account} owes follows from the transactions alone. To set it, open Accounts after the import and match the card to its statement.</p>;
  }
  const same = b.due_minor === b.owed_otherwise_minor;
  if (!b.latest) {
    return same ? null : (
      <p className="mb-3 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
        This bill says {owed(b.due_minor)} was due on {day(b.on)}, but {account} will show {owed(b.owed_otherwise_minor)} for that day. A transaction between this bill and your latest one may be missing or added twice. What you owe now follows your latest bill.
      </p>
    );
  }
  return (
    <div className="mb-3 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
      <p>{use || same ? <>{account} will owe {owed(b.due_minor)} on {day(b.on)}, as this bill says. Anything after that day comes on top.</> : <>{account} will show {owed(b.owed_otherwise_minor)} on {day(b.on)}, but this bill says {owed(b.due_minor)}.</>}</p>
      {!b.checked && <p className="mt-2 text-warn">The transactions we read don’t lead from the previous amount due to this one, so one may be missing or misread. Check them below.</p>}
      {!same && <label className="mt-1 inline-flex min-h-11 items-center gap-2 text-fg sm:min-h-8"><input type="checkbox" className="size-5" checked={use} onChange={(e) => onUse(e.target.checked)} /> Use the amount due from this bill</label>}
    </div>
  );
}
