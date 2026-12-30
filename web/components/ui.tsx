"use client";
import { createContext, forwardRef, useEffect, useRef, useState } from "react";
import { currencySymbol, formatAmountInput, formatMoney, minorDigits } from "@/lib/format";
import { useSession } from "./session";

export function cx(...c: (string | false | null | undefined)[]) {
  return c.filter(Boolean).join(" ");
}

export function Card({ className, children }: { className?: string; children: React.ReactNode }) {
  return <section className={cx("rounded-2xl border border-border bg-surface p-4 sm:p-5", className)}>{children}</section>;
}

export function CardTitle({ children, action }: { children: React.ReactNode; action?: React.ReactNode }) {
  return (
    <div className="mb-3 flex items-center justify-between gap-3">
      <h2 className="text-sm font-semibold text-muted">{children}</h2>
      {action}
    </div>
  );
}

/** The headline amount of a card: shrinks to the card's width, so long amounts are never cut off. */
export function Figure({ size = "lg", className, children }: { size?: "lg" | "md"; className?: string; children: React.ReactNode }) {
  return (
    <div className="@container mt-1">
      <p className={cx("whitespace-nowrap font-semibold leading-9", size === "lg" ? "text-[clamp(1rem,11cqw,1.875rem)]" : "text-[clamp(1rem,11cqw,1.5rem)]", className)}>{children}</p>
    </div>
  );
}

/** Small text link that sits in a card header or empty state: padded out to a comfortable tap target. */
export const cardLinkCls = "-mx-2 inline-flex min-h-11 items-center rounded-lg px-2 text-sm text-brand hover:bg-surface-2 sm:min-h-8";

/** A text link sized like the small buttons beside it. */
export const rowLinkCls = "inline-flex min-h-11 items-center justify-center rounded-xl px-4 text-sm font-medium text-brand hover:bg-surface-2 sm:min-h-10";

type BtnProps = React.ButtonHTMLAttributes<HTMLButtonElement> & { variant?: "primary" | "ghost" | "danger" | "soft" };
export function Button({ variant = "primary", className, ...p }: BtnProps) {
  const styles = {
    primary: "bg-brand text-brand-fg hover:opacity-90",
    soft: "bg-surface-2 text-fg hover:bg-border",
    ghost: "text-muted hover:bg-surface-2 hover:text-fg",
    danger: "bg-expense/10 text-expense hover:bg-expense/20",
  }[variant];
  return (
    <button
      {...p}
      className={cx(
        "inline-flex min-h-11 items-center justify-center gap-2 rounded-xl px-4 text-sm font-medium transition disabled:opacity-50 sm:min-h-10",
        styles,
        className,
      )}
    />
  );
}

export const fieldCls =
  "min-h-11 w-full rounded-xl border border-border bg-surface px-3 aria-invalid:border-expense text-base text-fg placeholder:text-muted/70 sm:min-h-10 sm:text-sm";

/** Lets a custom control (like DateField) know which label it sits under, for its accessible name. */
export const FieldLabelContext = createContext<string | undefined>(undefined);

export function Field({ label, hint, children, group }: { label: string; hint?: string; children: React.ReactNode; group?: boolean }) {
  // `group` is for fields made of several controls (e.g. a segmented switch): a <label> may only wrap one control.
  const Wrapper = group ? "div" : "label";
  return (
    <Wrapper className="block" {...(group ? { role: "group", "aria-label": label } : {})}>
      <span className="mb-1.5 block text-xs font-medium text-muted">{label}</span>
      <FieldLabelContext.Provider value={label}>{children}</FieldLabelContext.Provider>
      {hint && <span className="mt-1.5 block text-xs text-muted">{hint}</span>}
    </Wrapper>
  );
}

export function Input(p: React.InputHTMLAttributes<HTMLInputElement>) {
  return <input {...p} className={cx(fieldCls, p.className)} />;
}

/** Text input for an amount that shows the currency symbol, so the unit is never ambiguous. */
/** Text input that only accepts a valid amount for `currency` and groups digits as you type. */
export const AmountField = forwardRef<HTMLInputElement, Omit<React.InputHTMLAttributes<HTMLInputElement>, "type"> & { currency: string; allowNegative?: boolean; onRefused?: (refused: boolean) => void }>(
  function AmountField({ currency, allowNegative = false, onRefused, value, onChange, ...p }, fwd) {
    const { profile } = useSession();
    const shown = formatAmountInput(String(value ?? ""), currency, profile.locale, allowNegative);
    return (
      <input
        {...p}
        ref={fwd}
        value={shown}
        inputMode={minorDigits(currency) === 0 ? "numeric" : "decimal"}
        autoComplete="off"
        onChange={(e) => {
          const el = e.target;
          // Dropping a key without a word looks like it was taken: 1e5 would quietly read as 15.
          const pasted = (e.nativeEvent as InputEvent).inputType === "insertFromPaste";
          onRefused?.((!allowNegative && /[-\u2212]/.test(el.value)) || (!pasted && /[a-z]/i.test(((e.nativeEvent as InputEvent).data ?? ""))));
          // Keep the caret next to the same digit after reformatting (matters when editing mid-number).
          const sig = (str: string) => str.replace(/[^\d.\-]/g, "").length;
          const before = sig(el.value.slice(0, el.selectionStart ?? el.value.length));
          const next = formatAmountInput(el.value, currency, profile.locale, allowNegative);
          el.value = next;
          let pos = 0;
          for (let seen = 0; pos < next.length && seen < before; pos++) if (/[\d.\-]/.test(next[pos])) seen++;
          el.setSelectionRange(pos, pos);
          onChange?.(e);
        }}
      />
    );
  },
);

