"use client";
import Link from "next/link";
import { ReceiptsField, uploadReceipt } from "./receipts";
import { useMemo, useRef, useState } from "react";
import { api, inUse, type Account, type Category, type Kind, type Txn } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { currencySymbol, formatMoney, minorDigits, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { uuid } from "@/lib/id";
import { RepeatForm } from "./repeat-form";
import { useSession } from "./session";
import { DateField } from "./date-field";
import { AmountField, AmountRefused, Button, ErrorNote, Field, Input, Segmented, Select } from "./ui";
import { FormSkeleton } from "./skeletons";

const LS_ACCOUNT = "fin.lastAccount";
const LS_RECENT = "fin.recentCategories";

function recentIds(): string[] {
  try {
    return JSON.parse(localStorage.getItem(LS_RECENT) ?? "[]");
  } catch {
    return [];
  }
}

export function categoryOptions(cats: Category[], kind: "income" | "expense") {
  const ofKind = cats.filter((c) => c.kind === kind);
  const parents = ofKind.filter((c) => !c.parent_id);
  return parents.map((p) => ({
    parent: p,
    children: ofKind.filter((c) => c.parent_id === p.id),
  }));
}

export function TxnForm({ initial, onSaved, onOffer }: { initial?: Txn; onSaved: () => void; onOffer?: (open: boolean) => void }) {
  const accounts = useApi<Account[]>("/accounts");
  const categories = useApi<Category[]>("/categories");
  if (!accounts.data || !categories.data) {
    return <FormSkeleton />;
  }
  const active = accounts.data.filter((a) => inUse(a) || a.id === initial?.account_id);
  if (active.length === 0) {
    return (
      <p className="py-6 text-center text-sm text-muted">
        Add an account first, then you can record what you spend from it. <Link href="/accounts" onClick={onSaved} className="font-medium text-brand underline">Go to Accounts</Link>
      </p>
    );
  }
  return <Inner accounts={active} categories={categories.data} initial={initial} onSaved={onSaved} onOffer={onOffer} />;
}

/** For credit cards: how much of the limit is left, live as the amount is typed. */
/** Cash can't go below nothing, so this is a zero too many, or cash that was never recorded. Saving stays possible. */
function CashShort({ account, kind, amount, initial }: { account: Account; kind: Kind; amount: string; initial?: Txn }) {
  const { profile } = useSession();
  const typed = parseAmount(amount, account.currency) ?? 0;
  if ((account.type !== "cash" && account.type !== "wallet") || kind === "income" || initial || typed <= Math.max(0, account.balance_minor)) return null;
  return <p role="status" className="rounded-xl bg-warn/10 px-3 py-2 text-xs text-warn">{account.name} holds {formatMoney(account.balance_minor, account.currency, profile.locale)} here, so this takes it below zero. Check the amount, or first record the money that you put in it.</p>;
}

function CreditLeft({ account, kind, amount, initial }: { account: Account; kind: Kind; amount: string; initial?: Txn }) {
  const { profile } = useSession();
  if (account.type !== "credit_card" || !account.credit_limit_minor) return null;
  const fmt = (m: number) => formatMoney(m, account.currency, profile.locale);
  // The entry being edited is already part of the balance: take it out first, so it isn't counted twice.
  const adds = !!initial && (initial.kind === "income" || initial.transfer_dir === "in");
  const own = !initial ? 0 : initial.account_id === account.id ? (adds ? 1 : -1) : initial.counterpart_account_id === account.id ? (adds ? -1 : 1) : 0;
  const available = account.credit_limit_minor + account.balance_minor - own * (initial?.amount_minor ?? 0);
  const typed = parseAmount(amount, account.currency) ?? 0;
  const spends = kind !== "income" && typed > 0;
  const after = kind === "income" ? available + typed : available - typed;
  return (
    <p className={`rounded-xl px-3 py-2 text-xs ${spends && after < 0 ? "bg-expense/10 text-expense" : "bg-surface-2 text-muted"}`} role="status">
      {typed > 0
        ? <>Credit left on {account.name}: {fmt(available)} → <span className="font-semibold">{fmt(after)}</span>{after < 0 && " (over your limit)"}</>
        : <>Credit left on {account.name}: <span className="font-semibold">{fmt(available)}</span> of {fmt(account.credit_limit_minor)}</>}
    </p>
  );
}

function Inner({ accounts, categories, initial, onSaved, onOffer }: { accounts: Account[]; categories: Category[]; initial?: Txn; onSaved: () => void; onOffer?: (open: boolean) => void }) {
  const editing = !!initial;
  const lastAccount = typeof window !== "undefined" ? localStorage.getItem(LS_ACCOUNT) : null;
  const { profile, bump } = useSession();
  // New entries default to an account in the base currency (last used one first), so amounts are entered in the
  // currency the user expects; only fall back to other currencies when no such account exists.
  const inBase = accounts.filter((a) => a.currency === profile.base_currency);
  const usual = (inBase.length ? inBase : accounts).filter((a) => a.type !== "loan" && a.type !== "investment");
  const pool = usual.length ? usual : inBase.length ? inBase : accounts;
  // A transfer opened from the receiving account's list is the same transfer: always show it from where the money left.
  const received = initial?.transfer_dir === "in" && !!initial.counterpart_account_id;
  const defaultAccount = (received ? initial.counterpart_account_id : initial?.account_id) ?? (pool.find((a) => a.id === lastAccount) ?? pool[0]).id;

  const [kind, setKind] = useState<Kind>(initial?.kind ?? "expense");
  const [accountId, setAccountId] = useState(defaultAccount);
  const defaultTo = (received ? initial.account_id : initial?.counterpart_account_id) ?? accounts.find((a) => a.id !== defaultAccount)?.id ?? "";
  const [toAccountId, setToAccountId] = useState(defaultTo);
  const account = accounts.find((a) => a.id === accountId) ?? accounts[0];
  const sym = currencySymbol(account.currency, profile.locale);
  const multiCurrency = new Set(accounts.map((a) => a.currency)).size > 1 || accounts.some((a) => a.currency !== profile.base_currency);
  const accountLabel = (a: Account) => (multiCurrency ? `${a.name} · ${a.currency}` : a.name);
  const [amount, setAmount] = useState(initial ? minorToInput(initial.amount_minor, initial.currency) : "");
  // Money credited to a card is a refund: it takes the category of the spending it gives back.
  const catKindFor = (k: Kind, a?: Account) => (k === "income" && a?.type !== "credit_card" ? "income" : "expense");
  const saved = categories.find((x) => x.id === initial?.category_id);
  const savedCategory = saved && initial && (saved.kind === catKindFor(initial.kind, accounts.find((a) => a.id === defaultAccount)) || initial.kind === "income") ? saved.id : "";
  const [categoryId, setCategoryId] = useState(savedCategory);
  const [date, setDate] = useState(initial?.occurred_on ?? todayStr());
  const [payee, setPayee] = useState(initial?.payee ?? "");
  const [note, setNote] = useState(initial?.note ?? "");
  const [files, setFiles] = useState<File[]>([]);
  const [tags, setTags] = useState(initial?.tags.join(", ") ?? "");
  // Split mode: the amount divided across categories. null = a single category.
  const savedParts = initial?.split_amounts?.length ? initial.split_amounts.map((a, i) => ({ category_id: initial.split_category_ids[i], amount: minorToInput(a, initial.currency) })) : null;
  const [parts, setParts] = useState<{ category_id: string; amount: string }[] | null>(savedParts);
  const [error, setError] = useState<string | null>(null);
  const [refused, setRefused] = useState(false);
  const [busy, setBusy] = useState(false);
  const [receiptWarn, setReceiptWarn] = useState<string | null>(null);
  // Other uncategorized entries to the same payee: offered the same category right after saving.
  const [offer, setOffer] = useState<{ id: string; payee: string; count: number; categoryId: string } | null>(null);
  // A new entry that repeats: once saved, it is made into a subscription or other item here.
  const [repeats, setRepeats] = useState(false);
  const [made, setMade] = useState<string | null>(null);
  const idemKey = useRef(uuid());

  const catKind = catKindFor(kind, account);
  const refund = kind === "income" && account.type === "credit_card";
  // Money back can reach a bank too. Under a spending category it lowers that spending instead of being income.
  const canUndo = kind === "income" && !refund;
  const undoes = canUndo && categories.find((c) => c.id === categoryId)?.kind === "expense";
  const groups = useMemo(() => (kind === "transfer" ? [] : categoryOptions(categories, catKind)), [categories, kind, catKind]);
  const recent = useMemo(
    () => (kind === "transfer" ? [] : recentIds().map((id) => categories.find((c) => c.id === id && c.kind === catKind)).filter(Boolean).slice(0, 5) as Category[]),
    [categories, kind, catKind],
  );

  // The account an entry was on before it was switched to a transfer, so switching back returns to it.
  const home = useRef<string | null>(null);
  function changeKind(k: Kind) {
    if (k === kind) return;
    setKind(k);
    if (k === initial?.kind) {
      // Back to what is saved: everything the switch changed goes back too.
      setAccountId(defaultAccount);
      setToAccountId(defaultTo);
      setCategoryId(savedCategory);
      setParts(savedParts);
      home.current = null;
      return;
    }
    setCategoryId("");
    setParts(null);
    if (k === "transfer") {
      home.current = accountId;
      if (kind === "income") {
        // Money that came in to this account: it is the destination, and the source is where the money came from.
        const others = accounts.filter((a) => a.id !== accountId && a.currency === account.currency);
        const from = others.find((a) => a.type === "bank") ?? others.find((a) => a.type !== "credit_card") ?? others[0];
        if (from) {
          setAccountId(from.id);
          setToAccountId(accountId);
          return;
        }
      }
      if (!toAccountId || toAccountId === accountId) setToAccountId(accounts.find((a) => a.id !== accountId)?.id ?? "");
    } else if (kind === "transfer") {
      // A saved transfer goes back to the account its own entry is on, never to the other one.
      const own = initial?.kind === "transfer" ? initial.own_account_id : home.current && [accountId, toAccountId].includes(home.current) ? home.current : null;
      const back = own ?? (k === "income" ? toAccountId : accountId);
      if (back) setAccountId(back);
      const before = categories.find((c) => c.id === initial?.own_category_id);
      if (before && before.kind === catKindFor(k, accounts.find((a) => a.id === back))) setCategoryId(before.id);
      home.current = null;
    }
  }
  function changeFrom(id: string) {
    setAccountId(id);
    if (catKindFor(kind, accounts.find((a) => a.id === id)) !== catKind) {
      setCategoryId("");
      setParts(null);
    }
    // The destination can't be the account the money leaves from.
    if (toAccountId === id) setToAccountId(accounts.find((a) => a.id !== id)?.id ?? "");
  }

  const typedTotal = parseAmount(amount, account.currency) ?? 0;
  const partsSum = (parts ?? []).reduce((s, p) => s + (parseAmount(p.amount, account.currency) ?? 0), 0);
  const leftToSplit = typedTotal - partsSum;

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, account.currency);
    if (amount.trim() === "") return setError("Enter the amount for this transaction.");
    if (minor === null) return setError("That doesn’t look like a number. Use digits and one decimal point, for example 1,250.50.");
    if (minor <= 0) return setError("An amount of zero won’t change any balance. Enter something above zero.");
    let splits: { category_id: string; amount_minor: number }[] = [];
    if (parts && kind !== "transfer") {
      if (parts.some((p) => !p.category_id)) return setError("Pick a category for every part of the split, or remove the part you don’t need.");
      splits = parts.map((p) => ({ category_id: p.category_id, amount_minor: parseAmount(p.amount, account.currency) ?? 0 }));
      if (splits.some((s) => s.amount_minor <= 0)) return setError("Every part of a split needs an amount above zero.");
      if (splits.reduce((s, p) => s + p.amount_minor, 0) !== minor) return setError(`The parts add up to ${formatMoney(splits.reduce((s, p) => s + p.amount_minor, 0), account.currency, profile.locale)}, but the total is ${formatMoney(minor, account.currency, profile.locale)}. Adjust a part until nothing is left over.`);
    }
    if (kind === "transfer" && accounts.length < 2) return setError("A transfer needs two accounts, and you only have one. Add another account first, then move money between them.");
    if (kind === "transfer" && (!toAccountId || toAccountId === accountId)) return setError("Money can't transfer to the same account it leaves. Pick a different destination.");
    setBusy(true);
    try {
      const body = {
        kind,
        amount_minor: minor,
        account_id: accountId,
        to_account_id: kind === "transfer" ? toAccountId : null,
        category_id: kind === "transfer" ? null : categoryId || null,
        occurred_on: date,
        payee: payee || null,
        note: note || null,
        tags: tags.split(",").map((t) => t.trim()).filter(Boolean),
        splits,
      };
      let savedId = initial?.id;
      if (editing) await api(`/transactions/${initial!.id}`, { method: "PUT", body });
      else {
        const sent = await api<{ id?: string } | null>("/transactions", { method: "POST", body, headers: { "Idempotency-Key": idemKey.current } });
        savedId = sent?.id;
        if (sent?.id && files.length) {
          try { for (const f of files) await uploadReceipt(sent.id, f); }
          catch (e) {
            localStorage.setItem(LS_ACCOUNT, accountId);
            setReceiptWarn(`The transaction was saved, but a receipt didn’t upload: ${e instanceof Error ? e.message : "unknown error"}. Open the transaction to add it again.`);
            bump();
            return;
          }
        }
      }
      localStorage.setItem(LS_ACCOUNT, accountId);
      if (categoryId && !parts) {
        localStorage.setItem(LS_RECENT, JSON.stringify([categoryId, ...recentIds().filter((i) => i !== categoryId)].slice(0, 8)));
      }
      if (!editing && savedId && repeats && kind !== "transfer" && !refund && !undoes) {
        bump();
        setMade(savedId);
        return;
      }
      if (savedId && categoryId && !parts && kind !== "transfer" && payee.trim()) {
        // The offer is a nicety: if looking it up fails, the transaction is saved all the same.
        const sim = await api<{ payee: string | null; count: number }>(`/transactions/${savedId}/similar`).catch(() => null);
        if (sim && sim.count > 0) {
          // Already saved: refresh the lists behind this dialog now, however it is closed.
          bump();
          onOffer?.(true);
          setOffer({ id: savedId, payee: sim.payee ?? payee.trim(), count: sim.count, categoryId });
          return;
        }
      }
      onSaved();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not save");
    } finally {
      setBusy(false);
    }
  }

  if (made) {
    return (
      <div className="space-y-4">
        <p className="text-sm">The transaction is saved. Now say how it repeats.</p>
        <RepeatForm txnId={made} onDone={onSaved} />
        <Button variant="ghost" className="w-full" onClick={onSaved}>Not now</Button>
      </div>
    );
  }

  if (offer) {
    const catName = categories.find((c) => c.id === offer.categoryId)?.name ?? "this category";
    const many = offer.count === 1 ? "1 other transaction" : `${offer.count} other transactions`;
    return (
      <div className="space-y-4">
        <p className="text-sm">Saved. You have {many} to <span className="font-semibold">{offer.payee}</span> with no category. Mark {offer.count === 1 ? "it" : "them"} as <span className="font-semibold">{catName}</span> too?</p>
        <ErrorNote message={error} />
        <div className="flex flex-col gap-2 sm:flex-row">
          <Button
            className="w-full"
            disabled={busy}
            onClick={async () => {
              setBusy(true);
              try {
                await api(`/transactions/${offer.id}/apply-category`, { method: "POST", body: { category_id: offer.categoryId } });
                onSaved();
              } catch (err) {
                setError(err instanceof Error ? err.message : "Could not update those transactions. Your change was saved; you can categorize them one by one.");
              } finally {
                setBusy(false);
              }
            }}
          >
            {busy ? "Updating…" : offer.count === 1 ? "Yes, mark it" : `Yes, mark all ${offer.count}`}
          </Button>
          <Button variant="soft" className="w-full" disabled={busy} onClick={onSaved}>No, just this one</Button>
        </div>
      </div>
    );
  }

  if (receiptWarn) {
    return (
      <div className="space-y-4">
        <p role="alert" className="rounded-xl bg-warn/10 px-3 py-2 text-sm">{receiptWarn}</p>
        <Button className="w-full" onClick={onSaved}>Done</Button>
      </div>
    );
  }

  return (
    <form onSubmit={submit} noValidate className="space-y-4">
      <Segmented
        label="Transaction type"
        value={kind}
        onChange={changeKind}
        options={[
          { value: "expense", label: "Expense" },
          { value: "income", label: refund ? "Refund" : "Income" },
          { value: "transfer", label: "Transfer" },
        ]}
      />
      <div>
        <label htmlFor="amt" className="mb-1 block text-xs font-medium text-muted">
          Amount ({account.currency})
        </label>
        <div className="flex items-center gap-3 rounded-2xl border border-border bg-surface px-4 py-3 focus-within:outline focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-[var(--brand)]">
          <span aria-hidden className="shrink-0 text-4xl font-semibold text-muted">{sym}</span>
          <AmountField
            id="amt"
            currency={account.currency}
            data-autofocus
            required
            data-missing="Enter the amount for this transaction. You can edit it later if it was an estimate."
            placeholder={minorDigits(account.currency) === 0 ? "0" : "0.00"}
            value={amount}
            onChange={(e) => setAmount(e.target.value)}
            onRefused={setRefused}
            className="bare-input tabular min-w-0 flex-1 bg-transparent text-4xl font-semibold outline-none placeholder:text-muted/40 focus-visible:outline-none"
          />
        </div>
        {refused && <AmountRefused />}
      </div>

      {recent.length > 0 && !parts && kind !== "transfer" && (
        <div className="flex flex-wrap gap-2" aria-label="Recent categories">
          {recent.map((c) => (
            <button
              key={c.id}
              type="button"
              onClick={() => setCategoryId(c.id)}
              className={`min-h-11 rounded-full border px-3 sm:min-h-9 text-sm ${categoryId === c.id ? "border-brand bg-brand/10 text-brand" : "border-border text-muted hover:text-fg"}`}
            >
              {c.name}
            </button>
          ))}
        </div>
      )}

      {account.currency !== profile.base_currency && (
        <p className="rounded-xl bg-surface-2 px-3 py-2 text-xs text-muted">
          {account.name} is in {account.currency}, so this amount is in {account.currency}, not your base currency ({profile.base_currency}).
          {" "}<Link href="/settings" onClick={onSaved} className="font-medium text-brand underline">Update accounts in Settings</Link>
        </p>
      )}

      <CreditLeft account={account} kind={kind} amount={amount} initial={initial} />
      <CashShort account={account} kind={kind} amount={amount} initial={initial} />
      {undoes && <p className="rounded-xl bg-surface-2 px-3 py-2 text-xs text-muted">This lowers your spending in {categories.find((c) => c.id === categoryId)?.name}. It doesn’t count as income.</p>}
      {refund && <p className="rounded-xl bg-surface-2 px-3 py-2 text-xs text-muted">A refund lowers your spending in the category you pick. If this was you paying the card bill, choose Transfer instead.</p>}

      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field label={kind === "transfer" ? "From account" : "Account"}>
          <Select value={accountId} onChange={(e) => changeFrom(e.target.value)}>
            {/* What a loan owes changes by transfers, and its interest is added for the user. */}
            {accounts.filter((a) => kind === "transfer" || a.type !== "loan" || a.id === accountId).map((a) => (
              <option key={a.id} value={a.id}>{accountLabel(a)}</option>
            ))}
          </Select>
        </Field>
        {kind === "transfer" ? (
          <Field label="To account">
            <Select value={toAccountId} onChange={(e) => setToAccountId(e.target.value)}>
              {accounts.filter((a) => a.id !== accountId).map((a) => (
                <option key={a.id} value={a.id}>{accountLabel(a)}</option>
              ))}
            </Select>
            {accounts.find((a) => a.id === toAccountId)?.belongs_to === "loan" && <span className="mt-1 block text-xs text-muted">This lowers what you owe on the loan. If the amount owed already includes this payment, edit the loan after you save and correct “You still owe”.</span>}
          </Field>
        ) : parts ? null : (
          <Field label="Category">
            <Select value={categoryId} onChange={(e) => setCategoryId(e.target.value)}>
              <option value="">Uncategorized</option>
              {groups.map(({ parent, children }) =>
                children.length === 0 ? (
                  <option key={parent.id} value={parent.id}>{parent.name}</option>
                ) : (
                  <optgroup key={parent.id} label={parent.name}>
                    <option value={parent.id}>{parent.name} (general)</option>
                    {children.map((c) => (
                      <option key={c.id} value={c.id}>{c.name}</option>
                    ))}
                  </optgroup>
                ),
              )}
              {canUndo && (
                <optgroup label="Money back on spending in">
                  {categoryOptions(categories, "expense").flatMap(({ parent, children }) => [parent, ...children]).map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
                </optgroup>
              )}
            </Select>
          </Field>
        )}
        {kind !== "transfer" && !parts && (
          <button type="button" className="min-h-11 self-end text-left text-sm font-medium text-brand sm:min-h-10" onClick={() => setParts([{ category_id: categoryId, amount: amount }, { category_id: "", amount: "" }])}>
            Split across categories…
          </button>
        )}
        <Field label="Date">
          <DateField required data-missing="Pick the date this happened. Today is a safe default." value={date} onChange={setDate} />
        </Field>
        <Field label={refund ? "Refund from" : kind === "income" ? "Source" : "Payee"}>
          <Input value={payee} onChange={(e) => setPayee(e.target.value)} maxLength={200} placeholder="Optional" />
        </Field>
      </div>
      {parts && kind !== "transfer" && (
        <div className="space-y-2 rounded-2xl border border-border p-3" aria-label="Split across categories">
          <div className="flex items-center justify-between">
            <p className="text-sm font-medium">Split across categories</p>
            <button type="button" className="min-h-11 px-2 text-sm text-muted hover:text-fg sm:min-h-9" onClick={() => { setCategoryId(parts[0]?.category_id ?? ""); setParts(null); }}>Remove split</button>
          </div>
          {parts.map((p, i) => (
            <div key={i} className="grid grid-cols-[1fr_7rem_auto] items-center gap-2">
              <Select aria-label={`Category for part ${i + 1}`} value={p.category_id} onChange={(e) => setParts(parts.map((x, j) => (j === i ? { ...x, category_id: e.target.value } : x)))}>
                <option value="">Choose…</option>
                {groups.map(({ parent, children }) => [parent, ...children].map((c) => <option key={c.id} value={c.id}>{c.parent_id ? `\u2003${c.name}` : c.name}</option>))}
              </Select>
              <AmountField aria-label={`Amount for part ${i + 1}`} currency={account.currency} className="min-h-11 w-full rounded-xl border border-border bg-surface px-3 text-right text-base sm:min-h-10 sm:text-sm" placeholder="0" value={p.amount} onChange={(e) => setParts(parts.map((x, j) => (j === i ? { ...x, amount: e.target.value } : x)))} />
              <button type="button" aria-label={`Remove part ${i + 1}`} disabled={parts.length <= 2} className="grid size-11 place-items-center rounded-lg text-muted hover:bg-surface-2 disabled:opacity-30 sm:size-9" onClick={() => setParts(parts.filter((_, j) => j !== i))}>×</button>
            </div>
          ))}
          <div className="flex items-center justify-between text-xs">
            <button type="button" className="min-h-11 text-brand sm:min-h-9" disabled={parts.length >= 10} onClick={() => setParts([...parts, { category_id: "", amount: leftToSplit > 0 ? minorToInput(leftToSplit, account.currency) : "" }])}>Add a part</button>
            <span className={typedTotal > 0 && leftToSplit === 0 ? "text-income" : "text-muted"}>{typedTotal === 0 ? "Enter the total amount first" : leftToSplit === 0 ? "Fully split" : leftToSplit > 0 ? `${formatMoney(leftToSplit, account.currency, profile.locale)} left to split` : `${formatMoney(-leftToSplit, account.currency, profile.locale)} too much`}</span>
          </div>
        </div>
      )}
      <Field label="Note">
        <Input value={note} onChange={(e) => setNote(e.target.value)} maxLength={1000} placeholder="Optional" />
      </Field>
      <Field label="Tags" hint="Separate with commas">
        <Input value={tags} onChange={(e) => setTags(e.target.value)} placeholder="holiday, work" />
      </Field>
      {!editing && kind !== "transfer" && !refund && !undoes && (
        <label className="flex min-h-11 items-start gap-3 text-sm"><input type="checkbox" className="mt-0.5 size-5" checked={repeats} onChange={(e) => setRepeats(e.target.checked)} /><span>This repeats<span className="block text-xs text-muted">{kind === "income" ? "Such as a salary or rent you receive. You choose the details next." : "A subscription, bill, EMI or SIP. You choose the details next."}</span></span></label>
      )}
      {kind !== "transfer" && <ReceiptsField txnId={initial?.id} pending={files} setPending={setFiles} />}
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">
        {busy ? "Saving…" : editing ? "Save changes" : "Add transaction"}
      </Button>
    </form>
  );
}
