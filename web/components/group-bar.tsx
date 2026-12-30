"use client";
import { useState } from "react";
import { api, errMsg, inUse, type Account, type Category, type Txn } from "@/lib/api";
import { useSession } from "./session";
import { categoryOptions } from "./txn-form";
import { Button, cx, ErrorNote, Input, Select } from "./ui";

type Action = "category" | "tag" | "move" | "balance" | "delete";
const ACTIONS: { value: Action; label: string }[] = [
  { value: "category", label: "Category" },
  { value: "tag", label: "Tag" },
  { value: "move", label: "Move" },
  { value: "balance", label: "Balance" },
  { value: "delete", label: "Delete" },
];

/** Which categories an entry takes. A refund on a card goes under the spending it gives back. */
const side = (t: Txn) => (t.kind === "income" && !t.card_credit ? "income" : "expense");
const many = (n: number) => (n === 1 ? "1 transaction" : `${n} transactions`);
const post = <T,>(path: string, body: unknown) => api<T>(`/transactions/${path}`, { method: "POST", body });

/** What can be done with the selected entries together. It stays in view while the list is scrolled. */
export function GroupBar({ picked, categories, accounts, tags, first, onDone }: {
  picked: Txn[]; categories: Category[]; accounts: Account[]; tags: string[];
  /** The action to start with, when the list is there for one purpose. */
  first: Action | null;
  onDone: () => void;
}) {
  const { bump, notify } = useSession();
  const [action, setAction] = useState<Action | null>(first);
  const [category, setCategory] = useState("");
  const [tag, setTag] = useState("");
  const [account, setAccount] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const kind = side(picked[0]);
  const mixed = picked.some((t) => side(t) !== kind);
  const transfers = picked.filter((t) => t.kind === "transfer").length;
  const splits = picked.filter((t) => t.split_category_ids.length > 0).length;
  // A category chosen for expenses is no use once only income is selected.
  const target = categories.find((c) => c.id === category && c.kind === kind);
  // Only accounts that can take all of them.
  const places = accounts.filter((a) => inUse(a) && a.type !== "investment" && a.type !== "loan" && picked.every((t) => t.currency === a.currency) && picked.some((t) => t.account_id !== a.id));
  const place = places.find((a) => a.id === account);
  const ids = picked.map((t) => t.id);

  /** Runs `work`, then says what happened. `work` gives the message and, if it can be taken back, how. */
  async function run(work: () => Promise<{ message: string; undo?: () => Promise<unknown> }>, failed: string) {
    setBusy(true);
    setError(null);
    try {
      const { message, undo } = await work();
      onDone();
      bump();
      notify(message, undo && { label: "Undo", run: () => { undo().then(bump).catch((e) => { bump(); notify(errMsg(e, "That couldn’t be undone. Try again.")); }); } });
    } catch (e) {
      setError(errMsg(e, failed));
      setBusy(false);
    }
  }

  function saveCategory() {
    if (!target) return setError("Choose a category first.");
    // Each goes back to the category it had, so they are grouped by it.
    const before = new Map<string | null, string[]>();
    picked.forEach((t) => before.set(t.category_id, [...(before.get(t.category_id) ?? []), t.id]));
    run(async () => {
      await post("categorize", { ids, category_id: target.id });
      return {
        message: `${many(ids.length)} ${ids.length === 1 ? "is" : "are"} now in ${target.name}.`,
        undo: async () => { for (const [category_id, group] of before) await post("categorize", { ids: group, category_id }); },
      };
    }, "Couldn’t save the category. Try again.");
  }
  function saveTag(remove: boolean) {
    if (!tag.trim()) return setError("Type a tag first, for example holiday.");
    run(async () => {
      const r = await post<{ tag: string; changed: string[] }>("tag", { ids, tag, remove });
      if (r.changed.length === 0) return { message: remove ? `None of them had the tag #${r.tag}.` : `All of them already had the tag #${r.tag}.` };
      return {
        message: remove ? `Removed #${r.tag} from ${many(r.changed.length)}.` : `Added #${r.tag} to ${many(r.changed.length)}.`,
        undo: () => post("tag", { ids: r.changed, tag: r.tag, remove: !remove }),
      };
    }, "Couldn’t change the tag. Try again.");
  }
  function saveMove() {
    if (!place) return setError("Choose an account first.");
    run(async () => {
      const r = await post<{ updated: number; from: { account_id: string; ids: string[] }[] }>("move", { ids, account_id: place.id });
      return {
        message: `Moved ${many(r.updated)} to ${place.name}.${r.updated < ids.length ? ` The other ${ids.length - r.updated === 1 ? "one was" : `${ids.length - r.updated} were`} already there.` : ""}`,
        undo: async () => { for (const f of r.from) await post("move", f); },
      };
    }, "Couldn’t move them. Try again.");
  }
  // Only payments the app added can be missing from a balance.
  const leftOut = picked.filter((t) => t.uncounted).length;
  const include = leftOut > 0;
  const balanceable = include || picked.every((t) => t.recurring_rule_id);
  function saveBalance() {
    run(async () => {
      const { changed } = await post<{ changed: string[] }>("count", { ids, count: include });
      return {
        message: include ? `Included ${many(changed.length)} in the balance.` : `The balance no longer includes ${many(changed.length)}.`,
        undo: () => post("count", { ids: changed, count: !include }),
      };
    }, "Couldn’t change the balance. Try again.");
  }
  function remove() {
    run(async () => {
      const r = await post<{ deleted: number; kept: number; undo: string[] }>("delete", { ids });
      const kept = r.kept === 0 ? "" : ` The other side of ${r.kept === 1 ? "one transfer" : `${r.kept} transfers`} is on another account’s statement, so it stays there as a separate entry.`;
      return { message: `Deleted ${many(r.deleted)}.${kept}`, undo: r.undo.length > 0 ? () => post("restore", { ids: r.undo }) : undefined };
    }, "Nothing was deleted. Try again.");
  }

  const note = (text: string) => <p className="text-sm text-muted">{text}</p>;
  return (
    <div role="region" aria-label="Selected transactions" className="sticky bottom-[calc(6rem+env(safe-area-inset-bottom))] z-10 mt-4 grid gap-2 rounded-2xl border border-border bg-surface p-3 shadow-xl lg:bottom-4">
      <div className="flex items-center justify-between gap-3 text-sm">
        <span className="font-medium">{picked.length} selected</span>
        <button type="button" onClick={onDone} className="-my-2 min-h-11 rounded-lg px-2 text-brand hover:bg-surface-2">Clear</button>
      </div>
      <div className="flex gap-1 rounded-xl bg-surface-2 p-1">
        {ACTIONS.filter((a) => a.value !== "balance" || balanceable).map((a) => (
          <button key={a.value} type="button" aria-expanded={action === a.value} onClick={() => { setAction(action === a.value ? null : a.value); setError(null); }}
            className={cx("min-h-11 flex-auto rounded-lg px-1 text-sm font-medium", action === a.value && "bg-surface shadow-sm", a.value === "delete" ? "text-expense" : action !== a.value && "text-muted hover:text-fg")}>
            {a.label}
          </button>
        ))}
      </div>
      {action === "category" && (transfers + splits > 0
        ? note("Transfers don’t use categories, and a split transaction has several. Take those out of the selection first.")
        : mixed
          ? note("You selected income and expenses. They use different categories, so choose only one type. The Type filter above can help.")
          : (
            <div className="flex gap-2">
              <Select aria-label={`Category for the selected ${kind === "income" ? "income" : "expenses"}`} value={target?.id ?? ""} onChange={(e) => { setCategory(e.target.value); setError(null); }}>
                <option value="">Choose a category</option>
                {categoryOptions(categories, kind).map(({ parent, children }) => (children.length === 0 ? (
                  <option key={parent.id} value={parent.id}>{parent.name}</option>
                ) : (
                  <optgroup key={parent.id} label={parent.name}>
                    <option value={parent.id}>{parent.name} (general)</option>
                    {children.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
                  </optgroup>
                )))}
              </Select>
              <Button disabled={busy} onClick={saveCategory}>{busy ? "Saving…" : "Save"}</Button>
            </div>
          ))}
      {action === "tag" && (
        <div className="grid gap-2 sm:grid-cols-[1fr_auto]">
          <Input aria-label="Tag for the selected transactions" placeholder="Tag, for example holiday" maxLength={40} list="all-tags" autoCapitalize="none" value={tag} onChange={(e) => { setTag(e.target.value); setError(null); }} />
          <datalist id="all-tags">{tags.map((t) => <option key={t} value={t} />)}</datalist>
          <div className="grid grid-cols-2 gap-2">
            <Button disabled={busy} onClick={() => saveTag(false)}>Add</Button>
            <Button variant="soft" disabled={busy} onClick={() => saveTag(true)}>Remove</Button>
          </div>
        </div>
      )}
      {action === "move" && (transfers > 0
        ? note("A transfer already names two accounts. Take transfers out of the selection, and open each one to change its accounts.")
        : places.length === 0
          ? note("There is no other account in the same currency to move these to.")
          : (
            <div className="flex gap-2">
              <Select aria-label="Account to move the selected transactions to" value={place?.id ?? ""} onChange={(e) => { setAccount(e.target.value); setError(null); }}>
                <option value="">Choose an account</option>
                {places.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
              </Select>
              <Button disabled={busy} onClick={saveMove}>{busy ? "Moving…" : "Move"}</Button>
            </div>
          ))}
      {action === "balance" && balanceable && (
        <div className="flex items-center gap-2">
          <span className="flex-1 text-sm">{include ? `The balance leaves out ${leftOut === picked.length ? (leftOut === 1 ? "this transaction" : "these transactions") : `${leftOut} of these`}. Include ${leftOut === 1 ? "it" : "them"}?` : `Leave ${picked.length === 1 ? "this payment" : "these payments"} out of the balance? Use this only if the money left before your first transaction.`}</span>
          <Button disabled={busy} onClick={saveBalance}>{busy ? "Saving…" : include ? "Include" : "Leave out"}</Button>
        </div>
      )}
      {action === "delete" && (
        <div className="flex items-center gap-2">
          <span className="flex-1 text-sm">Delete {many(picked.length)}? Your balances will change.</span>
          <Button variant="danger" disabled={busy} onClick={remove}>{busy ? "Deleting…" : "Delete"}</Button>
        </div>
      )}
      <ErrorNote message={error} />
    </div>
  );
}
