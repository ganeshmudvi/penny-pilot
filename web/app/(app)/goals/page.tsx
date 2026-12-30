"use client";
import { useState } from "react";
import { api, errMsg, inUse, type Account, type Contribution, type Goal } from "@/lib/api";
import { useApi } from "@/lib/hooks";
import { fmtDate, formatMoney, minorToInput, parseAmount, todayStr } from "@/lib/format";
import { checkForm } from "@/lib/validate";
import { useSession } from "@/components/session";
import { DateField } from "@/components/date-field";
import { AmountInput, Button, Card, ConfirmModal, Empty, ErrorNote, Field, Input, Modal, Money, PageHeader, Progress, Select } from "@/components/ui";
import { CardGridSkeleton } from "@/components/skeletons";

const STATUS: Record<Goal["status"], { text: string; cls: string }> = {
  reached: { text: "Reached", cls: "bg-income/15 text-income" },
  on_track: { text: "On track", cls: "bg-income/15 text-income" },
  behind: { text: "Behind pace", cls: "bg-warn/15 text-warn" },
  overdue: { text: "Past target date", cls: "bg-expense/15 text-expense" },
  in_progress: { text: "In progress", cls: "bg-surface-2 text-muted" },
};

function GoalForm({ goal, onSaved }: { goal?: Goal; onSaved: () => void }) {
  const { profile } = useSession();
  const { data: accounts } = useApi<Account[]>("/accounts");
  const [name, setName] = useState(goal?.name ?? "");
  const [target, setTarget] = useState(goal ? minorToInput(goal.target_minor, goal.currency) : "");
  const [date, setDate] = useState(goal?.target_date ?? "");
  const [accountId, setAccountId] = useState(goal?.account_id ?? "");
  const [sinking, setSinking] = useState(goal?.kind === "sinking");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const acct = accounts?.find((a) => a.id === accountId);
  const currency = (sinking ? undefined : acct?.currency) ?? goal?.currency ?? profile.base_currency;

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(target, currency);
    if (minor === null || minor <= 0) return setError("A goal needs a target above zero. Enter the total you’d like to reach.");
    if (sinking && !date) return setError("A sinking fund needs a due date, so we can work out what to set aside each month.");
    if (date && date !== goal?.target_date && date <= todayStr()) return setError("The target date should be in the future. Pick a day you can still plan towards.");
    setBusy(true);
    try {
      const body = { name, target_minor: minor, target_date: date || null, account_id: sinking ? null : accountId || null, kind: sinking ? "sinking" : "goal" };
      if (goal) await api(`/goals/${goal.id}`, { method: "PATCH", body });
      else await api("/goals", { method: "POST", body: { ...body, currency } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save that. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      <div className="flex gap-2" role="group" aria-label="Kind of goal">
        <Button type="button" variant={sinking ? "ghost" : "soft"} onClick={() => setSinking(false)}>Savings goal</Button>
        <Button type="button" variant={sinking ? "soft" : "ghost"} onClick={() => setSinking(true)}>Sinking fund</Button>
      </div>
      {sinking && <p className="text-sm text-muted">For a bill that arrives now and then, like insurance or a service. Each month you set a little aside so the money is there on the due date.</p>}
      <Field label={sinking ? "What is it for?" : "What are you saving for?"}><Input required data-missing="Name your goal, for example “Japan trip” or “Emergency fund”." maxLength={80} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      <Field label={`Target (${currency})`}><AmountInput currency={currency} required data-missing="How much do you want to reach? A rough number is fine." value={target} onChange={(e) => setTarget(e.target.value)} placeholder="0.00" /></Field>
      <Field label={sinking ? "Due date" : "Target date (optional)"} hint="With a date, you’ll see how much to set aside each month."><DateField value={date} onChange={setDate} /></Field>
      {!sinking && <Field label="Track an account (optional)" hint={accountId ? "Progress follows this account’s balance. Move money into it to make progress." : "Leave empty to add contributions by hand."}>
        <Select value={accountId} onChange={(e) => setAccountId(e.target.value)}>
          <option value="">No, I’ll add contributions myself</option>
          {(accounts ?? []).filter((a) => a.id === goal?.account_id || (inUse(a) && a.type !== "credit_card" && a.type !== "loan")).map((a) => <option key={a.id} value={a.id}>{a.name} ({a.currency})</option>)}
        </Select>
      </Field>}
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">{goal ? "Save changes" : sinking ? "Create sinking fund" : "Create goal"}</Button>
    </form>
  );
}

/** What was added and taken out so far, so that a mistake can be removed. */
function Contributions({ goal }: { goal: Goal }) {
  const { bump } = useSession();
  const { data } = useApi<Contribution[]>(`/goals/${goal.id}/contributions`);
  const [error, setError] = useState<string | null>(null);
  const [asking, setAsking] = useState<string | null>(null);
  if (!data || data.length === 0) return null;
  async function remove(c: Contribution) {
    try {
      await api(`/goals/${goal.id}/contributions/${c.id}`, { method: "DELETE" });
      setError(null);
      bump();
    } catch (e) {
      setError(errMsg(e, "Couldn’t remove that. Try again."));
    }
  }
  return (
    <div className="border-t border-border pt-3">
      <h3 className="text-sm font-semibold text-muted">So far</h3>
      <ErrorNote message={error} />
      <ul className="divide-y divide-border text-sm">
        {data.map((c) => (
          <li key={c.id} className="flex items-center gap-3 py-1">
            <span className="min-w-0 flex-1">{c.amount_minor < 0 ? "Taken out" : "Added"} <span className="text-muted">{fmtDate(c.made_on, { month: "short", day: "numeric", year: "numeric" })}</span></span>
            <Money minor={Math.abs(c.amount_minor)} currency={goal.currency} className="font-medium" />
            {asking === c.id
              ? <><Button type="button" variant="ghost" onClick={() => setAsking(null)}>Keep</Button><Button type="button" variant="danger" onClick={() => remove(c)} aria-label={`Yes, remove the entry of ${fmtDate(c.made_on)}`}>Remove</Button></>
              : <Button type="button" variant="ghost" className="-mr-3" onClick={() => setAsking(c.id)} aria-label={`Remove the entry of ${fmtDate(c.made_on)}`}>Remove</Button>}
          </li>
        ))}
      </ul>
    </div>
  );
}

function ContributeForm({ goal, onSaved }: { goal: Goal; onSaved: () => void }) {
  const [amount, setAmount] = useState("");
  const [withdraw, setWithdraw] = useState(false);
  const [on, setOn] = useState(todayStr());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: React.FormEvent) {
    const problem = checkForm(e as React.FormEvent<HTMLFormElement>);
    setError(problem);
    if (problem) return;
    const minor = parseAmount(amount, goal.currency);
    if (minor === null || minor <= 0) return setError("Enter an amount above zero. Use digits and one decimal point.");
    setBusy(true);
    try {
      await api(`/goals/${goal.id}/contributions`, { method: "POST", body: { amount_minor: withdraw ? -minor : minor, made_on: on } });
      onSaved();
    } catch (err) {
      setError(errMsg(err, "Couldn’t save that. Try again."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} noValidate className="space-y-3">
      <div className="flex gap-2">
        <Button type="button" variant={withdraw ? "ghost" : "soft"} onClick={() => setWithdraw(false)}>Add</Button>
        <Button type="button" variant={withdraw ? "soft" : "ghost"} onClick={() => setWithdraw(true)}>Take out</Button>
      </div>
      <Field label={`Amount (${goal.currency})`}><AmountInput currency={goal.currency} required data-missing="How much are you putting aside?" value={amount} onChange={(e) => setAmount(e.target.value)} placeholder="0.00" /></Field>
      <Field label="Date"><DateField required data-missing="Choose the date." value={on} onChange={setOn} /></Field>
      <ErrorNote message={error} />
      <Button type="submit" disabled={busy} className="w-full">{withdraw ? "Take out" : "Add to goal"}</Button>
      <Contributions goal={goal} />
    </form>
  );
}

export default function GoalsPage() {
  const { bump, profile, notify } = useSession();
  const { data, error, loading, optimistic } = useApi<Goal[]>("/goals");
  const [adding, setAdding] = useState(false);
  const [contrib, setContrib] = useState<Goal | null>(null);
  const [editing, setEditing] = useState<Goal | null>(null);
  const [deleting, setDeleting] = useState<Goal | null>(null);

  const refresh = () => bump();
  async function remove(g: Goal) {
    await api(`/goals/${g.id}`, { method: "DELETE" });
    refresh();
  }
  async function archive(g: Goal) {
    try {
      await optimistic((all) => all.map((x) => (x.id === g.id ? { ...x, archived: !g.archived } : x)), () => api(`/goals/${g.id}`, { method: "PATCH", body: { archived: !g.archived } }));
    } catch (e) {
      notify(errMsg(e, `Couldn’t ${g.archived ? "restore" : "archive"} that goal. Try again.`));
    }
  }
  const active = (data ?? []).filter((g) => !g.archived);
  const done = (data ?? []).filter((g) => g.archived);

  return (
    <>
      <PageHeader title="Goals" action={<Button onClick={() => setAdding(true)}>+ Goal</Button>} />
      <ErrorNote message={error} />
      {loading && !data && <CardGridSkeleton n={2} tall />}
      {data && active.length === 0 && <Card className={done.length > 0 ? "mb-4" : ""}><Empty title={done.length > 0 ? "No goals in progress" : "No goals yet"} hint="A trip, an emergency fund, a new laptop. Set a target and watch it fill." action={<Button variant="soft" onClick={() => setAdding(true)}>{done.length > 0 ? "Set a goal" : "Set your first goal"}</Button>} /></Card>}
      <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
        {active.map((g) => (
          <Card key={g.id}>
            <div className="flex items-start justify-between gap-2">
              <div className="min-w-0">
                <h2 className="truncate font-semibold">{g.name}{g.kind === "sinking" && <span className="ml-2 rounded-full bg-surface-2 px-2 py-0.5 text-xs font-normal text-muted">Sinking fund</span>}</h2>
                <p className="text-xs text-muted">{g.account_name ? `Tracking ${g.account_name}` : "Manual contributions"}{g.target_date && ` · by ${fmtDate(g.target_date, { month: "short", day: "numeric", year: "numeric" })}`}</p>
              </div>
              <span className={`shrink-0 rounded-full px-2 py-0.5 text-xs ${STATUS[g.status].cls}`}>{STATUS[g.status].text}</span>
            </div>
            <p className="mt-3 text-sm"><Money minor={g.saved_minor} currency={g.currency} className="text-xl font-semibold" /> <span className="text-muted">of <Money minor={g.target_minor} currency={g.currency} /> · {g.percent}%</span></p>
            <div className="mt-2"><Progress value={g.saved_minor} max={g.target_minor} label={`${g.name} progress`} /></div>
            <ul className="mt-3 space-y-1 text-sm text-muted">
              {g.kind === "sinking" && g.set_aside_minor != null && (g.set_aside_left_minor === 0
                ? <li className="text-income">This month’s set-aside of <Money minor={g.set_aside_minor} currency={g.currency} className="font-medium" /> is done.</li>
                : <li>Set aside <Money minor={g.set_aside_left_minor ?? g.set_aside_minor} currency={g.currency} className="font-medium text-fg" /> more this month <span className="text-xs">(of {formatMoney(g.set_aside_minor, g.currency, profile.locale)})</span>.</li>)}
              {g.kind !== "sinking" && g.remaining_minor > 0 && g.suggested_monthly_minor != null && <li>Set aside <Money minor={g.suggested_monthly_minor} currency={g.currency} className="font-medium text-fg" /> a month to make the date.</li>}
              {g.projected_completion && g.remaining_minor > 0 && <li>At your recent pace: {fmtDate(g.projected_completion, { month: "short", year: "numeric" })}.</li>}
              {g.remaining_minor === 0 && <li>Target reached. Nicely done.</li>}
            </ul>
            <div className="mt-3 flex flex-wrap gap-1 max-sm:[&>button]:flex-auto max-sm:[&>button]:px-2.5">
              {!g.account_id && <Button variant="soft" onClick={() => setContrib(g)}>Add or take out</Button>}
              <Button variant="ghost" onClick={() => setEditing(g)}>Edit</Button>
              <Button variant="ghost" onClick={() => archive(g)}>Archive</Button>
              <Button variant="ghost" onClick={() => setDeleting(g)}>Delete</Button>
            </div>
          </Card>
        ))}
      </div>
      {done.length > 0 && (
        <Card className="mt-4">
          <h2 className="mb-2 text-sm font-semibold text-muted">Archived</h2>
          <ul className="divide-y divide-border text-sm">
            {done.map((g) => <li key={g.id} className="flex items-center justify-between py-2"><span>{g.name} · {g.percent}%</span><Button variant="ghost" onClick={() => archive(g)}>Restore</Button></li>)}
          </ul>
        </Card>
      )}
      <ConfirmModal
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title="Delete this goal?"
        message={<>“{deleting?.name}” and any contributions you logged for it will be removed. This can’t be undone.</>}
        confirmLabel="Delete goal"
        danger
        onConfirm={() => deleting && remove(deleting)}
      />
      <Modal open={adding} onClose={() => setAdding(false)} title="New goal"><GoalForm onSaved={() => { setAdding(false); refresh(); }} /></Modal>
      <Modal open={editing !== null} onClose={() => setEditing(null)} title="Edit goal">
        {editing && <GoalForm key={editing.id} goal={editing} onSaved={() => { setEditing(null); refresh(); }} />}
      </Modal>
      <Modal open={contrib !== null} onClose={() => setContrib(null)} title={contrib ? `Contribute to ${contrib.name}` : ""}>
        {contrib && <ContributeForm goal={contrib} onSaved={() => { setContrib(null); refresh(); }} />}
      </Modal>
    </>
  );
}
