"use client";
import Link from "next/link";
import { useState } from "react";
import { api, errMsg, type Category, type CategoryRule } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { categoryOptions } from "@/components/txn-form";
import { Button, Card, Empty, ErrorNote, Field, Input, Modal, PageHeader, Select } from "@/components/ui";
import { CardListSkeleton } from "@/components/skeletons";

type Editing = { id?: string; pattern: string; category: string };

export default function ImportRulesPage() {
  const { bump, notify } = useSession();
  const { data, error, loading } = useApi<CategoryRule[]>("/category-rules");
  const categories = useApi<Category[]>("/categories");
  const [editing, setEditing] = useState<Editing | null>(null);
  const [find, setFind] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const word = find.trim().toLowerCase();
  const shown = (data ?? []).filter((r) => !word || r.pattern.includes(word) || r.category_name.toLowerCase().includes(word));

  async function run(work: () => Promise<unknown>, failed: string) {
    setBusy(true);
    try {
      await work();
      setEditing(null);
      bump();
    } catch (err) {
      setProblem(errMsg(err, failed));
    } finally {
      setBusy(false);
    }
  }
  function save(e: React.FormEvent) {
    const p = checkForm(e as React.FormEvent<HTMLFormElement>);
    setProblem(p);
    if (p || !editing) return;
    const body = { pattern: editing.pattern, category_id: editing.category };
    return run(() => (editing.id ? api(`/category-rules/${editing.id}`, { method: "PATCH", body }) : api("/category-rules", { method: "POST", body })), "Couldn’t save that rule. Try again.");
  }
  const remove = (r: { id?: string; pattern: string }) => run(async () => { await api(`/category-rules/${r.id}`, { method: "DELETE" }); notify(`The rule for “${r.pattern}” is gone. Transactions keep their category.`, { label: "OK", run: () => {} }); }, "Couldn’t delete that rule. Try again.");
  const open = (r: Editing) => { setProblem(null); setEditing(r); };
  const group = (kind: "expense" | "income") => categoryOptions(categories.data ?? [], kind).flatMap(({ parent, children }) => [
    <option key={parent.id} value={parent.id}>{parent.name}</option>,
    ...children.map((c) => <option key={c.id} value={c.id}>{parent.name} › {c.name}</option>),
  ]);

  return (
    <>
      <Link href="/settings" className="mb-2 inline-flex min-h-11 items-center gap-1 rounded-lg text-sm text-muted hover:text-fg"><span aria-hidden>‹</span> Settings</Link>
      <PageHeader title="Import rules" action={<Button onClick={() => open({ pattern: "", category: "" })}>+ Rule</Button>} />
      <div className="max-w-3xl space-y-3">
        <p className="text-sm text-muted">When you import a statement, a row that contains these words gets this category. The app adds a rule when you select rows in an import and choose “Apply and remember”. It also learns from your past transactions, without a rule. A change here applies to later imports.</p>
        <ErrorNote message={error} />
        {loading && !data && <CardListSkeleton rows={6} />}
        {data?.length === 0 && <Card><Empty title="No rules yet" hint="Add a rule for a payee that the app gets wrong. For other payees, it uses the category from your past transactions." action={<Button variant="soft" onClick={() => open({ pattern: "", category: "" })}>Add a rule</Button>} /></Card>}
        {(data?.length ?? 0) > 8 && <Input aria-label="Find a rule" placeholder="Find a rule" value={find} onChange={(e) => setFind(e.target.value)} />}
        {!!data?.length && shown.length === 0 && <p className="py-4 text-center text-sm text-muted">No rule matches “{find.trim()}”.</p>}
        {shown.length > 0 && (
          <Card className="!px-2 !py-1">
            <ul className="divide-y divide-border">
              {shown.map((r) => (
                <li key={r.id} className="py-1">
                  <button type="button" aria-label={`Edit the rule for ${r.pattern}`} onClick={() => open({ id: r.id, pattern: r.pattern, category: r.category_id })} className="flex min-h-12 w-full items-center justify-between gap-3 rounded-xl px-3 py-2 text-left hover:bg-surface-2">
                    <span className="min-w-0"><span className="block truncate font-medium">{r.pattern}</span><span className="block truncate text-sm text-muted">{r.category_name}{r.kind === "income" ? " (income)" : ""}</span></span>
                    <span aria-hidden className="text-muted">›</span>
                  </button>
                </li>
              ))}
            </ul>
          </Card>
        )}
      </div>
      <Modal open={!!editing} locked={busy} onClose={() => setEditing(null)} title={editing?.id ? "Edit rule" : "New rule"}>
        {editing && (
          <form onSubmit={save} noValidate className="space-y-4">
            <Field label="When the statement contains" hint="Capital letters don’t matter. A short word matches more rows."><Input required minLength={3} maxLength={200} data-autofocus autoCapitalize="none" data-missing="Type the words the bank prints for this payee, for example swiggy." value={editing.pattern} onChange={(e) => setEditing({ ...editing, pattern: e.target.value })} placeholder="swiggy" /></Field>
            <Field label="Give it the category">
              <Select required data-missing="Choose a category." value={editing.category} onChange={(e) => setEditing({ ...editing, category: e.target.value })}>
                <option value="">Choose a category</option>
                <optgroup label="Expense">{group("expense")}</optgroup>
                <optgroup label="Income">{group("income")}</optgroup>
              </Select>
            </Field>
            <ErrorNote message={problem} />
            <Button type="submit" className="w-full" disabled={busy}>{busy ? "Saving…" : editing.id ? "Save changes" : "Add rule"}</Button>
            {editing.id && <Button type="button" variant="danger" className="w-full" disabled={busy} onClick={() => remove(editing)}>Delete rule</Button>}
          </form>
        )}
      </Modal>
    </>
  );
}
