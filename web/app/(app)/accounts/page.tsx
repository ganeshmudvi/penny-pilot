"use client";
import { useRef, useState } from "react";
import { api, errMsg, type Account, type CurrenciesResp } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { formatMoney, minorDigits, minorToInput, parseAmount } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { AmountInput, Button, Card, Empty, ErrorNote, Field, Input, Loading, Modal, Money, PageHeader, Progress, Select } from "@/components/ui";

const TYPES = [
  { value: "bank", label: "Bank account" },
  { value: "credit_card", label: "Credit card" },
  { value: "cash", label: "Cash" },
  { value: "wallet", label: "Wallet" },
  { value: "savings", label: "Savings" },
  { value: "investment", label: "Investment (what you put in)" },
];
const label = (t: string) => TYPES.find((x) => x.value === t)?.label ?? t;

function CardUsage({ a }: { a: Account }) {
  const { profile } = useSession();
  const fmt = (m: number) => formatMoney(m, a.currency, profile.locale);
  if (!a.credit_limit_minor) {
    return (
      <div className="mt-3">
        <p className={`text-2xl font-semibold ${a.balance_minor < 0 ? "text-expense" : ""}`}>{fmt(a.balance_minor)}</p>
        <p className="mt-1 text-xs text-muted">No credit limit set. Use Edit to add one and see how much is left.</p>
      </div>
    );
  }
  const owed = Math.max(0, -a.balance_minor);
  const available = a.credit_limit_minor + a.balance_minor;
  return (
    <div className="mt-3">
      <p className="text-xs text-muted">Available credit</p>
      <p className={`text-2xl font-semibold ${available < 0 ? "text-expense" : ""}`}>{fmt(available)}</p>
      <div className="mt-2"><Progress value={owed} max={a.credit_limit_minor} label={`${a.name} credit used`} /></div>
      <p className="mt-1.5 text-xs text-muted">{fmt(owed)} owed of {fmt(a.credit_limit_minor)} limit{available < 0 ? " · over limit" : ""}</p>
    </div>
  );
}

