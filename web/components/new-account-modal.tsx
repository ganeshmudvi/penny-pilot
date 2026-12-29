"use client";

import { useEffect, useRef, useState } from "react";
import { api, errMsg, type Account, type CurrenciesResp } from "@/lib/api";
import { parseAmount } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "./session";
import { AmountInput, Button, ErrorNote, Field, Input, Modal, Select } from "./ui";

const TYPES = [
  { value: "bank", label: "Bank account" },
  { value: "credit_card", label: "Credit card" },
  { value: "cash", label: "Cash" },
  { value: "wallet", label: "Wallet" },
  { value: "savings", label: "Savings" },
  { value: "investment", label: "Investment (what you put in)" },
];

/** Create an account without leaving the page you're on (used by statement import). */
export function NewAccountModal({ open, onClose, onCreated }: { open: boolean; onClose: () => void; onCreated: (a: Account) => void }) {
  const [busy, setBusy] = useState(false);
  return (
    <Modal open={open} onClose={() => !busy && onClose()} title="New account">
      {/* Mounted only while open, so every visit starts with a blank form. */}
      <NewAccountForm onClose={onClose} onCreated={onCreated} busy={busy} setBusy={setBusy} />
    </Modal>
  );
}

function NewAccountForm({ onClose, onCreated, busy, setBusy }: { onClose: () => void; onCreated: (a: Account) => void; busy: boolean; setBusy: (b: boolean) => void }) {
  const { profile } = useSession();
  const [name, setName] = useState("");
  const [type, setType] = useState("bank");
  const [currency, setCurrency] = useState(profile.base_currency);
  const [opening, setOpening] = useState("");
  const [limit, setLimit] = useState("");
  const [currencies, setCurrencies] = useState<CurrenciesResp["items"]>([]);
  const [error, setError] = useState<string | null>(null);
  const saving = useRef(false);
  const isCard = type === "credit_card";

  useEffect(() => {
    let live = true;
    api<CurrenciesResp>("/fx/currencies").then((r) => live && setCurrencies(r.items)).catch(() => { /* the base currency stays selectable */ });
    return () => { live = false; };
  }, []);

  async function save(e: React.FormEvent<HTMLFormElement>) {
    if (saving.current) return; // a double-tap must not create two accounts
    const problem = checkForm(e);
    if (problem) return setError(problem);
    const typed = opening.trim();
    const amount = typed === "" ? 0 : parseAmount(typed.replace(/^-/, ""), currency);
    if (amount === null) return setError(isCard ? "That amount owed doesn’t look like a number. Use digits and one decimal point, for example 1,250.50." : "That opening balance doesn’t look like a number. Use digits and one decimal point, for example 25,000.00.");
    // Cards: you type what you owe (positive); it is stored as a negative balance.
    const openingMinor = isCard ? (typed.startsWith("-") ? amount : -amount) : typed.startsWith("-") ? -amount : amount;
    let limitMinor: number | null = null;
    if (isCard) {
      limitMinor = parseAmount(limit, currency);
      if (limitMinor === null || limitMinor <= 0) return setError("Enter the card’s credit limit. You will find it on your statement or in the bank’s app.");
    }
    saving.current = true;
    setBusy(true);
    setError(null);
    try {
      const created = await api<Account>("/accounts", { method: "POST", body: { name: name.trim(), type, currency, opening_balance_minor: openingMinor, credit_limit_minor: limitMinor } });
      onCreated(created);
    } catch (err) {
      setError(errMsg(err, "Couldn’t create that account. Nothing was added, so try once more."));
    } finally {
      saving.current = false;
      setBusy(false);
    }
  }

  const list = currencies.some((c) => c.code === currency) || currencies.length === 0 ? currencies : [{ code: currency, name: currency, symbol: null, minor_digits: 2 }, ...currencies];

  return (
      <form onSubmit={save} noValidate className="grid grid-cols-1 gap-4">
        <Field label="Account name">
          <Input required data-autofocus maxLength={100} data-missing="Name this account so you can tell it apart later, for example “HDFC Savings” or “SBI Card”." value={name} onChange={(e) => setName(e.target.value)} placeholder="HDFC Savings" />
        </Field>
        <Field label="Type">
          <Select value={type} onChange={(e) => setType(e.target.value)}>
            {TYPES.map((t) => <option key={t.value} value={t.value}>{t.label}</option>)}
          </Select>
        </Field>
        {type === "investment" && <p className="-mt-2 text-xs text-muted">Tracks only what you put in, such as SIP or RD instalments. It never earns interest or changes in value, so the balance is your total contribution. Move money here as a transfer, not an expense.</p>}
        <Field label="Currency" hint="Use the currency this statement is in.">
          <Select value={currency} onChange={(e) => setCurrency(e.target.value)}>
            {list.length === 0 && <option value={currency}>{currency}</option>}
            {list.map((c) => <option key={c.code} value={c.code}>{c.code} · {c.name}</option>)}
          </Select>
        </Field>
        <Field label={isCard ? "Amount owed today" : type === "investment" ? "Already invested" : "Balance before the statement starts"} hint={isCard ? "What you owed on the card before the first transaction. Leave blank for zero." : type === "investment" ? "Total you have put in before the first transaction you add. Leave blank for zero." : "Leave blank and we’ll use the opening balance in the statement, if it has one."}>
          <AmountInput currency={currency} value={opening} onChange={(e) => setOpening(e.target.value)} placeholder="0.00" />
        </Field>
        {isCard && (
          <Field label="Credit limit">
            <AmountInput currency={currency} required data-missing="Enter the card’s credit limit. You will find it on your statement or in the bank’s app." value={limit} onChange={(e) => setLimit(e.target.value)} placeholder="0.00" />
          </Field>
        )}
        {error && <ErrorNote message={error} />}
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <Button type="submit" disabled={busy}>{busy ? "Creating…" : "Create account"}</Button>
          <Button type="button" variant="ghost" disabled={busy} onClick={onClose}>Cancel</Button>
        </div>
      </form>
  );
}