/** Says why a key did nothing in an amount. */
export function AmountRefused({ negative }: { negative?: boolean }) {
  return <span role="status" className="mt-1.5 block text-xs text-warn">{negative ? "Only numbers can go here." : "Only numbers above zero can go here, so no minus sign or letters."}</span>;
}

export function AmountInput({ currency, className, allowNegative, ...p }: React.InputHTMLAttributes<HTMLInputElement> & { currency: string; allowNegative?: boolean }) {
  const { profile } = useSession();
  const sym = currencySymbol(currency, profile.locale);
  const [refused, setRefused] = useState(false);
  // Symbol and input are flex siblings, so the gap is constant whatever the symbol's width (₹, $, CHF, د.إ).
  return (
    <>
    <div className={cx(fieldCls, "has-[[aria-invalid=true]]:border-expense flex items-center gap-2 focus-within:outline focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-[var(--brand)]")}>
      <span aria-hidden className="shrink-0 text-muted">{sym}</span>
      <AmountField
        {...p}
        currency={currency}
        allowNegative={allowNegative}
        onRefused={setRefused}
        className={cx("bare-input tabular min-w-0 flex-1 self-stretch bg-transparent outline-none focus-visible:outline-none", className)}
      />
    </div>
    {refused && <AmountRefused negative={allowNegative} />}
    </>
  );
}

export function Select(p: React.SelectHTMLAttributes<HTMLSelectElement>) {
  return <select {...p} className={cx(fieldCls, "field-select", p.className)} />;
}

export function Textarea(p: React.TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return <textarea {...p} className={cx(fieldCls, "min-h-20 py-2", p.className)} />;
}

