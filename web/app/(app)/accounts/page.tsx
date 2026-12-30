"use client";
import Link from "next/link";
import { useRef, useState } from "react";
import { api, errMsg, inUse, type Account, type CurrenciesResp } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { formatMoney, minorDigits, minorToInput, parseAmount, todayStr, txnsHref } from "@/lib/format";
import { DateField } from "@/components/date-field";
import { checkForm } from "@/lib/validate";
import { OverdrawnInvestments } from "@/components/overdrawn-investments";
import { useSession } from "@/components/session";
import { AmountInput, Button, Card, cardLinkCls, ConfirmModal, Empty, ErrorNote, Field, Input, Modal, Money, PageHeader, Progress, rowLinkCls, Select } from "@/components/ui";
import { BalanceNotice } from "@/components/balance-notice";
import { CardGridSkeleton } from "@/components/skeletons";

const TYPES = [
  { value: "bank", label: "Bank account" },
  { value: "credit_card", label: "Credit card" },
  { value: "cash", label: "Cash" },
  { value: "wallet", label: "Wallet" },
  { value: "savings", label: "Savings" },
  { value: "investment", label: "Investment (what you put in)" },
];
const label = (t: string) => t === "loan" ? "Loan" : TYPES.find((x) => x.value === t)?.label ?? t;

const lowOf = (a: Account) => (a.low_balance_minor === null ? "" : minorToInput(a.low_balance_minor, a.currency));

