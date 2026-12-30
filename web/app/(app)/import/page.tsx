"use client";
import Link from "next/link";
import { useEffect, useRef, useState } from "react";
import { api, errMsg, inUse, type Account, type Category, type ImportBatch, type ImportDetail, type ImportRow, type ImportMapping, type ImportPreview } from "@/lib/api";
import { useApi, useMore } from "@/lib/hooks";
import { fmtDate } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { BillBalance, OtherBalances, StatementBalance, type OpeningChoice } from "@/components/statement-balance";
import { FoundDeposits } from "@/components/found-deposits";
import { LoadedSubscriptionSuggestions } from "@/components/subscription-suggestions";
import { NewAccountModal } from "@/components/new-account-modal";
import { useSession } from "@/components/session";
import { Button, Card, CardTitle, ConfirmModal, Empty, ErrorNote, Field, Input, Modal, Money, PageHeader, Select, cx, MoreButton } from "@/components/ui";
import { ListSkeleton } from "@/components/skeletons";

type Step = "pick" | "map" | "review" | "done";

function toBase64(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

const stamp = (iso: string) => new Date(iso).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });

const FLAG: Record<string, { text: string; cls: string }> = {
  duplicate: { text: "Already recorded", cls: "bg-surface-2 text-muted" },
  possible_duplicate: { text: "Maybe a duplicate", cls: "bg-warn/15 text-warn" },
};

function ColSelect({ label, value, onChange, cols, optional }: { label: string; value: number | null; onChange: (v: number | null) => void; cols: string[]; optional?: boolean }) {
  return (
    <Field label={label}>
      <Select value={value === null ? "" : String(value)} onChange={(e) => onChange(e.target.value === "" ? null : Number(e.target.value))}>
        {optional && <option value="">None</option>}
        {!optional && value === null && <option value="">Choose a column</option>}
        {cols.map((c, i) => <option key={i} value={i}>{c || `Column ${i + 1}`}</option>)}
      </Select>
    </Field>
  );
}

interface RowPatch {
  ids?: string[]; category_id?: string; clear_category?: boolean; skip?: boolean; save_rule?: boolean;
  transfer_account_id?: string; clear_transfer?: boolean;
}

/** What the server will do with a change to some rows, so the screen can show it straight away. */
function applyPatch(d: ImportDetail, p: RowPatch, fits: (r: ImportRow, categoryId: string) => boolean): ImportDetail {
  const rows = d.rows.map((r) => {
    if (p.ids && !p.ids.includes(r.id)) return r;
    const next = { ...r };
    if (p.skip !== undefined) next.skip = p.skip;
    if (p.clear_transfer) next.transfer_account_id = null;
    if (p.transfer_account_id) Object.assign(next, { transfer_account_id: p.transfer_account_id, category_id: null, category_source: null });
    else if (p.clear_category) Object.assign(next, { category_id: null, category_source: null });
    else if (p.category_id) {
      next.transfer_account_id = null;
      if (fits(r, p.category_id)) Object.assign(next, { category_id: p.category_id, category_source: "manual" });
    }
    return next;
  });
  const keep = rows.filter((r) => !r.skip);
  const sum = (sign: 1 | -1) => keep.reduce((s, r) => s + Math.max(0, r.amount_minor * sign), 0);
  return {
    ...d, rows,
    summary: { ...d.summary, to_import: keep.length, skipped: rows.length - keep.length, uncategorized: keep.filter((r) => !r.category_id && !r.transfer_account_id).length, money_in_minor: sum(1), money_out_minor: sum(-1) },
  };
}

const LEFT = "penny.import.";
/** The answers about balances in a review that was left, if this device has them. */
function leftAt(id: string): { opening: OpeningChoice | null; included: Record<string, boolean>; useBill: boolean } | null {
  try { return JSON.parse(localStorage.getItem(LEFT + id) ?? "null"); } catch { return null; }
}
function forget(id: string) {
  try { localStorage.removeItem(LEFT + id); } catch { /* nothing was kept */ }
}

/** Statements listed at a time in the history. */
const PAGE = 20;

