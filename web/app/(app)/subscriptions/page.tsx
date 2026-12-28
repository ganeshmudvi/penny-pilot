"use client";
import { useState } from "react";
import { api, type Subscription, type SubsResp } from "@/lib/api";
import { useAllLoaded, useApi } from "@/lib/hooks";
import { fmtDate, httpUrl, todayStr } from "@/lib/format";
import { useSession } from "@/components/session";
import { Button, Card, ConfirmModal, Empty, ErrorNote, Modal, Money, PageHeader, Select, Figure } from "@/components/ui";
import { RuleForm } from "@/components/rule-form";
import { SubscriptionEditForm } from "@/components/subscription-edit-form";
import { SubscriptionSuggestions, useSuggestions } from "@/components/subscription-suggestions";
import { StatsSkeleton } from "@/components/skeletons";

export default function SubscriptionsPage() {
  const { bump } = useSession();
  const subs = useApi<SubsResp>("/subscriptions");
  const { data, error } = subs;
  const suggestions = useSuggestions();
  const ready = useAllLoaded(subs, suggestions);
  const [adding, setAdding] = useState(false);
  const [sort, setSort] = useState<"renewal" | "cost">("renewal");
  const today = todayStr();

  const active = (data?.items ?? []).filter((s) => !s.cancelled_at && s.status !== "ended");
  const inactive = (data?.items ?? []).filter((s) => s.cancelled_at || s.status === "ended");
  const sorted = [...active].sort((a, b) => (sort === "cost" ? b.monthly_equivalent_minor - a.monthly_equivalent_minor : a.next_renewal_on.localeCompare(b.next_renewal_on)));

  const [editing, setEditing] = useState<Subscription | null>(null);
  const [cancelling, setCancelling] = useState<{ id: string; name: string } | null>(null);
  async function cancel(id: string) {
    await api(`/subscriptions/${id}/cancel`, { method: "POST", body: {} });
    bump();
  }

  return (
    <>
      <PageHeader title="Subscriptions" action={<Button onClick={() => setAdding(true)}>+ Subscription</Button>} />
      <ErrorNote message={error} />
      {!ready && <StatsSkeleton n={2} rows={4} />}
      {ready && <SubscriptionSuggestions source={suggestions} />}
      {ready && data && (
        <>
          <div className="mb-4 grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Card><p className="text-sm text-muted">Per month</p><Figure><Money minor={data.monthly_total_minor} /></Figure></Card>
            <Card><p className="text-sm text-muted">Per year</p><Figure><Money minor={data.yearly_total_minor} /></Figure></Card>
          </div>
          {active.length === 0 ? (
            <Card><Empty title="No subscriptions yet" hint="Track streaming, software, memberships and more. You'll get a reminder before each renewal." action={<Button variant="soft" onClick={() => setAdding(true)}>Add your first</Button>} /></Card>
          ) : (
            <Card>
              <div className="mb-3 flex items-center justify-between">
                <h2 className="text-sm font-semibold text-muted">Active ({active.length})</h2>
                <div className="w-40"><Select aria-label="Sort by" value={sort} onChange={(e) => setSort(e.target.value as typeof sort)}><option value="renewal">Next renewal</option><option value="cost">Highest cost</option></Select></div>
              </div>
              <ul className="divide-y divide-border">
                {sorted.map((s) => {
                  const trialSoon = s.trial_ends_on && s.trial_ends_on >= today;
                  return (
                    <li key={s.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-3">
                      <div className="min-w-0 flex-1 basis-56">
                        <p className="truncate font-medium">{s.service_name}
                          {s.status === "paused" && <span className="ml-2 rounded-full bg-surface-2 px-2 py-0.5 text-xs text-muted">paused</span>}
                          {s.last_change_new_minor != null && s.last_change_old_minor != null && s.last_change_new_minor > s.last_change_old_minor && <span className="ml-2 rounded-full bg-expense/10 px-2 py-0.5 text-xs text-expense" title={s.last_change_on ? `Changed ${fmtDate(s.last_change_on)}` : undefined}>price up {Math.round(((s.last_change_new_minor - s.last_change_old_minor) / s.last_change_old_minor) * 100)}%</span>}
                          {s.last_change_new_minor != null && s.last_change_old_minor != null && s.last_change_new_minor < s.last_change_old_minor && <span className="ml-2 rounded-full bg-income/10 px-2 py-0.5 text-xs text-income">price down</span>}
                          {trialSoon && <span className="ml-2 rounded-full bg-warn/15 px-2 py-0.5 text-xs text-warn">trial ends {fmtDate(s.trial_ends_on!)}</span>}
                        </p>
                        <p className="text-xs text-muted">
                          {s.billing_cycle} · renews {fmtDate(s.next_renewal_on, { month: "short", day: "numeric", year: "numeric" })} · {s.account_name}
                          {s.cancel_url && (httpUrl(s.cancel_url)
                            ? <> · <a className="text-brand underline" href={httpUrl(s.cancel_url)!} target="_blank" rel="noopener noreferrer">cancel link</a></>
                            : <> · cancel at {s.cancel_url}</>)}
                        </p>
                      </div>
                      <div className="text-right">
                        <Money minor={s.amount_minor} currency={s.currency} className="font-semibold" />
                        {s.billing_cycle !== "monthly" && <p className="text-xs text-muted"><Money minor={s.monthly_equivalent_minor} currency={s.currency} />/mo</p>}
                      </div>
                      <Button variant="soft" onClick={() => setEditing(s)}>Edit</Button>
                      <Button variant="ghost" onClick={() => setCancelling({ id: s.id, name: s.service_name })}>Cancel</Button>
                    </li>
                  );
                })}
              </ul>
            </Card>
          )}
          {inactive.length > 0 && (
            <Card className="mt-4">
              <div className="mb-2 flex flex-wrap items-baseline justify-between gap-2">
                <h2 className="text-sm font-semibold text-muted">Cancelled / ended</h2>
                {data.saved_yearly_total_minor > 0 && <p className="text-sm font-medium text-income">Saving <Money minor={data.saved_yearly_total_minor} /> a year</p>}
              </div>
              <ul className="divide-y divide-border text-sm">
                {inactive.map((s) => (
                  <li key={s.id} className="flex justify-between py-2 text-muted"><span>{s.service_name}</span><span>Saves <Money minor={s.yearly_equivalent_minor} currency={s.currency} />/yr</span></li>
                ))}
              </ul>
            </Card>
          )}
        </>
      )}
      <Modal open={editing !== null} onClose={() => setEditing(null)} title="Edit subscription">
        {editing && <SubscriptionEditForm key={editing.id} sub={editing} onSaved={() => { setEditing(null); bump(); }} />}
      </Modal>
      <ConfirmModal
        open={cancelling !== null}
        onClose={() => setCancelling(null)}
        title="Mark as cancelled?"
        message={<>{cancelling?.name} will be marked cancelled. Its recurring charges stop and your history is kept.</>}
        confirmLabel="Mark cancelled"
        danger
        onConfirm={() => cancelling && cancel(cancelling.id)}
      />
      <Modal open={adding} onClose={() => setAdding(false)} title="New subscription">
        <RuleForm subscription onSaved={() => { setAdding(false); bump(); }} />
      </Modal>
    </>
  );
}
