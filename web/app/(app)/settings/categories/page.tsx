"use client";
import Link from "next/link";
import { useState } from "react";
import { api, type Category } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { checkForm } from "@/lib/validate";
import { Button, Card, Empty, ErrorNote, Field, Input, Modal, PageHeader, Segmented, Select } from "@/components/ui";
import { CardListSkeleton } from "@/components/skeletons";

type Editing = { id?: string; name: string; kind: "expense" | "income"; parentId: string; children: number };

export default function CategoriesPage() {
  const { data, error, loading, reload } = useApi<Category[]>("/categories");
  const [kind, setKind] = useState<"expense" | "income">("expense");
  const [editing, setEditing] = useState<Editing | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const list = (data ?? []).filter((c) => c.kind === kind);
  const parents = list.filter((c) => !c.parent_id);
  const childrenOf = (id: string) => list.filter((c) => c.parent_id === id);

  function openNew() {
    setFormError(null);
    setConfirmDelete(false);
    setEditing({ name: "", kind, parentId: "", children: 0 });
  }
  function openEdit(c: Category) {
    setFormError(null);
    setConfirmDelete(false);
    setEditing({ id: c.id, name: c.name, kind: c.kind, parentId: c.parent_id ?? "", children: childrenOf(c.id).length });
  }
  function close() {
    setEditing(null);
    setFormError(null);
    setConfirmDelete(false);
  }

  async function save(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setFormError(problem);
    if (problem || !editing) return;
    setBusy(true);
    try {
      if (editing.id) await api(`/categories/${editing.id}`, { method: "PATCH", body: { name: editing.name.trim(), ...(editing.children ? {} : { kind: editing.kind, parent_id: editing.parentId || null }) } });
      else await api("/categories", { method: "POST", body: { name: editing.name.trim(), kind: editing.kind, parent_id: editing.parentId || null } });
      close();
      reload();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : "Could not save the category");
    } finally {
      setBusy(false);
    }
  }

  async function remove() {
    if (!editing?.id) return;
    setBusy(true);
    try {
      await api(`/categories/${editing.id}`, { method: "DELETE" });
      close();
      reload();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : "Could not delete the category");
    } finally {
      setBusy(false);
    }
  }

  const row = (c: Category, nested: boolean) => (
    <li key={c.id}>
      <button
        type="button"
        onClick={() => openEdit(c)}
        aria-label={`Edit ${c.name}`}
        className={`flex min-h-12 w-full items-center justify-between gap-3 rounded-xl px-3 text-left hover:bg-surface-2 ${nested ? "pl-9 text-sm" : "font-medium"}`}
      >
        <span className="truncate">{nested && <span aria-hidden className="mr-2 text-muted">↳</span>}{c.name}</span>
        <span aria-hidden className="text-muted">›</span>
      </button>
    </li>
  );

  return (
    <>
      <Link href="/settings" className="mb-2 inline-flex min-h-11 items-center gap-1 rounded-lg text-sm text-muted hover:text-fg">
        <span aria-hidden>‹</span> Settings
      </Link>
      <PageHeader title="Categories" action={<Button onClick={openNew}>+ Category</Button>} />
      <div className="max-w-3xl space-y-3">
        <Segmented
          label="Category type"
          value={kind}
          onChange={setKind}
          options={[{ value: "expense", label: "Expense" }, { value: "income", label: "Income" }]}
        />
        <ErrorNote message={error} />
        {loading && !data && <CardListSkeleton rows={8} />}
        {data && parents.length === 0 && (
          <Card><Empty title={`No ${kind} categories yet`} hint="Add one to start grouping your transactions." /></Card>
        )}
        {parents.length > 0 && (
          <Card className="!px-2 !py-0">
            <ul className="divide-y divide-border">
              {parents.map((p) => (
                <li key={p.id} className="py-2">
                  <ul>
                    {row(p, false)}
                    {childrenOf(p.id).map((c) => row(c, true))}
                  </ul>
                </li>
              ))}
            </ul>
          </Card>
        )}
      </div>

      <Modal open={!!editing} locked={busy} onClose={close} title={editing?.id ? "Edit category" : `New ${kind} category`}>
        {editing && (
          <form onSubmit={save} noValidate className="space-y-4">
            <Field label="Name">
              <Input
                required
                data-autofocus
                maxLength={100}
                data-missing="Give the category a name first, for example “Coffee” or “Pet care”."
                value={editing.name}
                onChange={(e) => setEditing({ ...editing, name: e.target.value })}
                placeholder={kind === "expense" ? "Coffee, Pet care…" : "Freelance, Interest…"}
              />
            </Field>
            {editing.id && editing.children === 0 && (
              <Segmented label="Category type" value={editing.kind} onChange={(k) => setEditing({ ...editing, kind: k, parentId: "" })} options={[{ value: "expense", label: "Expense" }, { value: "income", label: "Income" }]} />
            )}
            {editing.children > 0 ? (
              <p className="text-xs text-muted">It has {editing.children} sub-categor{editing.children === 1 ? "y" : "ies"}. Move or delete {editing.children === 1 ? "it" : "them"} first to change its type, place this under another category, or delete it.</p>
            ) : (
              <Field label="Place it" hint="Sub-categories roll up into their parent in reports.">
                <Select value={editing.parentId} onChange={(e) => setEditing({ ...editing, parentId: e.target.value })}>
                  <option value="">Top level</option>
                  {(data ?? []).filter((p) => p.kind === editing.kind && !p.parent_id && p.id !== editing.id).map((p) => <option key={p.id} value={p.id}>Under {p.name}</option>)}
                </Select>
              </Field>
            )}
            <ErrorNote message={formError} />
            <Button type="submit" className="w-full" disabled={busy}>{editing.id ? "Save changes" : "Add category"}</Button>
            {editing.id && editing.children === 0 && !confirmDelete && (
              <Button type="button" variant="danger" className="w-full" disabled={busy} onClick={() => setConfirmDelete(true)}>Delete category</Button>
            )}
            {editing.id && confirmDelete && (
              <div role="alert" className="space-y-2 rounded-xl border border-expense/40 bg-expense/5 p-3 text-sm">
                <p>
                  Delete “{editing.name}”? Its transactions stay, but become uncategorized, and any budget for it is removed.
                </p>
                <div className="flex gap-2">
                  <Button type="button" variant="ghost" className="flex-1" disabled={busy} onClick={() => setConfirmDelete(false)}>Keep it</Button>
                  <Button type="button" variant="danger" className="flex-1" disabled={busy} onClick={remove}>Yes, delete</Button>
                </div>
              </div>
            )}
          </form>
        )}
      </Modal>
    </>
  );
}