export default function ImportPage() {
  const { bump, notify } = useSession();
  const accounts = useApi<Account[]>("/accounts");
  const categories = useApi<Category[]>("/categories");
  const history = useApi<ImportBatch[]>(`/imports?limit=${PAGE}`);
  const batches = useMore(history.data, PAGE, (shown) => api<ImportBatch[]>(`/imports?limit=${PAGE}&offset=${shown.length}`));
  const [step, setStep] = useState<Step>("pick");
  const [accountId, setAccountId] = useState("");
  const [newAcct, setNewAcct] = useState(false);
  // The row that a new account is made for, from its transfer list.
  const [newFor, setNewFor] = useState<ImportRow | null>(null);
  const [file, setFile] = useState<{ name: string; b64: string; password?: string } | null>(null);
  const [shown, setShown] = useState(100);
  const [onlyTodo, setOnlyTodo] = useState(false);
  const [pickRow, setPickRow] = useState<string | null>(null);
  // Offered after picking a category on one row: the same payee's other rows that still have none.
  const [sameOffer, setSameOffer] = useState<{ payee: string; categoryId?: string; transferId?: string; ids: string[] } | null>(null);
  const [pwFile, setPwFile] = useState<File | null>(null);
  const [pw, setPw] = useState("");
  const [upPw, setUpPw] = useState("");
  const [pwError, setPwError] = useState<string | null>(null);
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  // A credit card statement states what is owed on its date; offered after the import so the card's balance can match.
  const [useBill, setUseBill] = useState(true);
  const [sureAccount, setSureAccount] = useState(false);
  const [mapping, setMapping] = useState<ImportMapping | null>(null);
  const [amountMode, setAmountMode] = useState<"single" | "split">("single");
  const [detail, setDetail] = useState<ImportDetail | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [bulkCat, setBulkCat] = useState("");
  const [remember, setRemember] = useState(true);
  const [result, setResult] = useState<{ added: number; skipped: number; uncategorized: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [opening, setOpening] = useState<OpeningChoice | null>(null);
  const [openingMissing, setOpeningMissing] = useState(false);
  const [included, setIncluded] = useState<Record<string, boolean>>({});
  const balanceRef = useRef<HTMLDivElement>(null);
  const [undoing, setUndoing] = useState<{ id: string; name: string } | null>(null);
  const input = useRef<HTMLInputElement>(null);
  // The server keeps the choices on rows. The answers about balances are kept here until the import is added.
  const batchId = step === "review" ? detail?.batch.id : undefined;
  useEffect(() => {
    if (!batchId) return;
    try { localStorage.setItem(LEFT + batchId, JSON.stringify({ opening, included, useBill })); } catch { /* private mode: only this visit keeps them */ }
  }, [batchId, opening, included, useBill]);

  // Money credited to a card is a refund, filed under the spending it gives back.
  const onCard = (accounts.data ?? []).find((a) => a.id === detail?.batch.account_id)?.type === "credit_card";
  const accts = (accounts.data ?? []).filter((a) => inUse(a) && a.type !== "loan");
  const acct = accts.find((a) => a.id === accountId);
  const refresh = () => { history.reload(); };

  async function pickFile(f: File | undefined, typed?: string) {
    const password = typed || upPw || undefined;
    if (!f) return;
    setError(null);
    if (!accountId) return setError("Pick the account this statement belongs to first, or choose “Create a new account” from the list. That way the right currency and duplicates are used.");
    if (f.size > 20 * 1024 * 1024) return setError("That file is over 20 MB. Download a shorter date range and try again.");
    setBusy(true);
    try {
      const b64 = toBase64(await f.arrayBuffer());
      const pv = await api<ImportPreview>("/imports/preview", { method: "POST", body: { content_b64: b64, filename: f.name, account_id: accountId, password } });
      setFile({ name: f.name, b64, password });
      setPwFile(null); setPw(""); setPwError(null);
      setPreview(pv);
      setSureAccount(false);
      setMapping(pv.mapping ?? { header_row: 0, date_col: 0, description_col: Math.min(1, (pv.rows[0]?.length ?? 1) - 1), amount_col: null, debit_col: null, credit_col: null, reference_col: null, date_format: "dmy", decimal: ".", invert: false });
      setAmountMode(pv.mapping && pv.mapping.amount_col === null && pv.mapping.debit_col !== null ? "split" : "single");
      setStep("map");
    } catch (e) {
      const msg = errMsg(e, "Could not read that file");
      if (/password/i.test(msg) && f.type !== "text/csv" && /\.pdf$/i.test(f.name)) { setPwFile(f); setPwError(password ? msg : null); setPw(""); }
      else setError(msg);
    } finally {
      setBusy(false);
      if (input.current) input.current.value = "";
    }
  }

  async function stage() {
    if (!file || !mapping) return;
    const m = { ...mapping };
    if (amountMode === "split") m.indicator_col = null;
    if (amountMode === "single") { m.debit_col = null; m.credit_col = null; if (m.amount_col === null) return setError("Choose the column that holds the amount."); }
    else { m.amount_col = null; if (m.debit_col === null && m.credit_col === null) return setError("Choose at least a debit or a credit column."); }
    setBusy(true); setError(null);
    try {
      const d = await api<ImportDetail>("/imports", { method: "POST", body: { content_b64: file.b64, filename: file.name, account_id: accountId, mapping: m, remember, password: file.password } });
      setDetail(d);
      setOpening(null); setIncluded({}); setUseBill(true); setOpeningMissing(false);
      setSelected(new Set());
      setStep("review");
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not read the file with this mapping");
    } finally {
      setBusy(false);
    }
  }

  const key = (p: string) => p.trim().replace(/\s+/g, " ").toLowerCase();
  /** One payee’s money usually goes to the same place each month, so the other rows are offered too. */
  function markTransfer(r: ImportRow, transferId: string) {
    patch({ ids: [r.id], transfer_account_id: transferId });
    const ids = key(r.payee) ? rows.filter((o) => o.id !== r.id && !o.skip && !o.transfer_account_id && key(o.payee) === key(r.payee) && (o.amount_minor > 0) === (r.amount_minor > 0)).map((o) => o.id) : [];
    setSameOffer(ids.length ? { payee: r.payee, transferId, ids } : null);
  }
  function offerSame(r: ImportRow, categoryId: string) {
    // Money back is judged one row at a time.
    const back = r.amount_minor > 0 && !onCard && categories.data?.find((c) => c.id === categoryId)?.kind === "expense";
    const ids = categoryId && !back && key(r.payee) ? rows.filter((o) => o.id !== r.id && !o.skip && !o.category_id && !o.transfer_account_id && key(o.payee) === key(r.payee) && (o.amount_minor > 0) === (r.amount_minor > 0)).map((o) => o.id) : [];
    setSameOffer(ids.length ? { payee: r.payee, categoryId, ids } : null);
  }

  // Choices show at once and are saved in the order they were made. Only the last answer is shown, so an earlier one
  // can't undo a newer choice on screen; if one is refused, the rows go back to what the server has.
  const saving = useRef<{ last: Promise<boolean>; n: number }>({ last: Promise.resolve(true), n: 0 });
  function patch(body: RowPatch) {
    if (!detail) return;
    setError(null);
    const url = `/imports/${detail.batch.id}`;
    const kindOf = (id: string) => categories.data?.find((c) => c.id === id)?.kind;
    setDetail((d) => (d ? applyPatch(d, body, (r, cat) => kindOf(cat) === (r.amount_minor > 0 && !onCard ? "income" : "expense") || (body.ids?.length === 1 && !body.save_rule && kindOf(cat) === "expense")) : d));
    const mine = ++saving.current.n;
    const show = (next: ImportDetail) => { if (mine === saving.current.n) setDetail((d) => (d?.batch.id === next.batch.id ? next : d)); };
    saving.current.last = saving.current.last.then(async () => {
      try {
        show(await api<ImportDetail>(url, { method: "PATCH", body }));
        return true;
      } catch (e) {
        setError(errMsg(e, "That change wasn’t saved, so the row is back to how it was. Try again."));
        const fresh = await api<ImportDetail>(url).catch(() => null);
        if (fresh) show(fresh);
        return false;
      }
    });
  }

  async function commit() {
    if (!detail) return;
    const asked = detail.other_balances.filter((o) => !o.first_entry_on);
    if ((detail.balance?.kind === "ask" && !opening) || asked.some((o) => included[o.account_id] === undefined)) {
      setOpeningMissing(true);
      // To the first question still open, once its message is on screen.
      requestAnimationFrame(() => balanceRef.current?.querySelector("[role=alert]")?.scrollIntoView({ block: "center" }));
      return;
    }
    setBusy(true);
    try {
      // Add exactly what is on screen: wait for the last choices to be saved, and stop if one wasn't.
      if (!(await saving.current.last)) return;
      setError(null);
      setResult(await api(`/imports/${detail.batch.id}/commit`, { method: "POST", body: { opening: detail.bill ? (useBill ? "statement" : "keep") : detail.balance?.kind === "ask" ? opening : undefined, included } }));
      forget(detail.batch.id);
      setStep("done");
      refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not add the transactions");
    } finally {
      setBusy(false);
    }
  }

  /** Picks up a review that was left. Its choices were saved as they were made. */
  async function resume(id: string) {
    setError(null);
    try {
      const d = await api<ImportDetail>(`/imports/${id}`);
      reset();
      setAccountId(d.batch.account_id);
      setDetail(d);
      const left = leftAt(id);
      setOpening(left?.opening ?? null); setIncluded(left?.included ?? {}); setUseBill(left?.useBill ?? true); setOpeningMissing(false); setSameOffer(null);
      setStep("review");
      window.scrollTo({ top: 0 });
    } catch (e) {
      notify(errMsg(e, "Couldn’t open that import. Try again."));
    }
  }

  async function discard() {
    if (detail) forget(detail.batch.id);
    if (detail && detail.batch.status === "staged") await api(`/imports/${detail.batch.id}`, { method: "DELETE" }).catch(() => {});
    reset();
  }

  /** Back to matching the columns of the same file; what was staged with the wrong ones goes. */
  async function recheck() {
    if (detail?.batch.status === "staged") await api(`/imports/${detail.batch.id}`, { method: "DELETE" }).catch(() => {});
    setDetail(null);
    setStep("map");
  }

  async function undo(id: string) {
    await api(`/imports/${id}/undo`, { method: "POST", body: {} });
    refresh();
    if (detail?.batch.id === id) reset();
    else bump();
  }
  async function removeBatch(id: string) {
    try { await history.optimistic((all) => all.filter((b) => b.id !== id), () => api(`/imports/${id}`, { method: "DELETE" })); }
    catch (e) { notify(errMsg(e, "Couldn’t remove that import. Try again.")); }
  }

  function reset() {
    bump(); // balances changed: refresh the rest of the app once the summary is dismissed
    setStep("pick"); setShown(100); setOnlyTodo(false); setFile(null); setPreview(null); setMapping(null); setDetail(null); setResult(null); setSelected(new Set()); setError(null);
  }

  // Worth finishing even when every row is one you already have.
  const fixesBalance = detail?.balance?.kind === "ask" || detail?.balance?.kind === "set" || (!!detail?.bill?.latest && useBill && detail.bill.due_minor !== detail.bill.owed_otherwise_minor);
  // A card bill in a bank account makes both wrong: the bank loses money it never paid, and the card misses a month.
  const wrongAccount = !!preview?.card_bill && !!acct && acct.type !== "credit_card";
  const cols = preview ? (preview.rows[mapping?.header_row ?? 0] ?? []) : [];
  const rows = detail?.rows ?? [];
  // Purchases outnumber payments on any ordinary card statement.
  const credits = rows.filter((r) => r.amount_minor > 0).length;
  const backwards = !!preview && rows.length >= 3 && credits > rows.length - credits;
  const filtered = onlyTodo ? rows.filter((r) => !r.skip && !r.category_id && !r.transfer_account_id) : rows;
  const visible = filtered.slice(0, shown);
  const others = accts.filter((a) => a.id !== accountId && a.currency === detail?.batch.currency);
  /** The other account, when the row leaves no doubt. With one other account, that can still be the wrong one. */
  function sureTransfer(r: ImportRow): string | null {
    if (others.some((a) => a.id === r.usual_transfer_account_id)) return r.usual_transfer_account_id;
    if (!r.looks_like_transfer) return null;
    const cards = others.filter((a) => a.type === "credit_card");
    const cash = others.filter((a) => a.type === "cash");
    if (/\b(atm|nwd|eaw|awb)\b|cash w(d|ith)/i.test(r.description)) return cash.length === 1 ? cash[0].id : null;
    // Each plan and deposit has its own account, so which one it is stays the user’s answer.
    if (/\b(sip|rd|fd|mutual|deposit)\b/i.test(r.description)) return null;
    if (/card|\bcc\b/i.test(r.description)) return cards.length === 1 ? cards[0].id : null;
    return null;
  }
  const set = <K extends keyof ImportMapping>(k: K, v: ImportMapping[K]) => mapping && setMapping({ ...mapping, [k]: v });
  const allSelected = rows.length > 0 && rows.every((r) => selected.has(r.id));
  const toggle = (id: string) => setSelected((s) => { const n = new Set(s); if (n.has(id)) n.delete(id); else n.add(id); return n; });

  return (
    <>
      <PageHeader title="Import a statement" action={step !== "pick" && step !== "done" ? <Button variant="ghost" onClick={discard}>Start over</Button> : undefined} />
      <ErrorNote message={error} />

      {step === "pick" && (
        <Card>
          <p className="mb-5 text-sm text-muted">Upload the statement your bank or card issuer offers: CSV, Excel, text or PDF. PDFs work best when they’re the text kind (not a scan), and you can correct anything we misread in the review step. You review everything before a single transaction is added, and you can undo the whole import afterwards. The file itself is never stored.</p>
          <div className="grid grid-cols-1 gap-4">
            <Field label="Which account is this statement for?">
              <Select value={accountId} onChange={(e) => (e.target.value === "__new__" ? setNewAcct(true) : setAccountId(e.target.value))}>
                <option value="">Choose an account</option>
                {accts.map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
                <option value="__new__">+ Create a new account…</option>
              </Select>
            </Field>
            <Field label="PDF password (optional)" hint="Used once to open the file and never stored. Skip it and we’ll ask if the PDF turns out to need one.">
              <Input type="password" autoComplete="off" placeholder="Only if your PDF is password-protected" value={upPw} onChange={(e) => setUpPw(e.target.value)} />
            </Field>
          </div>
          <div
            onDragOver={(e) => { e.preventDefault(); setDragging(true); }}
            onDragLeave={() => setDragging(false)}
            onDrop={(e) => { e.preventDefault(); setDragging(false); pickFile(e.dataTransfer.files[0]); }}
            className={cx("mt-5 grid place-items-center rounded-2xl border-2 border-dashed px-4 py-10 text-center", dragging ? "border-brand bg-brand/5" : "border-border")}
          >
            <p className="font-medium">{busy ? "Reading your file…" : "Drop a statement here"}</p>
            <p className="mt-1 text-sm text-muted">or</p>
            <Button className="mt-2" variant="soft" disabled={busy} onClick={() => input.current?.click()}>Choose a file</Button>
            <input ref={input} type="file" accept=".csv,.txt,.xls,.xlsx,.pdf,text/csv,text/plain,application/pdf,application/vnd.ms-excel,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" className="hidden" onChange={(e) => pickFile(e.target.files?.[0])} />
          </div>
        </Card>
      )}

      {step === "map" && preview && mapping && (
        <Card>
          <CardTitle>Match the columns</CardTitle>
          {preview.already_imported && <p className="mb-3 rounded-xl bg-warn/10 px-3 py-2 text-sm text-warn">You already imported this exact file into {preview.already_imported.account_name}{preview.already_imported.committed_at && ` on ${stamp(preview.already_imported.committed_at)}`}. {preview.already_imported.account_id === accountId ? "Anything already recorded will be marked, so re-importing is safe." : `Continuing adds it to ${acct?.name ?? "this account"} as well. If that isn’t what you want, go back and choose the other account.`}</p>}
          {wrongAccount && (
            <div role="alert" className="mb-4 rounded-xl bg-warn/10 px-3 py-3 text-sm">
              <p><span className="font-semibold">This looks like a credit card bill, but {acct.name} is not a credit card.</span> Importing it here would count your card spending against {acct.name}, and the card would miss it.</p>
              <Button variant="soft" className="mt-3" onClick={reset}>Choose the card instead</Button>
              <label className="mt-1 flex min-h-11 items-center gap-2"><input type="checkbox" className="size-5 shrink-0" checked={sureAccount} onChange={(e) => setSureAccount(e.target.checked)} /> It does belong to {acct.name}</label>
            </div>
          )}
          <p className="mb-3 text-sm text-muted">{preview.mapping_source === "saved" ? "Using the columns you set up last time for this account." : preview.mapping_source === "guessed" ? "We made a best guess from the header row. Check it against the sample." : "We couldn’t recognise the columns. Choose them below."}</p>
          <div className="mb-4 overflow-x-auto rounded-xl border border-border">
            <table className="w-full text-xs">
              <tbody>
                {preview.rows.slice(0, 8).map((r, i) => (
                  <tr key={i} className={cx(i === mapping.header_row ? "bg-surface-2 font-semibold" : i < mapping.header_row ? "text-muted/60" : "")}>
                    {r.map((c, j) => <td key={j} className="max-w-48 truncate whitespace-nowrap px-2 py-1">{c}</td>)}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field label="Header row">
              <Select value={mapping.header_row} onChange={(e) => set("header_row", Number(e.target.value))}>
                {preview.rows.slice(0, 12).map((r, i) => <option key={i} value={i}>Row {i + 1}: {r.slice(0, 3).join(", ").slice(0, 40)}</option>)}
              </Select>
            </Field>
            <ColSelect label="Date" value={mapping.date_col} onChange={(v) => v !== null && set("date_col", v)} cols={cols} />
            <ColSelect label="Description" value={mapping.description_col} onChange={(v) => v !== null && set("description_col", v)} cols={cols} />
            <ColSelect label="Reference (optional)" value={mapping.reference_col} onChange={(v) => set("reference_col", v)} cols={cols} optional />
          </div>
          <div className="mt-3 flex flex-wrap gap-2" role="radiogroup" aria-label="Amount layout">
            <Button type="button" role="radio" aria-checked={amountMode === "single"} variant={amountMode === "single" ? "soft" : "ghost"} onClick={() => setAmountMode("single")}>One amount column</Button>
            <Button type="button" role="radio" aria-checked={amountMode === "split"} variant={amountMode === "split" ? "soft" : "ghost"} onClick={() => setAmountMode("split")}>Separate debit and credit</Button>
          </div>
          <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2">
            {amountMode === "single" ? (
              <>
                <ColSelect label="Amount" value={mapping.amount_col} onChange={(v) => set("amount_col", v)} cols={cols} />
                <ColSelect label="Credit marker (Cr / Dr)" value={mapping.indicator_col ?? null} onChange={(v) => set("indicator_col", v)} cols={cols} optional />
              </>
            ) : (
              <>
                <ColSelect label="Money out (debit)" value={mapping.debit_col} onChange={(v) => set("debit_col", v)} cols={cols} optional />
                <ColSelect label="Money in (credit)" value={mapping.credit_col} onChange={(v) => set("credit_col", v)} cols={cols} optional />
              </>
            )}
            <Field label="Date order" hint={preview.date_ambiguous ? "Heads up: every date in the sample is valid either way, so this one’s worth a glance." : undefined}>
              <Select value={mapping.date_format} onChange={(e) => set("date_format", e.target.value as ImportMapping["date_format"])}>
                <option value="dmy">Day / Month / Year</option><option value="mdy">Month / Day / Year</option><option value="ymd">Year / Month / Day</option>
              </Select>
            </Field>
            <Field label="Decimal mark"><Select value={mapping.decimal} onChange={(e) => set("decimal", e.target.value as ImportMapping["decimal"])}><option value=".">Dot (1,234.56)</option><option value=",">Comma (1.234,56)</option></Select></Field>
          </div>
          {amountMode === "single" && (
            <label className="mt-1 inline-flex min-h-11 items-center gap-2 text-sm sm:min-h-8"><input type="checkbox" className="size-5" checked={mapping.invert} onChange={(e) => set("invert", e.target.checked)} /> My statement lists spending as positive numbers (typical for credit cards)</label>
          )}
          <label className="inline-flex min-h-11 items-center gap-2 text-sm sm:min-h-8"><input type="checkbox" className="size-5" checked={remember} onChange={(e) => setRemember(e.target.checked)} /> Remember these columns for {acct?.name ?? "this account"}</label>
          <div className="mt-4 flex gap-2"><Button disabled={busy || (wrongAccount && !sureAccount)} onClick={stage}>{busy ? "Reading…" : "Continue to review"}</Button><Button variant="ghost" onClick={reset}>Back</Button></div>
        </Card>
      )}

      {step === "review" && detail && (
        <>
          <div className="mb-3 grid grid-cols-2 gap-3 sm:grid-cols-4">
            <Card className="!p-3"><p className="text-xs text-muted">Will be added</p><p className="text-xl font-semibold">{detail.summary.to_import}</p></Card>
            <Card className="!p-3"><p className="text-xs text-muted">Skipped</p><p className="text-xl font-semibold">{detail.summary.skipped}</p></Card>
            <Card className="!p-3"><p className="text-xs text-muted">Money out / in</p><p className="text-sm font-semibold"><Money minor={detail.summary.money_out_minor} currency={detail.batch.currency} /> / <Money minor={detail.summary.money_in_minor} currency={detail.batch.currency} /></p></Card>
            <Card className={cx("!p-3", detail.summary.uncategorized > 0 && "border-warn/40")}><p className="text-xs text-muted">Need a category</p><p className="text-xl font-semibold">{detail.summary.uncategorized}</p></Card>
          </div>
          {onCard && backwards && (
            <div role="alert" className="mb-3 rounded-xl bg-warn/10 px-3 py-3 text-sm">
              <p><span className="font-semibold">Most of this statement is counted as money paid to the card, not spending.</span> If these are purchases, go back and pick the Cr / Dr column, or tick “My statement lists spending as positive numbers”.</p>
              <Button variant="soft" className="mt-3" onClick={file ? recheck : discard}>Go back to the columns</Button>
            </div>
          )}
          {detail.rejected.length > 0 && <p className="mb-3 rounded-xl bg-warn/10 px-3 py-2 text-sm text-warn">{detail.rejected.length} line{detail.rejected.length > 1 ? "s" : ""} couldn’t be read and were left out. {detail.rejected[0]}</p>}
          {detail.summary.duplicates > 0 && <p className="mb-3 rounded-xl bg-surface-2 px-3 py-2 text-sm text-muted">{detail.summary.duplicates} row{detail.summary.duplicates > 1 ? "s match" : " matches"} transactions you already have, so {detail.summary.duplicates > 1 ? "they’re" : "it’s"} skipped. Untick Skip to bring one in anyway.</p>}
          <div ref={balanceRef}>
            {detail.balance && (
              <StatementBalance check={detail.balance} account={detail.batch.account_name} currency={detail.batch.currency} choice={opening} onChoose={setOpening} missing={openingMissing && !opening} />
            )}
            {onCard && <BillBalance bill={detail.bill} account={detail.batch.account_name} currency={detail.batch.currency} use={useBill} onUse={setUseBill} />}
            <OtherBalances others={detail.other_balances} currency={detail.batch.currency} included={included} onChoose={(id, yes) => setIncluded((all) => ({ ...all, [id]: yes }))} missing={openingMissing} />
          </div>
          <Card className="!p-0">
            <div className="flex flex-wrap items-center gap-2 border-b border-border p-3">
              <label className="inline-flex min-h-11 items-center gap-2 text-sm sm:min-h-8"><input type="checkbox" className="size-5" checked={allSelected} onChange={() => setSelected(allSelected ? new Set() : new Set(rows.map((r) => r.id)))} /> {selected.size > 0 ? `${selected.size} selected` : "Select all"}</label>
              <label className="inline-flex min-h-11 items-center gap-2 text-sm sm:min-h-8 text-muted"><input type="checkbox" className="size-5" checked={onlyTodo} onChange={(e) => { setOnlyTodo(e.target.checked); setShown(100); }} /> Only rows needing a category</label>
              {selected.size > 0 && (
                <>
                  <div className="w-44"><Select aria-label="Category for selected rows" value={bulkCat} onChange={(e) => setBulkCat(e.target.value)}><option value="">Set category…</option>{(categories.data ?? []).map((c) => <option key={c.id} value={c.id}>{c.name} ({c.kind})</option>)}</Select></div>
                  <Button variant="soft" disabled={!bulkCat} onClick={() => { patch({ ids: [...selected], category_id: bulkCat, save_rule: true }); setBulkCat(""); }}>Apply and remember</Button>
                  <Button variant="ghost" onClick={() => patch({ ids: [...selected], skip: true })}>Skip</Button>
                  <Button variant="ghost" onClick={() => patch({ ids: [...selected], skip: false })}>Include</Button>
                </>
              )}
            </div>
            {sameOffer && (
              <div role="status" className="flex flex-wrap items-center gap-2 border-b border-border bg-brand/5 p-3 text-sm">
                <p className="min-w-0 flex-1 basis-56">
                  {sameOffer.ids.length === 1 ? "1 other row" : `${sameOffer.ids.length} other rows`} to <span className="font-semibold">{sameOffer.payee}</span> {sameOffer.transferId
                    ? <>{sameOffer.ids.length === 1 ? "is" : "are"} not a transfer yet. Mark {sameOffer.ids.length === 1 ? "it" : "them"} as a transfer with <span className="font-semibold">{others.find((a) => a.id === sameOffer.transferId)?.name ?? "this account"}</span> too?</>
                    : <>{sameOffer.ids.length === 1 ? "has" : "have"} no category. Mark {sameOffer.ids.length === 1 ? "it" : "them"} as <span className="font-semibold">{(categories.data ?? []).find((c) => c.id === sameOffer.categoryId)?.name ?? "this category"}</span> too?</>}
                </p>
                <Button variant="soft" onClick={() => { patch({ ids: sameOffer.ids, ...(sameOffer.transferId ? { transfer_account_id: sameOffer.transferId } : { category_id: sameOffer.categoryId }) }); setSameOffer(null); }}>{sameOffer.ids.length === 1 ? "Yes, mark it" : `Yes, mark all ${sameOffer.ids.length}`}</Button>
                <Button variant="ghost" onClick={() => setSameOffer(null)}>No</Button>
              </div>
            )}
            <ul className="divide-y divide-border">
              {visible.map((r) => {
                const cats = (categories.data ?? []).filter((c) => c.kind === (r.amount_minor > 0 && !onCard ? "income" : "expense"));
                return (
                  <li key={r.id} className={cx("flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2.5", r.skip && "opacity-50")}>
                    <label className="grid size-11 place-items-center sm:size-8"><input type="checkbox" className="size-5" aria-label={`Select ${r.payee}`} checked={selected.has(r.id)} onChange={() => toggle(r.id)} /></label>
                    <div className="min-w-0 flex-1 basis-48">
                      <p className="truncate text-sm font-medium">{r.payee}{FLAG[r.flag] && <span className={cx("ml-2 rounded-full px-2 py-0.5 text-xs", FLAG[r.flag].cls)}>{FLAG[r.flag].text}</span>}</p>
                      <p className="truncate text-xs text-muted">{fmtDate(r.occurred_on, { month: "short", day: "numeric", year: "numeric" })} · {r.description}</p>
                    </div>
                    <Money minor={Math.abs(r.amount_minor)} currency={detail.batch.currency} sign={r.amount_minor > 0 ? "income" : "expense"} className="text-sm font-semibold" />
                    <div className="w-40 shrink-0">
                      {r.transfer_account_id ? (
                        <Select aria-label={`Transfer account for ${r.payee}`} value={r.transfer_account_id} onChange={(e) => { if (e.target.value === "new") { setNewFor(r); setNewAcct(true); } else if (e.target.value) markTransfer(r, e.target.value); else patch({ ids: [r.id], clear_transfer: true }); }}>
                          <option value="">Not a transfer</option>
                          {others.map((a) => <option key={a.id} value={a.id}>{r.amount_minor > 0 ? "From" : "To"} {a.name}</option>)}
                          <option value="new">Create a new account…</option>
                        </Select>
                      ) : (
                        <>
                          <Select aria-label={`Category for ${r.payee}`} value={r.category_id ?? ""} onChange={(e) => { patch({ ids: [r.id], category_id: e.target.value || undefined, clear_category: !e.target.value }); offerSame(r, e.target.value); }} className={cx(!r.category_id && !r.skip && "border-warn")}>
                            <option value="">{r.category_id ? "—" : "Pick a category"}</option>
                            {cats.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
                            {r.amount_minor > 0 && !onCard && <optgroup label="Money back on spending in">{(categories.data ?? []).filter((c) => c.kind === "expense").map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}</optgroup>}
                          </Select>
                          {r.category_source && r.category_source !== "manual" && <span className="text-[0.6875rem] text-muted">suggested ({r.category_source === "keyword" ? "keyword" : r.category_source === "rule" ? "your rule" : "past entries"})</span>}
                          {pickRow === r.id ? (
                            <Select aria-label={`Transfer account for ${r.payee}`} value="" onChange={(e) => { if (e.target.value === "new") { setNewFor(r); setNewAcct(true); } else if (e.target.value) markTransfer(r, e.target.value); setPickRow(null); }} className="mt-1.5">
                              <option value="">Choose the other account</option>
                              {others.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
                              <option value="new">Create a new account…</option>
                            </Select>
                          ) : (
                            <button type="button" className={cx("inline-flex min-h-11 items-center text-xs sm:min-h-8", (r.looks_like_transfer || r.usual_transfer_account_id) ? "font-medium text-brand" : "text-muted underline")} onClick={() => { const sure = sureTransfer(r); if (sure) markTransfer(r, sure); else setPickRow(r.id); }}>
                              {r.looks_like_transfer || r.usual_transfer_account_id ? "Looks like a transfer: mark it" : "Mark as transfer"}
                            </button>
                          )}
                        </>
                      )}
                    </div>
                    <label className="inline-flex min-h-11 items-center gap-2 px-1 text-xs text-muted sm:min-h-8"><input type="checkbox" className="size-5" checked={r.skip} onChange={(e) => patch({ ids: [r.id], skip: e.target.checked })} /> Skip</label>
                  </li>
                );
              })}
            </ul>
            {filtered.length > visible.length && <div className="border-t border-border p-3 text-center"><Button variant="soft" onClick={() => setShown(shown + 200)}>Show 200 more ({filtered.length - visible.length} left)</Button></div>}
            {filtered.length === 0 && <p className="p-4 text-center text-sm text-muted">Nothing left to categorize here.</p>}
          </Card>
          <div className="sticky bottom-[calc(4.5rem+env(safe-area-inset-bottom))] mt-3 flex items-center gap-2 rounded-2xl border border-border bg-surface p-3 lg:bottom-4">
            <Button disabled={busy || (detail.summary.to_import === 0 && !fixesBalance)} onClick={commit}>{busy ? "Adding…" : detail.summary.to_import === 0 && fixesBalance ? "Update balance" : `Add ${detail.summary.to_import} transaction${detail.summary.to_import === 1 ? "" : "s"}`}</Button>
            {detail.summary.uncategorized > 0 && <span className="text-xs text-muted">{detail.summary.uncategorized} will land uncategorized, which skews budgets.</span>}
          </div>
        </>
      )}

      {step === "done" && result && (
        <Card>
          <h2 className="text-lg font-semibold">Done. {result.added} transaction{result.added === 1 ? "" : "s"} added.</h2>
          <p className="mt-1 text-sm text-muted">{result.skipped > 0 && `${result.skipped} skipped. `}{result.uncategorized > 0 ? `${result.uncategorized} still ${result.uncategorized === 1 ? "needs" : "need"} a category.` : "Everything is categorized."} Budgets and dashboards already reflect them.</p>
          {result.uncategorized > 0 && <Link href="/transactions?category_id=none" className="mt-3 inline-flex min-h-11 items-center rounded-xl bg-brand px-4 text-sm font-medium text-brand-fg hover:opacity-90">Choose categories</Link>}
          <div className="mt-4 flex gap-2"><Button variant={result.uncategorized > 0 ? "soft" : "primary"} onClick={reset}>Import another</Button>{detail && <Button variant="ghost" onClick={() => setUndoing({ id: detail.batch.id, name: detail.batch.filename })}>Undo this import</Button>}</div>
        </Card>
      )}
      {step === "done" && result && <div className="mt-4"><FoundDeposits className="mb-4" /><LoadedSubscriptionSuggestions /></div>}

      <Card className="mt-6">
        <CardTitle>Import history</CardTitle>
        {history.loading && !history.data && <ListSkeleton rows={3} />}
        {history.data && history.data.length === 0 && <Empty title="No imports yet" hint="Each statement you add is listed here, and can be undone as a whole." />}
        <ul className="divide-y divide-border text-sm">
          {batches.items.map((b) => (
            <li key={b.id} className="flex flex-wrap items-center gap-3 py-2.5">
              <div className="min-w-0 flex-1"><p className="truncate font-medium">{b.filename}</p><p className="text-xs text-muted">{b.account_name} · {stamp(b.created_at)} · {b.status === "committed" ? `${b.added_count} added` : b.status === "undone" ? "undone" : "not finished"}</p></div>
              {b.status === "committed" && <Button variant="ghost" onClick={() => setUndoing({ id: b.id, name: b.filename })}>Undo</Button>}
              {b.status === "staged" && detail?.batch.id !== b.id && <Button variant="soft" onClick={() => resume(b.id)} aria-label={`Continue ${b.filename}`}>Continue</Button>}
              {b.status !== "committed" && <Button variant="ghost" onClick={() => removeBatch(b.id)}>Remove</Button>}
            </li>
          ))}
        </ul>
        <MoreButton list={batches} />
      </Card>
      <NewAccountModal
        open={newAcct}
        onClose={() => { setNewAcct(false); setNewFor(null); }}
        onCreated={(a) => {
          if (newFor && a.currency === detail?.batch.currency) markTransfer(newFor, a.id);
          else if (newFor) notify(`${a.name} is in ${a.currency}, so it can’t be the other side of this transfer.`);
          else setAccountId(a.id);
          setNewAcct(false); setNewFor(null); setError(null); bump();
        }}
      />
      <Modal open={pwFile !== null} onClose={() => { setPwFile(null); setPw(""); setPwError(null); }} title="This PDF is password-protected">
        <form onSubmit={(e) => { const problem = checkForm(e); setPwError(problem); if (!problem) pickFile(pwFile ?? undefined, pw); }} noValidate className="space-y-3">
          <p className="text-sm text-muted">{pwFile?.name}. The password is used once to open the file and is never stored.</p>
          <Field label="PDF password"><Input type="password" required data-missing="Enter the PDF’s password. Banks usually put the hint in the email that carried the statement." data-autofocus autoComplete="off" value={pw} onChange={(e) => setPw(e.target.value)} /></Field>
          <ErrorNote message={pwError} />
          <Button type="submit" disabled={busy} className="w-full">{busy ? "Opening…" : "Open statement"}</Button>
        </form>
      </Modal>
      <ConfirmModal
        open={undoing !== null}
        onClose={() => setUndoing(null)}
        title="Undo this import?"
        message={<>Every transaction added by “{undoing?.name}” will be removed. Your other transactions stay put. If it changed the account’s opening balance, that goes back too. A balance you matched to a statement yourself stays as you set it.</>}
        confirmLabel="Undo import"
        danger
        onConfirm={() => undoing && undo(undoing.id)}
      />
    </>
  );
}
