"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, type Txn } from "@/lib/api";
import { useSession } from "./session";
import { RepeatForm } from "./repeat-form";
import { TxnForm } from "./txn-form";
import { TxnHistory } from "./txn-history";
import { Button, Modal } from "./ui";

const WHERE = {
  subscription: { href: "/subscriptions", what: "subscription" },
  investment: { href: "/investments", what: "investment" },
  loan: { href: "/loans", what: "loan" },
  regular: { href: "/recurring", what: "recurring item" },
};

/** The repeating item a payment belongs to, or the way to make it into one. */
function Belongs({ txn, onMake, onLeave }: { txn: Txn; onMake: () => void; onLeave: () => void }) {
  const box = "mb-4 flex min-h-11 w-full items-center justify-between gap-3 rounded-xl border border-border px-3 py-2 text-left text-sm";
  if (txn.recurring_rule_id && txn.recurring_type) {
    const w = WHERE[txn.recurring_type];
    return (
      <Link href={w.href} onClick={onLeave} className={`${box} hover:bg-surface-2`}>
        <span className="min-w-0"><span aria-hidden>↻ </span>Part of the {w.what} <span className="font-semibold">{txn.recurring_name || "without a name"}</span></span>
        <span className="shrink-0 font-medium text-brand">View</span>
      </Link>
    );
  }
  // Transfers have their own form, and money back on a card isn’t income.
  if (txn.kind === "transfer" || txn.card_credit) return null;
  return (
    <button type="button" onClick={onMake} className={`${box} hover:bg-surface-2`}>
      <span className="min-w-0"><span aria-hidden>↻ </span>{txn.kind === "income" ? "Does this income repeat?" : "Is this a subscription, bill or SIP?"}</span>
      <span className="shrink-0 font-medium text-brand">{txn.kind === "income" ? "Make it recurring" : "Make it a subscription"}</span>
    </button>
  );
}

/** Why the balance leaves this one out, and the way to include it. */
function LeftOut({ txn, onCounted }: { txn: Txn; onCounted: () => void }) {
  const { bump, notify } = useSession();
  const [busy, setBusy] = useState(false);
  const count = (on: boolean) => api("/transactions/count", { method: "POST", body: { ids: [txn.id], count: on } });
  async function include() {
    setBusy(true);
    try {
      await count(true);
      onCounted();
      bump();
      notify(`The balance of ${txn.account_name} now includes it.`, { label: "Undo", run: () => { count(false).then(bump).catch((e) => notify(errMsg(e, "That couldn’t be undone. Try again."))); } });
    } catch (e) {
      notify(errMsg(e, "The balance wasn’t changed. Try again."));
      setBusy(false);
    }
  }
  return (
    <div className="mb-4 rounded-xl border border-warn/40 px-3 py-3 text-sm">
      <p className="font-medium">Not in the balance of {txn.account_name}</p>
      <p className="mt-1 text-muted">The app added this payment for a past date and found no transaction for it. When you import the statement that shows it, the app includes it. If it changed the balance you see here, include it now.</p>
      <Button variant="soft" className="mt-2" disabled={busy} onClick={include}>{busy ? "Saving…" : "Include it in the balance"}</Button>
    </div>
  );
}

/**
 * The dialog for changing or deleting a transaction, wherever it was opened from. `onGone` is called with true as soon as
 * it is deleted, and with false if it comes back (the server refused, or the user undid it).
 */
export function TxnEditModal({ txn, onClose, onGone }: { txn: Txn | null; onClose: () => void; onGone?: (id: string, gone: boolean) => void }) {
  const { bump, notify } = useSession();
  const [confirming, setConfirming] = useState(false);
  const [offering, setOffering] = useState(false);
  const [repeating, setRepeating] = useState(false);
  const close = () => { setRepeating(false); setConfirming(false); setOffering(false); onClose(); };

  async function undo(t: Txn) {
    try {
      await api(`/transactions/${t.id}/restore`, { method: "POST", body: {} });
      onGone?.(t.id, false);
      bump();
    } catch (e) {
      notify(errMsg(e, "It couldn’t be brought back. Try again."));
    }
  }
  async function remove(t: Txn) {
    close();
    onGone?.(t.id, true);
    try {
      const { kept_on } = await api<{ kept_on: string | null }>(`/transactions/${t.id}`, { method: "DELETE" });
      bump();
      if (kept_on) notify(`Deleted. The other side of this transfer is on ${kept_on}’s own statement, so it stays there as a separate entry.`);
      else notify(`Deleted ${t.payee || "the transaction"}.`, { label: "Undo", run: () => undo(t) });
    } catch (e) {
      onGone?.(t.id, false);
      notify(`${t.payee || "That transaction"} wasn’t deleted. ${errMsg(e, "Try again.")}`);
    }
  }

  return (
    <Modal open={!!txn} onClose={close} title={repeating ? (txn?.kind === "income" ? "Make it recurring" : "Make it a subscription") : "Edit transaction"}>
      {txn && (
        <>
          {repeating && (
            <>
              <Button variant="ghost" className="-ml-4 -mt-2 mb-2" onClick={() => setRepeating(false)}><span aria-hidden>‹</span> Back to the transaction</Button>
              <RepeatForm txnId={txn.id} onDone={() => { close(); bump(); }} />
            </>
          )}
          {/* Kept while the other form is open, so nothing typed here is lost. */}
          <div hidden={repeating}>
          {!offering && <Belongs txn={txn} onMake={() => setRepeating(true)} onLeave={close} />}
          {!offering && txn.uncounted && <LeftOut txn={txn} onCounted={close} />}
          <TxnForm initial={txn} onSaved={() => { close(); bump(); }} onOffer={setOffering} />
          {!offering && <TxnHistory key={txn.id} txn={txn} />}
          {!offering && <div className="mt-3 border-t border-border pt-3">
            {confirming ? (
              <div className="flex items-center gap-2">
                <span className="flex-1 text-sm">Delete this transaction?</span>
                <Button variant="ghost" onClick={() => setConfirming(false)}>Cancel</Button>
                <Button variant="danger" onClick={() => remove(txn)}>Delete</Button>
              </div>
            ) : (
              <Button variant="danger" className="w-full" onClick={() => setConfirming(true)}>Delete transaction</Button>
            )}
          </div>}
          </div>
        </>
      )}
    </Modal>
  );
}