export function Segmented<T extends string>({
  value, onChange, options, label,
}: { value: T; onChange: (v: T) => void; options: { value: T; label: string }[]; label: string }) {
  return (
    <div role="radiogroup" aria-label={label} className="grid auto-cols-fr grid-flow-col gap-1 rounded-xl bg-surface-2 p-1">
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          onClick={() => onChange(o.value)}
          className={cx(
            "min-h-11 rounded-lg px-3 text-sm font-medium transition sm:min-h-10",
            value === o.value ? "bg-surface text-fg shadow-sm" : "text-muted hover:text-fg",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

// Holds the page still behind open dialogs, and puts it back exactly where it was once the last one closes.
let locks = 0;
let lockedAt = { y: 0, path: "", overflow: "" };
function lockPage() {
  const root = document.documentElement;
  if (locks++ === 0) {
    lockedAt = { y: window.scrollY, path: window.location.pathname, overflow: root.style.overflow };
    root.style.overflow = "hidden";
  }
  return () => {
    if (--locks > 0) return;
    root.style.overflow = lockedAt.overflow;
    // iOS Safari still scrolls the page to keep a field above the keyboard. A page opened from the dialog starts at its own top.
    if (window.location.pathname === lockedAt.path) window.scrollTo({ top: lockedAt.y, behavior: "instant" });
  };
}

export function Modal({ open, onClose, title, children, locked = false }: { open: boolean; onClose: () => void; title: string; children: React.ReactNode; locked?: boolean }) {
  const ref = useRef<HTMLDialogElement>(null);
  const downOnBackdrop = useRef(false);
  useEffect(() => {
    const d = ref.current;
    if (!d) return;
    if (!open) {
      if (d.open) d.close();
      return;
    }
    const unlock = lockPage();
    if (!d.open) {
      d.showModal();
      // React's autoFocus runs before the dialog is shown, so it can't land. Fields mark themselves with data-autofocus instead.
      // The sheet is still below the screen here, sliding up; without preventScroll iOS scrolls the page down to look for it.
      d.querySelector<HTMLElement>("[data-autofocus]")?.focus({ preventScroll: true });
    }
    return () => {
      // Closing hands focus back to whatever opened the dialog, which can scroll too, so it comes before the page is put back.
      if (d.open) d.close();
      unlock();
    };
  }, [open]);
  return (
    <dialog
      ref={ref}
      // The event arrives a moment after closing, by when the dialog may have been opened again.
      onClose={() => { if (!ref.current?.open) onClose(); }}
      onCancel={(e) => locked && e.preventDefault()}
      onMouseDown={(e) => { downOnBackdrop.current = e.target === ref.current; }}
      onClick={(e) => { if (e.target === ref.current && downOnBackdrop.current && !locked) onClose(); downOnBackdrop.current = false; }}
      aria-label={title}
      className="m-0 mt-auto w-full max-w-none rounded-t-3xl border border-border bg-surface p-0 text-fg backdrop:bg-black/50 sm:m-auto sm:max-w-lg sm:rounded-3xl"
    >
      {open && (
        <div className="max-h-[92dvh] overflow-y-auto overscroll-contain p-5 pb-[max(1.25rem,env(safe-area-inset-bottom))]">
          <div className="mb-4 flex items-center justify-between">
            <h2 className="text-lg font-semibold">{title}</h2>
            <button onClick={onClose} disabled={locked} aria-label="Close" className="grid size-11 place-items-center disabled:opacity-40 rounded-full text-muted hover:bg-surface-2">
              ✕
            </button>
          </div>
          {children}
        </div>
      )}
    </dialog>
  );
}

/** In-app replacement for window.confirm(). Stays open and shows the error if onConfirm throws. */
export function ConfirmModal({
  open, onClose, onConfirm, title, message, confirmLabel = "Confirm", danger = false,
}: { open: boolean; onClose: () => void; onConfirm: () => Promise<unknown> | unknown; title: string; message: React.ReactNode; confirmLabel?: string; danger?: boolean }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function go() {
    setBusy(true);
    setError(null);
    try {
      await onConfirm();
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Something went wrong. Please try again.");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal open={open} onClose={() => { setError(null); onClose(); }} title={title} locked={busy}>
      <div className="space-y-4">
        <div className="text-sm text-muted">{message}</div>
        <ErrorNote message={error} />
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <Button variant="ghost" onClick={() => { setError(null); onClose(); }} disabled={busy}>Cancel</Button>
          <Button variant={danger ? "danger" : "primary"} onClick={go} disabled={busy}>{busy ? "Working…" : confirmLabel}</Button>
        </div>
      </div>
    </Modal>
  );
}

export function Money({ minor, currency, sign, className }: { minor: number; currency?: string; sign?: "income" | "expense" | "transfer"; className?: string }) {
  const { profile } = useSession();
  const cur = currency ?? profile.base_currency;
  const text = formatMoney(minor, cur, profile.locale);
  const prefix = sign === "income" ? "+" : sign === "expense" ? "−" : "";
  return (
    <span className={cx("tabular whitespace-nowrap", sign === "income" && "text-income", sign === "expense" && "text-expense", className)}>
      {prefix}
      {text}
    </span>
  );
}

export function Empty({ title, hint, action }: { title: string; hint?: string; action?: React.ReactNode }) {
  return (
    <div className="grid place-items-center gap-2 py-10 text-center">
      <p className="font-medium">{title}</p>
      {hint && <p className="max-w-sm text-sm text-muted">{hint}</p>}
      {action}
    </div>
  );
}

export function ErrorNote({ message }: { message: string | null }) {
  if (!message) return null;
  return (
    <p role="alert" className="rounded-xl bg-expense/10 px-3 py-2 text-sm text-expense">
      {message}
    </p>
  );
}

/** `gain` is for progress that is good, so it never turns into a warning. */
export function Progress({ value, max, label, gain }: { value: number; max: number; label: string; gain?: boolean }) {
  const pct = max > 0 ? Math.max(0, Math.min(100, Math.round((value / max) * 100))) : 0;
  const over = !gain && value > max;
  const near = !gain && !over && value / max >= 0.8;
  return (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuenow={pct}
      aria-valuemin={0}
      aria-valuemax={100}
      className="h-2.5 overflow-hidden rounded-full bg-surface-2"
    >
      <div className={cx("h-full rounded-full", over ? "bg-expense" : near ? "bg-warn" : "bg-brand")} style={{ width: `${over ? 100 : pct}%` }} />
    </div>
  );
}

export function PageHeader({ title, action }: { title: string; action?: React.ReactNode }) {
  return (
    <div className="mb-4 flex items-center justify-between gap-3">
      <h1 className="text-2xl font-semibold tracking-tight">{title}</h1>
      {action}
    </div>
  );
}

/** Loads the next part of a list from useMore. Gone once everything is shown. */
export function MoreButton({ list }: { list: { hasMore: boolean; loading: boolean; error: string | null; more: () => void } }) {
  if (!list.hasMore) return null;
  return (
    <div className="mt-3">
      <ErrorNote message={list.error} />
      <Button variant="soft" className="w-full" disabled={list.loading} onClick={list.more}>{list.loading ? "Loading…" : "Show more"}</Button>
    </div>
  );
}