export default function AccountsPage() {
  const { profile, bump } = useSession();
  const { data, error, loading } = useApi<Account[]>("/accounts");
  const currencies = useApi<CurrenciesResp>("/fx/currencies");
  const [form, setForm] = useState<{ id?: string; name: string; type: string; currency: string; opening: string; limit: string; origCurrency?: string; origOpening?: string; origLimit?: string; mode: "relabel" | "convert" } | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const active = data?.filter((a) => !a.archived) ?? [];
  const archived = data?.filter((a) => a.archived) ?? [];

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
    saving.current = true;
    setBusy(true);
    try {
      // When the currency changes, the server relabels/converts the opening balance and limit itself.
      if (form.id) await api(`/accounts/${form.id}`, { method: "PATCH", body: serverAdjusts
        ? {
            name: form.name, currency: form.currency, currency_mode: form.mode,
            ...(form.opening.trim() !== "" ? { opening_balance_minor: openingMinor } : {}),
            ...(limitMinor !== null ? { credit_limit_minor: limitMinor } : {}),
          }
        : { name: form.name, ...(currencyChanged ? { currency: form.currency, currency_mode: form.mode } : {}), opening_balance_minor: openingMinor, credit_limit_minor: limitMinor } });
      else await api("/accounts", { method: "POST", body: { name: form.name, type: form.type, currency: form.currency, opening_balance_minor: openingMinor, credit_limit_minor: limitMinor } });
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
    setActionError(null);
    try {
      await api(`/accounts/${a.id}`, { method: "PATCH", body: { archived } });
      bump();
    } catch (err) {
      setActionError(errMsg(err, `Couldn’t ${archived ? "archive" : "restore"} ${a.name}. Try again.`));
    }
  }
  async function archiveFromForm(id: string) {
    setBusy(true);
    setFormError(null);
    try {
      await api(`/accounts/${id}`, { method: "PATCH", body: { archived: true } });
      setForm(null);
      bump();
    } catch (err) {
      setFormError(errMsg(err, "Couldn’t archive that account. Try again."));
    } finally {
      setBusy(false);
    }
  }

  const auto = !!form?.id && form.currency !== form.origCurrency && form.mode === "convert";

  return (
    <>
      <PageHeader title="Accounts" action={<Button onClick={() => { setFormError(null); setForm({ name: "", type: "bank", currency: profile.base_currency, opening: "", limit: "", mode: "relabel" }); }}>+ Account</Button>} />
      <ErrorNote message={error ?? actionError} />
      {loading && !data && <Loading />}
      {data && active.length === 0 && <Card><Empty title="Add your first account" hint="A bank account, credit card, or cash wallet. Balances come from your transactions." /></Card>}
      <div className="grid gap-4 sm:grid-cols-2">
        {active.map((a) => (
          <Card key={a.id}>
            <div className="flex items-start justify-between gap-2">
              <div>
                <h2 className="font-semibold">{a.name}</h2>
                <p className="text-xs text-muted">{label(a.type)} · {a.currency}</p>
              </div>
              <Button variant="ghost" onClick={() => { setFormError(null); setForm({ id: a.id, name: a.name, type: a.type, currency: a.currency, opening: minorToInput(a.type === "credit_card" ? -a.opening_balance_minor : a.opening_balance_minor, a.currency), limit: a.credit_limit_minor ? minorToInput(a.credit_limit_minor, a.currency) : "", origCurrency: a.currency, origOpening: minorToInput(a.type === "credit_card" ? -a.opening_balance_minor : a.opening_balance_minor, a.currency), origLimit: a.credit_limit_minor ? minorToInput(a.credit_limit_minor, a.currency) : "", mode: "relabel" }); }}>Edit</Button>
            </div>
            {a.type === "credit_card" ? <CardUsage a={a} /> : (
              <p className={`mt-3 text-2xl font-semibold ${a.balance_minor < 0 ? "text-expense" : ""}`}><Money minor={a.balance_minor} currency={a.currency} /></p>
            )}
          </Card>
        ))}
      </div>
      {archived.length > 0 && (
        <Card className="mt-4">
          <h2 className="mb-2 text-sm font-semibold text-muted">Archived</h2>
          <ul className="divide-y divide-border">
            {archived.map((a) => (
              <li key={a.id} className="flex items-center justify-between py-2 text-sm">
                <span className="text-muted">{a.name}</span>
                <Button variant="ghost" onClick={() => setArchived(a, false)}>Restore</Button>
              </li>
            ))}
          </ul>
        </Card>
      )}

      <Modal open={!!form} onClose={() => setForm(null)} title={form?.id ? "Edit account" : "New account"}>
        {form && (
          <form onSubmit={save} noValidate className="space-y-4">
            <Field label="Name"><Input required data-autofocus maxLength={100} data-missing="Name this account so you can tell it apart later, for example “HDFC Savings” or “Travel Card”." value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} placeholder="Everyday checking" /></Field>
            <div className="grid gap-3 sm:grid-cols-2">
              <Field label="Type"><Select disabled={!!form.id} value={form.type} onChange={(e) => setForm({ ...form, type: e.target.value })}>{TYPES.map((t) => <option key={t.value} value={t.value}>{t.label}</option>)}</Select></Field>
              <Field label="Currency">
                <Select value={form.currency} onChange={(e) => setForm({ ...form, currency: e.target.value })}>
                  {(currencies.data?.items ?? [{ code: form.currency, name: form.currency }]).map((c) => <option key={c.code} value={c.code}>{c.code} · {c.name}</option>)}
                </Select>
              </Field>
            </div>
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
                <Field label="Amount currently owed" hint="Optional. What you already owe on this card today; leave empty if it is paid off."><AmountInput currency={form.currency} value={form.opening} onChange={(e) => setForm({ ...form, opening: e.target.value })} placeholder={auto ? "Converted automatically" : minorDigits(form.currency) === 0 ? "0" : "0.00"} /></Field>
              </>
            ) : (
              <Field label="Opening balance" hint="Start with - if the account is overdrawn."><AmountInput currency={form.currency} allowNegative value={form.opening} onChange={(e) => setForm({ ...form, opening: e.target.value })} placeholder={auto ? "Converted automatically" : minorDigits(form.currency) === 0 ? "0" : "0.00"} /></Field>
            )}
            <ErrorNote message={formError} />
            <Button type="submit" disabled={busy} className="w-full">{busy ? "Saving…" : "Save account"}</Button>
            {form.id && <Button type="button" variant="danger" disabled={busy} className="w-full" onClick={() => archiveFromForm(form.id!)}>Archive account</Button>}
          </form>
        )}
      </Modal>
    </>
  );
}
