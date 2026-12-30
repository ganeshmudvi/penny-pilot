"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, type Category, type Envelope, type EnvelopeOverview } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { parseAmount, txnsHref } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { AmountInput, Button, Card, ConfirmModal, Empty, ErrorNote, Field, Input, Modal, Money, PageHeader, Progress, rowLinkCls, Select, Figure } from "@/components/ui";
import { CardGridSkeleton } from "@/components/skeletons";

function EnvelopeForm({ envelope, onSaved }: { envelope?: Envelope; onSaved: () => void }) {
  const { data: cats } = useApi<Category[]>("/categories");
  const [name, setName] = useState(envelope?.name ?? "");
  const [cat, setCat] = useState(envelope?.category_id ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    setBusy(true);
    try {
      await api(envelope ? `/envelopes/${envelope.id}` : "/envelopes", { method: envelope ? "PATCH" : "POST", body: { name, category_id: cat || null } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save that. Try again."));
      setBusy(false);
    }
  }
  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      <Field label="Envelope name"><Input required data-missing="Name the envelope, like “Groceries” or “Eating out”." maxLength={60} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      <Field label="Spending that draws it down" hint="Expenses in this category (and its sub-categories) come out of the envelope.">
        <Select value={cat} onChange={(e) => setCat(e.target.value)}>
          <option value="">None, I’ll just track what I put in</option>
          {(cats ?? []).filter((c) => c.kind === "expense").map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
        </Select>
      </Field>
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">{envelope ? "Save changes" : "Create envelope"}</Button>
    </form>
  );
}

function MoveForm({ env, all, currency, onSaved }: { env: Envelope; all: Envelope[]; currency: string; onSaved: () => void }) {
  const [amount, setAmount] = useState("");
  const [mode, setMode] = useState<"in" | "out" | "move">("in");
  const [to, setTo] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const others = all.filter((e) => e.id !== env.id && !e.archived);
  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, currency);
    if (minor === null || minor <= 0) return setError("Enter an amount above zero. Use digits and one decimal point.");
    if (mode === "move" && !to) return setError("Pick the envelope that should receive the money.");
    setBusy(true);
    try {
      if (mode === "move") await api("/envelopes/transfer", { method: "POST", body: { from: env.id, to, amount_minor: minor } });
      else await api(`/envelopes/${env.id}/allocate`, { method: "POST", body: { amount_minor: mode === "out" ? -minor : minor } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save that. Try again."));
      setBusy(false);
    }
  }
  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      <div className="flex flex-wrap gap-2">
        <Button type="button" variant={mode === "in" ? "soft" : "ghost"} onClick={() => setMode("in")}>Add money</Button>
        <Button type="button" variant={mode === "out" ? "soft" : "ghost"} onClick={() => setMode("out")}>Take back</Button>
        {others.length > 0 && <Button type="button" variant={mode === "move" ? "soft" : "ghost"} onClick={() => setMode("move")}>Move to…</Button>}
      </div>
      {mode === "move" && <Field label="To envelope"><Select value={to} onChange={(e) => setTo(e.target.value)}><option value="">Choose…</option>{others.map((o) => <option key={o.id} value={o.id}>{o.name}</option>)}</Select></Field>}
      <Field label={`Amount (${currency})`}><AmountInput currency={currency} required data-missing="How much are you moving?" value={amount} onChange={(e) => setAmount(e.target.value)} placeholder="0.00" /></Field>
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">Save</Button>
    </form>
  );
}

export default function EnvelopesPage() {
  const { bump, notify } = useSession();
  const { data, error, loading, optimistic } = useApi<EnvelopeOverview>("/envelopes");
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<Envelope | null>(null);
  const [moving, setMoving] = useState<Envelope | null>(null);
  const [deleting, setDeleting] = useState<Envelope | null>(null);
  const refresh = () => bump();
  async function archive(e: Envelope) {
    try {
      await optimistic((d) => ({ ...d, envelopes: d.envelopes.map((x) => (x.id === e.id ? { ...x, archived: !e.archived } : x)) }), () => api(`/envelopes/${e.id}`, { method: "PATCH", body: { archived: !e.archived } }));
    } catch (err) {
      notify(errMsg(err, `Couldn’t ${e.archived ? "restore" : "archive"} that envelope. Try again.`));
    }
  }
  async function remove(e: Envelope) {
    await api(`/envelopes/${e.id}`, { method: "DELETE" });
    refresh();
  }
  const cur = data?.currency ?? "";
  const active = (data?.envelopes ?? []).filter((e) => !e.archived);
  const archived = (data?.envelopes ?? []).filter((e) => e.archived);
  return (
    <>
      <PageHeader title="Envelopes" action={<Button onClick={() => setAdding(true)}>+ Envelope</Button>} />
      <ErrorNote message={error} />
      {loading && !data && <CardGridSkeleton n={2} tall lead />}
      {data && (
        <>
          <Card className="mb-4">
            <p className="text-sm text-muted">Left to assign from this month’s income</p>
            <Figure className={data.to_assign_minor < 0 ? "text-expense" : ""}><Money minor={data.to_assign_minor} currency={cur} /></Figure>
            <p className="mt-1 text-xs text-muted">Income this month <Money minor={data.income_this_month_minor} currency={cur} /> · moved into envelopes <Money minor={data.assigned_this_month_minor} currency={cur} />. Give every bit of it a job, then spend from the envelope.</p>
          </Card>
          {active.length === 0 && <Card><Empty title={archived.length > 0 ? "No envelopes in use" : "No envelopes yet"} hint="Create one per purpose, like Groceries or Rent, and move income into it." action={<Button variant="soft" onClick={() => setAdding(true)}>Create an envelope</Button>} /></Card>}
          <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
            {active.map((e) => (
              <Card key={e.id}>
                <h2 className="truncate font-semibold">{e.name}</h2>
                <p className="text-xs text-muted">{e.category_name ? `Spending in ${e.category_name} draws it down` : "Manual envelope"}</p>
                <p className={`mt-3 text-2xl font-semibold ${e.remaining_minor < 0 ? "text-expense" : ""}`}><Money minor={e.remaining_minor} currency={cur} /> <span className="text-sm font-normal text-muted">left</span></p>
                <div className="mt-2"><Progress value={Math.max(e.spent_minor, 0)} max={Math.max(e.allocated_minor, 1)} label={`${e.name} spent`} /></div>
                <p className="mt-2 text-xs text-muted">Put in <Money minor={e.allocated_minor} currency={cur} /> · spent <Money minor={e.spent_minor} currency={cur} /></p>
                {e.remaining_minor < 0 && <p className="mt-1 text-sm text-expense">Overspent. Move money in{active.length > 1 ? " from this month’s income or another envelope" : " from this month’s income"} to cover it.</p>}
                <div className="mt-3 flex flex-wrap gap-1 max-sm:[&>button]:flex-auto max-sm:[&>button]:px-2.5">
                  <Button variant="soft" onClick={() => setMoving(e)}>Move money</Button>
                  {e.category_id && <Link href={txnsHref({ kind: "expense", category_id: e.category_id, from: e.since })} aria-label={`Transactions in ${e.name}`} className={rowLinkCls}>Transactions</Link>}
                  <Button variant="ghost" onClick={() => setEditing(e)}>Edit</Button>
                  <Button variant="ghost" onClick={() => archive(e)}>Archive</Button>
                  <Button variant="ghost" onClick={() => setDeleting(e)}>Delete</Button>
                </div>
              </Card>
            ))}
          </div>
          {archived.length > 0 && (
            <Card className="mt-4">
              <h2 className="mb-2 text-sm font-semibold text-muted">Archived</h2>
              <ul className="divide-y divide-border text-sm">{archived.map((e) => <li key={e.id} className="flex items-center justify-between py-2"><span>{e.name}</span><Button variant="ghost" onClick={() => archive(e)}>Restore</Button></li>)}</ul>
            </Card>
          )}
        </>
      )}
      <ConfirmModal
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title="Delete this envelope?"
        message={<>“{deleting?.name}” and its history will be removed. This can’t be undone.</>}
        confirmLabel="Delete envelope"
        danger
        onConfirm={() => deleting && remove(deleting)}
      />
      <Modal open={adding} onClose={() => setAdding(false)} title="New envelope"><EnvelopeForm onSaved={() => { setAdding(false); refresh(); }} /></Modal>
      <Modal open={editing !== null} onClose={() => setEditing(null)} title="Edit envelope">
        {editing && <EnvelopeForm key={editing.id} envelope={editing} onSaved={() => { setEditing(null); refresh(); }} />}
      </Modal>
      <Modal open={moving !== null} onClose={() => setMoving(null)} title={moving ? `Move money: ${moving.name}` : ""}>
        {moving && data && <MoveForm env={moving} all={data.envelopes} currency={cur} onSaved={() => { setMoving(null); refresh(); }} />}
      </Modal>
    </>
  );
}
