"use client";
import { useState } from "react";
import { api } from "@/lib/api";
import { useApi, useDebounced, useMore } from "@/lib/hooks";
import { checkForm } from "@/lib/validate";
import { Button, Card, ErrorNote, Field, Input, Modal, MoreButton, PageHeader, Empty } from "@/components/ui";
import { CardListSkeleton } from "@/components/skeletons";

interface U {
  id: string; email: string; display_name: string; is_admin: boolean; disabled: boolean; email_verified: boolean;
  totp_enabled: boolean; has_password: boolean; must_change_password: boolean; created_at: string;
  last_login_at: string | null; providers: string[]; transactions: number;
}

const when = (iso: string | null) => (iso ? new Date(iso).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" }) : "Never");

function Badge({ children, tone = "muted" }: { children: React.ReactNode; tone?: "muted" | "brand" | "bad" }) {
  const c = tone === "brand" ? "bg-brand/10 text-brand" : tone === "bad" ? "bg-expense/10 text-expense" : "bg-surface-2 text-muted";
  return <span className={`rounded-full px-2 py-0.5 text-xs font-medium ${c}`}>{children}</span>;
}

const PAGE = 50;

export default function People() {
  const [q, setQ] = useState("");
  const search = useDebounced(q.trim());
  const path = `/admin/users?limit=${PAGE}${search ? `&q=${encodeURIComponent(search)}` : ""}`;
  const list = useApi<{ total: number; items: U[] }>(path);
  const people = useMore(list.data?.items ?? null, PAGE, async (shown) => (await api<{ items: U[] }>(`${path}&offset=${shown.length}`)).items);
  const [sel, setSel] = useState<U | null>(null);
  const [adding, setAdding] = useState(false);
  const [secret, setSecret] = useState<{ who: string; pw: string } | null>(null);

  return (
    <>
      <PageHeader title="People" action={<Button onClick={() => setAdding(true)}>Add person</Button>} />
      <Input type="search" aria-label="Search people" placeholder="Search by name or email" value={q} onChange={(e) => setQ(e.target.value)} className="mb-3" />
      {list.error && <ErrorNote message={list.error} />}
      {!list.data ? <CardListSkeleton rows={5} /> : (
        <Card className="!px-2 !py-0">
          {people.items.length === 0 ? <Empty title="No one matches that" hint="Try part of a name or an email address." /> : (
            <ul className="divide-y divide-border">
              {people.items.map((u) => (
                <li key={u.id} className="py-2">
                  <button className="flex min-h-14 w-full items-center justify-between gap-3 rounded-xl px-3 py-2.5 text-left hover:bg-surface-2" onClick={() => setSel(u)}>
                    <span className="min-w-0">
                      <span className="block truncate font-medium">{u.display_name}</span>
                      <span className="block truncate text-sm text-muted">{u.email}</span>
                    </span>
                    <span className="flex shrink-0 flex-wrap justify-end gap-1">
                      {u.is_admin && <Badge tone="brand">Admin</Badge>}
                      {u.disabled && <Badge tone="bad">Off</Badge>}
                      {u.totp_enabled && <Badge>2FA</Badge>}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}
          <MoreButton list={people} />
          <p className="px-3 py-2 text-xs text-muted">{list.data.total} {list.data.total === 1 ? "person" : "people"}</p>
        </Card>
      )}

      <Detail u={sel} onClose={() => setSel(null)} onChanged={(u) => { setSel(u); list.reload(); }} onGone={() => { setSel(null); list.reload(); }} onSecret={(who, pw) => setSecret({ who, pw })} />
      <AddPerson open={adding} onClose={() => setAdding(false)} onCreated={(who, pw) => { setAdding(false); list.reload(); setSecret({ who, pw }); }} />
      <Modal open={secret !== null} locked onClose={() => setSecret(null)} title="Temporary password">
        <div className="space-y-3 text-sm">
          <p className="text-muted">Give this to {secret?.who}. It’s shown only now, and they must choose their own at first sign-in.</p>
          <code className="block select-all rounded-xl bg-surface-2 px-3 py-3 text-center text-lg tracking-wide">{secret?.pw}</code>
          <div className="flex gap-2">
            <Button variant="soft" onClick={() => navigator.clipboard?.writeText(secret?.pw ?? "").catch(() => {})}>Copy</Button>
            <Button onClick={() => setSecret(null)}>Done</Button>
          </div>
        </div>
      </Modal>
    </>
  );
}

function AddPerson({ open, onClose, onCreated }: { open: boolean; onClose: () => void; onCreated: (who: string, pw: string) => void }) {
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [admin, setAdmin] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    setBusy(true);
    try {
      const r = await api<{ user: U; temporary_password: string }>("/admin/users", { method: "POST", body: { email, display_name: name, is_admin: admin } });
      setEmail(""); setName(""); setAdmin(false);
      onCreated(r.user.display_name, r.temporary_password);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not create the account");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal open={open} onClose={onClose} title="Add a person">
      <form onSubmit={submit} noValidate className="space-y-3">
        <Field label="Name"><Input required data-missing="Enter their name so the account has something to call them." value={name} onChange={(e) => setName(e.target.value)} autoComplete="off" /></Field>
        <Field label="Email"><Input type="email" required data-missing="Enter the email address they’ll sign in with." data-mismatch="That doesn’t look like an email address. Check for a typo before the @ or in the domain." value={email} onChange={(e) => setEmail(e.target.value)} autoComplete="off" /></Field>
        <label className="flex items-center gap-3 text-sm"><input type="checkbox" className="size-5" checked={admin} onChange={(e) => setAdmin(e.target.checked)} />Make them an administrator</label>
        <ErrorNote message={error} />
        <Button type="submit" disabled={busy} className="w-full">{busy ? "Creating…" : "Create account"}</Button>
      </form>
    </Modal>
  );
}

function Detail({ u, onClose, onChanged, onGone, onSecret }: { u: U | null; onClose: () => void; onChanged: (u: U) => void; onGone: () => void; onSecret: (who: string, pw: string) => void }) {
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<string | null>(null);

  async function act(fn: () => Promise<void>) {
    setError(null); setNote(null); setBusy(true);
    try { await fn(); } catch (e) { setError(e instanceof Error ? e.message : "That didn’t work"); } finally { setBusy(false); }
  }
  if (!u) return <Modal open={false} onClose={onClose} title="">{null}</Modal>;
  const patch = (body: object) => act(async () => onChanged(await api<U>(`/admin/users/${u.id}`, { method: "PATCH", body })));

  return (
    <Modal open onClose={() => { setConfirm(null); setError(null); setNote(null); onClose(); }} title={u.display_name}>
      <div className="space-y-4 text-sm">
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
          <dt className="text-muted">Email</dt><dd className="break-all">{u.email}{u.email_verified ? "" : " (not confirmed)"}</dd>
          <dt className="text-muted">Joined</dt><dd>{when(u.created_at)}</dd>
          <dt className="text-muted">Last sign-in</dt><dd>{when(u.last_login_at)}</dd>
          <dt className="text-muted">Sign-in</dt><dd>{[u.has_password ? "Password" : null, ...u.providers].filter(Boolean).join(", ") || "None"}</dd>
          <dt className="text-muted">Two-factor</dt><dd>{u.totp_enabled ? "On" : "Off"}</dd>
          <dt className="text-muted">Transactions</dt><dd>{u.transactions.toLocaleString()}</dd>
        </dl>
        <ErrorNote message={error} />
        {note && <p className="text-muted">{note}</p>}
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <Button variant="soft" disabled={busy} onClick={() => patch({ is_admin: !u.is_admin })}>{u.is_admin ? "Remove admin" : "Make admin"}</Button>
          <Button variant="soft" disabled={busy} onClick={() => patch({ disabled: !u.disabled })}>{u.disabled ? "Turn account on" : "Turn account off"}</Button>
          {u.has_password && <Button variant="soft" disabled={busy} onClick={() => act(async () => { const r = await api<{ temporary_password: string }>(`/admin/users/${u.id}/reset-password`, { method: "POST", body: {} }); onSecret(u.display_name, r.temporary_password); })}>Reset password</Button>}
          {u.totp_enabled && <Button variant="soft" disabled={busy} onClick={() => act(async () => { onChanged(await api<U>(`/admin/users/${u.id}/reset-2fa`, { method: "POST", body: {} })); setNote("Two-factor is off for them now."); })}>Reset two-factor</Button>}
          <Button variant="soft" disabled={busy} onClick={() => act(async () => { await api(`/admin/users/${u.id}/sign-out`, { method: "POST", body: {} }); setNote("Signed out of every device."); })}>Sign out everywhere</Button>
        </div>
        {confirm === null ? (
          <Button variant="danger" className="w-full" onClick={() => setConfirm("")}>Delete person…</Button>
        ) : (
          <div className="space-y-2 rounded-xl border border-expense/30 p-3">
            <p className="text-muted">This erases all their data for good. Type <strong>{u.email}</strong> to confirm.</p>
            <Input value={confirm} onChange={(e) => setConfirm(e.target.value)} aria-label="Type their email to confirm" autoComplete="off" />
            <Button variant="danger" className="w-full" disabled={busy || confirm.trim().toLowerCase() !== u.email} onClick={() => act(async () => { await api(`/admin/users/${u.id}`, { method: "DELETE", body: { confirm_email: confirm } }); setConfirm(null); onGone(); })}>Delete everything</Button>
          </div>
        )}
      </div>
    </Modal>
  );
}
