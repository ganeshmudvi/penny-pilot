"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, type TagUse } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { txnsHref } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { Button, Card, ConfirmModal, Empty, ErrorNote, Field, Input, Modal, PageHeader, rowLinkCls } from "@/components/ui";
import { CardListSkeleton } from "@/components/skeletons";

export default function TagsPage() {
  const { bump } = useSession();
  const { data, error, loading } = useApi<TagUse[]>("/tags/usage");
  const [editing, setEditing] = useState<TagUse | null>(null);
  const [deleting, setDeleting] = useState<TagUse | null>(null);
  const [name, setName] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const wanted = name.trim().replace(/^#/, "").toLowerCase();
  const other = editing && data?.find((t) => t.id !== editing.id && t.name === wanted);

  async function save(e: React.FormEvent) {
    const p = checkForm(e as React.FormEvent<HTMLFormElement>);
    setProblem(p);
    if (p || !editing) return;
    setBusy(true);
    try {
      await api(`/tags/${editing.id}`, { method: "PATCH", body: { name } });
      setEditing(null);
      bump();
    } catch (err) {
      setProblem(errMsg(err, "Couldn’t rename that tag. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <Link href="/settings" className="mb-2 inline-flex min-h-11 items-center gap-1 rounded-lg text-sm text-muted hover:text-fg"><span aria-hidden>‹</span> Settings</Link>
      <PageHeader title="Tags" />
      <div className="max-w-3xl space-y-3">
        <p className="text-sm text-muted">Tags group transactions across categories, for example a trip or a repair. Add them when you add or edit a transaction.</p>
        <ErrorNote message={error} />
        {loading && !data && <CardListSkeleton rows={5} />}
        {data?.length === 0 && <Card><Empty title="No tags yet" hint="Type a tag in a transaction, for example trip, and it appears here." /></Card>}
        {!!data?.length && (
          <Card className="!py-1">
            <ul className="divide-y divide-border">
              {data.map((t) => (
                <li key={t.id} className="flex flex-wrap items-center gap-x-2 py-2">
                  <span className="min-w-0 flex-1 basis-32 truncate font-medium">#{t.name}</span>
                  {t.count > 0 ? <Link href={txnsHref({ tag: t.name })} aria-label={`Transactions with the tag ${t.name}`} className={rowLinkCls}>{t.count === 1 ? "1 transaction" : `${t.count} transactions`}</Link> : <span className="px-4 text-sm text-muted">Not used</span>}
                  <Button variant="ghost" aria-label={`Rename ${t.name}`} onClick={() => { setProblem(null); setName(t.name); setEditing(t); }}>Rename</Button>
                  <Button variant="ghost" aria-label={`Delete ${t.name}`} onClick={() => setDeleting(t)}>Delete</Button>
                </li>
              ))}
            </ul>
          </Card>
        )}
      </div>
      <Modal open={!!editing} locked={busy} onClose={() => setEditing(null)} title="Rename tag">
        <form onSubmit={save} noValidate className="space-y-4">
          <Field label="Name"><Input required data-autofocus maxLength={50} autoCapitalize="none" data-missing="Type a name for the tag, for example trip." value={name} onChange={(e) => setName(e.target.value)} /></Field>
          {other && <p role="status" className="rounded-xl bg-surface-2 px-3 py-2 text-sm">You already have #{other.name}. The two become one tag.</p>}
          <ErrorNote message={problem} />
          <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : other ? "Combine the tags" : "Save"}</Button>
        </form>
      </Modal>
      <ConfirmModal
        open={!!deleting}
        onClose={() => setDeleting(null)}
        title="Delete this tag?"
        message={<>#{deleting?.name} is removed from {deleting?.count === 1 ? "1 transaction" : `${deleting?.count} transactions`}. The transactions stay.</>}
        confirmLabel="Delete tag"
        danger
        onConfirm={async () => { if (deleting) { await api(`/tags/${deleting.id}`, { method: "DELETE" }); bump(); } }}
      />
    </>
  );
}
