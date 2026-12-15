"use client";
import { useEffect, useState } from "react";
import { api, apiFetch, errMsg } from "@/lib/api";
import { ErrorNote } from "./ui";

interface Receipt { id: string; filename: string; content_type: string; size_bytes: number }
const MAX = 6 * 1024 * 1024;

const TOO_BIG_PDF = (n: string) => `${n} is a PDF over 6 MB. PDFs can't be shrunk here, so please provide one under 6 MB.`;

/** Photos over the limit are re-encoded as JPEG in the browser, scaled down until they fit. PDFs over the limit are refused. */
export async function prepareReceipt(file: File): Promise<File> {
  if (file.size <= MAX) return file;
  if (file.type === "application/pdf") throw new Error(TOO_BIG_PDF(file.name));
  let bmp: ImageBitmap;
  try {
    bmp = await createImageBitmap(file);
  } catch {
    throw new Error(`${file.name} couldn't be read to shrink it. Try a smaller photo.`);
  }
  let scale = Math.min(1, 3000 / Math.max(bmp.width, bmp.height));
  try {
    for (let i = 0; i < 6; i++) {
      const canvas = document.createElement("canvas");
      canvas.width = Math.max(1, Math.round(bmp.width * scale));
      canvas.height = Math.max(1, Math.round(bmp.height * scale));
      const ctx = canvas.getContext("2d");
      if (!ctx) break;
      ctx.fillStyle = "#fff";
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.drawImage(bmp, 0, 0, canvas.width, canvas.height);
      const blob = await new Promise<Blob | null>((r) => canvas.toBlob(r, "image/jpeg", 0.8));
      if (blob && blob.size <= MAX) return new File([blob], file.name.replace(/\.\w+$/, "") + ".jpg", { type: "image/jpeg" });
      scale *= 0.7;
    }
  } finally {
    bmp.close();
  }
  throw new Error(`${file.name} is still over 6 MB after shrinking. Try a smaller photo.`);
}

export async function uploadReceipt(txnId: string, file: File) {
  if (file.size > MAX) throw new Error(`${file.name} is over 6 MB. Try a smaller photo or a lower camera quality.`);
  const res = await apiFetch(`/transactions/${txnId}/receipts?name=${encodeURIComponent(file.name)}`, {
    method: "POST", body: file, headers: { "Content-Type": "application/octet-stream" },
  });
  if (!res.ok) {
    const j = await res.json().catch(() => null);
    throw new Error(j?.error?.message ?? (res.status >= 500 ? "The server hiccuped while saving that receipt. Try again in a moment." : `That receipt didn’t upload (error ${res.status}).`));
  }
}

const ACCEPT = "image/jpeg,image/png,image/webp,application/pdf";

/** Receipt picker. With a transaction id it uploads and lists straight away; without one it collects files for the parent to upload after saving. */
export function ReceiptsField({ txnId, pending, setPending }: { txnId?: string; pending: File[]; setPending: (f: File[]) => void }) {
  const [items, setItems] = useState<Receipt[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!txnId) return;
    api<Receipt[]>(`/transactions/${txnId}/receipts`).then(setItems).catch(() => {});
  }, [txnId]);

  async function pick(files: FileList | null) {
    if (!files?.length) return;
    setError(null);
    setBusy(true);
    try {
      const list: File[] = [];
      for (const f of Array.from(files)) list.push(await prepareReceipt(f));
      if (!txnId) return setPending([...pending, ...list].slice(0, 8));
      for (const f of list) await uploadReceipt(txnId, f);
      setItems(await api<Receipt[]>(`/transactions/${txnId}/receipts`));
    } catch (e) {
      setError(errMsg(e, "That receipt didn’t upload. Try again."));
    } finally {
      setBusy(false);
    }
  }
  async function remove(r: Receipt) {
    setError(null);
    try {
      await api(`/receipts/${r.id}`, { method: "DELETE" });
      setItems(items.filter((i) => i.id !== r.id));
    } catch (e) {
      setError(errMsg(e, "Couldn’t remove that receipt. Try again."));
    }
  }

  return (
    <div>
      <p className="mb-1 text-sm font-medium">Receipts</p>
      <ul className="mb-2 flex flex-wrap gap-2 text-sm">
        {items.map((r) => (
          <li key={r.id} className="flex items-center gap-1 rounded-full bg-surface-2 pl-3">
            <a href={`/api/v1/receipts/${r.id}`} target="_blank" rel="noreferrer" className="max-w-40 truncate py-2 text-brand">{r.filename}</a>
            <button type="button" onClick={() => remove(r)} aria-label={`Remove ${r.filename}`} className="grid size-11 place-items-center text-muted">✕</button>
          </li>
        ))}
        {pending.map((f, i) => (
          <li key={`${f.name}${i}`} className="flex items-center gap-1 rounded-full bg-surface-2 pl-3">
            <span className="max-w-40 truncate py-2">{f.name}</span>
            <button type="button" onClick={() => setPending(pending.filter((_, j) => j !== i))} aria-label={`Remove ${f.name}`} className="grid size-11 place-items-center text-muted">✕</button>
          </li>
        ))}
      </ul>
      <label className="inline-flex min-h-11 cursor-pointer items-center rounded-xl bg-surface-2 px-4 text-sm font-medium hover:bg-border">
        {busy ? "Uploading…" : "Add photo or PDF"}
        <input type="file" accept={ACCEPT} multiple className="sr-only" disabled={busy} onChange={(e) => { pick(e.target.files); e.target.value = ""; }} />
      </label>
      <ErrorNote message={error} />
    </div>
  );
}