function CardUsage({ a }: { a: Account }) {
  const { profile, bump } = useSession();
  const fmt = (m: number) => formatMoney(m, a.currency, profile.locale);
  const [open, setOpen] = useState(false);
  const [owedNow, setOwedNow] = useState("");
  const [asOf, setAsOf] = useState(todayStr());
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  if (!a.credit_limit_minor) {
    return (
      <div className="mt-3">
        <p className={`text-2xl font-semibold ${a.balance_minor < 0 ? "text-expense" : ""}`}>{fmt(a.balance_minor)}</p>
        <p className="mt-1 text-xs text-muted">No credit limit set. Use Edit to add one and see how much is left.</p>
      </div>
    );
  }
  // Straight from the entries: every purchase lowers the balance, every payment or refund raises it. Nothing is capped.
  const balance = a.balance_minor;
  const available = a.credit_limit_minor + balance;
  const inCredit = balance > 0;
  const typed = owedNow.trim() === "" ? null : parseAmount(owedNow, a.currency);
  async function apply() {
    if (typed === null || typed < 0) return setErr("Enter the outstanding amount your statement or card app shows, for example 25,400.50. Use 0 if nothing is due.");
    if (!asOf) return setErr("Pick the date that amount was outstanding on, such as the statement date.");
    setBusy(true);
    setErr(null);
    try {
      await api(`/accounts/${a.id}/reconcile`, { method: "POST", body: { balance_minor: -typed, as_of: asOf } });
      setOpen(false);
      setOwedNow("");
      bump();
    } catch (e) {
      setErr(errMsg(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="mt-3">
      <div className="flex flex-wrap gap-x-8 gap-y-2">
        <div>
          <p className="text-xs text-muted">{inCredit ? "In credit today" : "Owed today"}</p>
          <p className={`text-2xl font-semibold ${!inCredit && balance < 0 ? "text-expense" : ""}`}>{fmt(Math.abs(balance))}</p>
        </div>
        <div>
          <p className="text-xs text-muted">Available credit</p>
          <p className={`text-2xl font-semibold ${available < 0 ? "text-expense" : ""}`}>{fmt(available)}</p>
        </div>
      </div>
      <div className="mt-2"><Progress value={Math.max(0, -balance)} max={a.credit_limit_minor} label={`${a.name} credit used`} /></div>
      <p className="mt-1.5 text-xs text-muted">Limit {fmt(a.credit_limit_minor)}{available < 0 ? " · over limit" : ""}{a.due_day ? ` · bill due on day ${a.due_day} of the month` : ""}</p>
      {(inCredit || available > a.credit_limit_minor) && (
        <p role="status" className="mt-2 rounded-xl bg-warn/10 px-3 py-2 text-xs">
          The entries here add up to more payments than spending, so money owed before your first entry is missing. Match this card to a statement to fill it in.
        </p>
      )}
      <button type="button" className="mt-1 inline-flex min-h-11 items-center text-xs font-medium text-brand sm:min-h-8" onClick={() => { setErr(null); setOpen(true); }}>
        Match to my statement
      </button>
      <Modal open={open} onClose={() => setOpen(false)} title={`Match ${a.name} to a statement`}>
        <div className="space-y-4">
          <p className="text-sm text-muted">Your statement shows an outstanding amount on a date. Enter both and we work out the balance you started with from the entries you have. Every other number then follows from your transactions.</p>
          <Field label="Outstanding amount">
            <AmountInput currency={a.currency} value={owedNow} onChange={(e) => setOwedNow(e.target.value)} placeholder={minorDigits(a.currency) === 0 ? "0" : "0.00"} />
          </Field>
          <Field label="As of" hint="The statement date, or today if you read it from the card app.">
            <DateField value={asOf} onChange={setAsOf} />
          </Field>
          <ErrorNote message={err} />
          <Button className="w-full" disabled={busy} onClick={apply}>{busy ? "Saving…" : "Save"}</Button>
        </div>
      </Modal>
    </div>
  );
}

export default function AccountsPage() {
  const { profile, bump, notify } = useSession();
  const { data, error, loading, optimistic } = useApi<Account[]>("/accounts");
  const currencies = useApi<CurrenciesResp>("/fx/currencies");
  const [form, setForm] = useState<{ id?: string; name: string; type: string; currency: string; opening: string; limit: string; dueDay: string; low: string; owned?: boolean; origType?: string; origCurrency?: string; origOpening?: string; origLimit?: string; origLow?: string; mode: "relabel" | "convert" } | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const active = data?.filter(inUse) ?? [];
  const archived = data?.filter((a) => !inUse(a)) ?? [];

  const saving = useRef(false);
  async function save(e: React.FormEvent) {
    if (saving.current) return; // a double-click must not create two accounts
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setFormError(problem);
    if (problem) return;
    if (!form) return;
    const isCard = form.type === "credit_card";
    const currencyChanged = !!form.id && form.origCurrency !== undefined && form.currency !== form.origCurrency;
    // When converting, an empty field means "let the server convert the old value"; a typed one is used as is.
    const serverAdjusts = currencyChanged && form.mode === "convert";
    const opening = form.opening.trim() === "" ? 0 : parseAmount(form.opening.replace(/^-/, ""), form.currency);
    if (opening === null) return setFormError(isCard ? "That amount owed doesn’t look like a number. Use digits and one decimal point, for example 1,250.50." : "That opening balance doesn’t look like a number. Use digits and one decimal point, for example 1,250.50.");
    // Cards: the user types what they owe (positive); it is stored as a negative balance.
    const typedNegative = form.opening.trim().startsWith("-");
    const openingMinor = isCard ? (typedNegative ? opening : -opening) : typedNegative ? -opening : opening;
    let limitMinor: number | null = null;
    if (isCard && !(serverAdjusts && form.limit.trim() === "")) {
      if (form.limit.trim() === "") return setFormError("Enter the card’s credit limit. You will find it on your statement or in the bank’s app.");
      limitMinor = parseAmount(form.limit, form.currency);
      if (limitMinor === null) return setFormError("That credit limit doesn’t look like a number. Use digits and one decimal point, for example 50,000.");
      if (limitMinor <= 0) return setFormError("A card with a zero limit can’t be used for anything. Enter the limit your bank gave you.");
    }
    const dueDay = isCard && form.dueDay ? Number(form.dueDay) : null;
    let low: number | null = null;
    if (!isCard && form.low.trim() !== "") {
      const typed = parseAmount(form.low.replace(/^-/, ""), form.currency);
      if (typed === null) return setFormError("That low balance limit doesn’t look like a number. Use digits and one decimal point, for example 5,000, or leave it empty.");
      low = form.low.trim().startsWith("-") ? -typed : typed;
    }
    // Left as it was, a limit converted with the currency would be written over with its old number.
    const lowKept = serverAdjusts && form.low === form.origLow;
    saving.current = true;
    setBusy(true);
    try {
      const alerts = { due_day: dueDay, ...(lowKept ? {} : { low_balance_minor: low }) };
      const type = form.id && form.type !== form.origType ? { type: form.type } : {};
      // When the currency changes, the server relabels/converts the opening balance and limit itself.
      if (form.id) await api(`/accounts/${form.id}`, { method: "PATCH", body: serverAdjusts
        ? {
            ...type, ...alerts, name: form.name, currency: form.currency, currency_mode: form.mode,
            ...(form.opening.trim() !== "" ? { opening_balance_minor: openingMinor } : {}),
            ...(limitMinor !== null ? { credit_limit_minor: limitMinor } : {}),
          }
        : { ...type, ...alerts, name: form.name, ...(currencyChanged ? { currency: form.currency, currency_mode: form.mode } : {}), opening_balance_minor: openingMinor, credit_limit_minor: limitMinor } });
      else await api("/accounts", { method: "POST", body: { ...alerts, name: form.name, type: form.type, currency: form.currency, opening_balance_minor: openingMinor, credit_limit_minor: limitMinor } });
      setForm(null);
      setFormError(null);
      bump();
    } catch (err) {
      setFormError(errMsg(err, "Couldn’t save that account. Try again."));
    } finally {
      saving.current = false;
      setBusy(false);
    }
  }

  async function setArchived(a: Account, archived: boolean) {
    try {
      await optimistic((all) => all.map((x) => (x.id === a.id ? { ...x, archived } : x)), () => api(`/accounts/${a.id}`, { method: "PATCH", body: { archived } }));
    } catch (err) {
      notify(errMsg(err, `Couldn’t ${archived ? "archive" : "restore"} ${a.name}. Try again.`));
    }
  }
  const [deleting, setDeleting] = useState<Account | null>(null);
  const [archiving, setArchiving] = useState(false);
  async function archiveFromForm(id: string) {
    setBusy(true);
    setFormError(null);
    try {
      await api(`/accounts/${id}`, { method: "PATCH", body: { archived: true } });
      setForm(null);
      setArchiving(false);
      bump();
    } catch (err) {
      setFormError(errMsg(err, "Couldn’t archive that account. Try again."));
    } finally {
      setBusy(false);
    }
  }

  const openNew = () => { setFormError(null); setForm({ name: "", type: "bank", currency: profile.base_currency, opening: "", limit: "", dueDay: "", low: "", mode: "relabel" }); };
  /** A card's opening amount is typed as what is owed, any other account's as what is held, so the sign turns with the type. */
  function changeType(type: string) {
    if (!form) return;
    const flip = (type === "credit_card") !== (form.type === "credit_card") && /[1-9]/.test(form.opening);
    const turned = form.opening.trim().startsWith("-") ? form.opening.trim().slice(1) : `-${form.opening.trim()}`;
    setForm({ ...form, type, opening: flip && form.id ? turned : form.opening });
  }
  const auto = !!form?.id && form.currency !== form.origCurrency && form.mode === "convert";

  return (
    <>
      <PageHeader title="Accounts" action={<Button onClick={openNew}>+ Account</Button>} />
      <ErrorNote message={error} />
      <BalanceNotice />
      <OverdrawnInvestments className="mb-4" />
      {loading && !data && <CardGridSkeleton />}
      {data && active.length === 0 && <Card><Empty title="Add your first account" hint="A bank account, credit card, or cash wallet. Balances come from your transactions." action={<Button variant="soft" onClick={openNew}>Add an account</Button>} /></Card>}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        {active.map((a) => (
          <Card key={a.id}>
            <div className="flex items-start justify-between gap-2">
              <div>
                <h2 className="font-semibold">{a.name}</h2>
                <p className="text-xs text-muted">{label(a.type)} · {a.currency}</p>
              </div>
              {a.belongs_to === "loan" ? <Link href="/loans" className={rowLinkCls}>Edit loan</Link> : <Button variant="ghost" onClick={() => { setFormError(null); setForm({ dueDay: a.due_day ? String(a.due_day) : "", low: lowOf(a), origLow: lowOf(a), owned: !!a.belongs_to, id: a.id, name: a.name, type: a.type, currency: a.currency, opening: minorToInput(a.type === "credit_card" ? -a.opening_balance_minor : a.opening_balance_minor, a.currency), limit: a.credit_limit_minor ? minorToInput(a.credit_limit_minor, a.currency) : "", origType: a.type, origCurrency: a.currency, origOpening: minorToInput(a.type === "credit_card" ? -a.opening_balance_minor : a.opening_balance_minor, a.currency), origLimit: a.credit_limit_minor ? minorToInput(a.credit_limit_minor, a.currency) : "", mode: "relabel" }); }}>Edit</Button>}
            </div>
            {a.type === "credit_card" ? <CardUsage a={a} /> : (
              <p className={`mt-3 text-2xl font-semibold ${a.balance_minor < 0 ? "text-expense" : ""}`}><Money minor={a.balance_minor} currency={a.currency} /></p>
            )}
            {a.low_balance_minor !== null && a.type !== "credit_card" && a.balance_minor < a.low_balance_minor && <p className="mt-1 text-xs text-warn">Below the <Money minor={a.low_balance_minor} currency={a.currency} /> you chose</p>}
            <Link href={txnsHref({ account_id: a.id })} aria-label={`Transactions of ${a.name}`} className={`mt-1 ${cardLinkCls}`}>See transactions</Link>
          </Card>
        ))}
      </div>
      {archived.length > 0 && (
        <Card className="mt-4">
          <h2 className="mb-2 text-sm font-semibold text-muted">Archived and finished</h2>
          <ul className="divide-y divide-border">
            {archived.map((a) => (
              <li key={a.id} className="flex items-center justify-between py-2 text-sm">
                <span className="min-w-0 text-muted [overflow-wrap:anywhere]">{a.name}{a.finished && !a.archived && <span className="block text-xs">{a.belongs_to === "loan" ? "Loan paid off" : "Plan closed, money is back"}</span>}</span>
                <span className="flex"><Link href={txnsHref({ account_id: a.id })} aria-label={`Transactions of ${a.name}`} className={rowLinkCls}>Transactions</Link>{a.archived && <Button variant="ghost" onClick={() => setArchived(a, false)}>Restore</Button>}</span>
              </li>
            ))}
          </ul>
        </Card>
      )}

      <Modal open={!!form} onClose={() => { setForm(null); setArchiving(false); }} title={form?.id ? "Edit account" : "New account"}>
        {form && (
          <form onSubmit={save} noValidate className="space-y-4">
            <Field label="Name"><Input required data-autofocus maxLength={100} data-missing="Name this account so you can tell it apart later, for example “HDFC Savings” or “Travel Card”." value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} placeholder="Everyday checking" /></Field>
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <Field label="Type"><Select value={form.type} onChange={(e) => changeType(e.target.value)}>{TYPES.map((t) => <option key={t.value} value={t.value}>{t.label}</option>)}</Select></Field>
              <Field label="Currency">
                <Select value={form.currency} onChange={(e) => setForm({ ...form, currency: e.target.value })}>
                  {(currencies.data?.items ?? [{ code: form.currency, name: form.currency }]).map((c) => <option key={c.code} value={c.code}>{c.code} · {c.name}</option>)}
                </Select>
              </Field>
            </div>
            {form.id && (form.type === "credit_card") !== (form.origType === "credit_card") && (
              <p className="rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">
                {form.type === "credit_card"
                  ? "Its entries stay. Money in counts as a payment or refund on a card instead of income, so income categories on this account are cleared."
                  : "Its entries stay. Money in counts as income instead of a card refund or payment, so refund categories on this account are cleared, and so is the credit limit. They come back if you turn it into a card again."}
              </p>
            )}
            {form.id && form.origCurrency && form.currency !== form.origCurrency && (
              <fieldset className="space-y-2 rounded-xl border border-border p-3">
                <legend className="px-1 text-sm font-medium">Changing {form.origCurrency} to {form.currency}: what about existing amounts?</legend>
                {([
                  ["relabel", "Keep the numbers", `Use this if ${form.origCurrency} was a mistake. Amounts stay the same, shown in ${form.currency}; you can correct the limit or balance below in the same save.`],
                  ["convert", "Convert at today's rate", `Use this if the money really is in ${form.currency}. Balance, limit, transactions and recurring items are converted. Leave the fields below empty to convert them automatically, or type your own numbers.`],
                ] as const).map(([m, title, body]) => (
                  <label key={m} className={`flex cursor-pointer gap-3 rounded-lg border p-2.5 ${form.mode === m ? "border-brand bg-brand/5" : "border-border"}`}>
                    <input type="radio" name="acct-mode" checked={form.mode === m} onChange={() => setForm({ ...form, mode: m, opening: m === "convert" ? "" : form.origOpening ?? form.opening, limit: m === "convert" ? "" : form.origLimit ?? form.limit })} className="mt-1 size-4 accent-[var(--brand)]" />
                    <span><span className="block text-sm font-medium">{title}</span><span className="block text-xs text-muted">{body}</span></span>
                  </label>
                ))}
              </fieldset>
            )}
            {form.type === "credit_card" ? (
              <>
                <Field label="Credit limit"><AmountInput currency={form.currency} required={!auto} data-missing="Enter the card’s credit limit. You will find it on your statement or in the bank’s app." value={form.limit} onChange={(e) => setForm({ ...form, limit: e.target.value })} placeholder={auto ? "Converted automatically" : minorDigits(form.currency) === 0 ? "0" : "0.00"} /></Field>
                <Field label="Owed before your first entry" hint="Optional. What you owed on this card before the earliest transaction you recorded. To match what the card owes today, use Match to my statement instead."><AmountInput currency={form.currency} allowNegative value={form.opening} onChange={(e) => setForm({ ...form, opening: e.target.value })} placeholder={auto ? "Converted automatically" : minorDigits(form.currency) === 0 ? "0" : "0.00"} /></Field>
              </>
            ) : (
              <Field label="Opening balance" hint={form.id ? "What it held before the first entry recorded here, not what it holds today. Start with - if it was overdrawn." : "Start with - if the account is overdrawn."}><AmountInput currency={form.currency} allowNegative value={form.opening} onChange={(e) => setForm({ ...form, opening: e.target.value })} placeholder={auto ? "Converted automatically" : minorDigits(form.currency) === 0 ? "0" : "0.00"} /></Field>
            )}
            {form.type === "credit_card" ? (
              <Field label="Bill due day (optional)" hint="We remind you 3 days before, unless the bill is already paid.">
                <Select value={form.dueDay} onChange={(e) => setForm({ ...form, dueDay: e.target.value })}>
                  <option value="">No reminder</option>
                  {Array.from({ length: 31 }, (_, i) => <option key={i} value={i + 1}>Day {i + 1} of the month</option>)}
                </Select>
              </Field>
            ) : form.type !== "investment" && (
              <Field label="Tell me when the balance is below (optional)" hint="A message appears under the bell, once a week at most."><AmountInput currency={form.currency} allowNegative value={form.low} onChange={(e) => setForm({ ...form, low: e.target.value })} placeholder={minorDigits(form.currency) === 0 ? "0" : "0.00"} /></Field>
            )}
            <ErrorNote message={formError} />
            <Button type="submit" disabled={busy} className="w-full">{busy ? "Saving…" : "Save account"}</Button>
            {form.id && (archiving ? (
              <div className="rounded-xl bg-surface-2 p-3 text-sm">
                <p>{(() => {
                  const a = active.find((x) => x.id === form.id);
                  return a && a.balance_minor !== 0
                    ? <>{a.balance_minor < 0 ? "The " : "Its "}<Money minor={Math.abs(a.balance_minor)} currency={a.currency} className="font-semibold" />{a.balance_minor < 0 ? " owed on it" : ""} will no longer count in your balance or net worth. </>
                    : null;
                })()}Its transactions stay in your history, and you can restore it from this page.</p>
                <div className="mt-2 flex justify-end gap-2">
                  <Button type="button" variant="ghost" onClick={() => setArchiving(false)}>Cancel</Button>
                  <Button type="button" variant="danger" disabled={busy} onClick={() => archiveFromForm(form.id!)}>Archive</Button>
                </div>
              </div>
            ) : <Button type="button" variant="danger" disabled={busy} className="w-full" onClick={() => setArchiving(true)}>Archive account</Button>)}
            {form.id && !form.owned && !archiving && <Button type="button" variant="ghost" disabled={busy} className="w-full" onClick={() => { const a = data?.find((x) => x.id === form.id); if (a) { setForm(null); setDeleting(a); } }}>Added by mistake? Delete it</Button>}
          </form>
        )}
      </Modal>
      <ConfirmModal
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title="Delete this account?"
        message={<>{deleting?.name} will be gone for good. This is for an account that you added by mistake, so it works only while the account has no transactions. To keep the history of an account that you no longer use, archive it instead.</>}
        confirmLabel="Delete account"
        danger
        onConfirm={async () => { if (deleting) { await api(`/accounts/${deleting.id}`, { method: "DELETE" }); bump(); } }}
      />
    </>
  );
}
