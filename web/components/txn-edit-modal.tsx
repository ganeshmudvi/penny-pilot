"use client";
import { useState } from "react";
import { api, errMsg, type Txn } from "@/lib/api";
import { useSession } from "./session";
import { TxnForm } from "./txn-form";
import { Button, Modal } from "./ui";

/**
 * The dialog for changing or deleting a transaction, wherever it was opened from. `onGone` is called with true as soon as
 * it is deleted, and with false if it comes back (the server refused, or the user undid it).
 */
export function TxnEditModal({ txn, onClose, onGone }: { txn: Txn | null; onClose: () => void; onGone?: (id: string, gone: boolean) => void }) {
  const { bump, notify } = useSession();
  const [confirming, setConfirming] = useState(false);
  const [offering, setOffering] = useState(false);
  const close = () => { setConfirming(false); setOffering(false); onClose(); };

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
    <Modal open={!!txn} onClose={close} title="Edit transaction">
      {txn && (
        <>
          <TxnForm initial={txn} onSaved={() => { close(); bump(); }} onOffer={setOffering} />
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
        </>
      )}
    </Modal>
  );
}
