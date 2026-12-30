"use client";
import { useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { addDays, todayStr } from "@/lib/format";
import { useSession } from "./session";
import { FieldLabelContext, cx, fieldCls } from "./ui";

const pad = (n: number) => String(n).padStart(2, "0");
const toStr = (y: number, m: number, d: number) => `${y}-${pad(m + 1)}-${pad(d)}`; // m is 0-based
const parse = (s: string) => {
  const [y, m, d] = s.split("-").map(Number);
  return { y, m: m - 1, d };
};
const valid = (s: string) => /^\d{4}-\d{2}-\d{2}$/.test(s);

function Chevron({ dir }: { dir: "left" | "right" }) {
  return (
    <svg aria-hidden viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" className="size-4">
      <path d={dir === "left" ? "M15 18l-6-6 6-6" : "M9 18l6-6-6-6"} />
    </svg>
  );
}

/**
 * Themed date picker (value is "YYYY-MM-DD", same as <input type="date">). Keyboard: arrows move by day/week,
 * PageUp/PageDown by month, Home/End to week start/end, Enter selects, Esc closes.
 */
export function DateField({
  value, onChange, required, id, className, "aria-label": ariaLabel, "data-missing": dataMissing, placeholder = "Select date",
}: {
  value: string; onChange: (v: string) => void; required?: boolean; id?: string; className?: string;
  "aria-label"?: string; "data-missing"?: string; placeholder?: string;
}) {
  const { profile } = useSession();
  const fieldLabel = useContext(FieldLabelContext);
  const uid = useId();
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<"days" | "months">("days");
  const today = todayStr();
  const base = valid(value) ? value : today;
  const [shown, setShown] = useState(() => parse(base)); // visible month
  const [focusDay, setFocusDay] = useState(base);
  const [pos, setPos] = useState<{ top: number; left: number } | null>(null);
  const ready = pos !== null;
  const loc = profile.locale;
  const weekStart = profile.first_day_of_week;

  const label = valid(value)
    ? new Date(parse(value).y, parse(value).m, parse(value).d).toLocaleDateString(loc, { day: "numeric", month: "short", year: "numeric" })
    : "";

  const place = useCallback(() => {
    const t = triggerRef.current;
    const p = popRef.current;
    if (!t || !p) return;
    const r = t.getBoundingClientRect();
    const h = p.offsetHeight;
    const w = p.offsetWidth;
    const below = window.innerHeight - r.bottom;
    const top = below >= h + 8 || r.top < h + 8 ? r.bottom + 6 : r.top - h - 6;
    const left = Math.max(8, Math.min(r.left, window.innerWidth - w - 8));
    setPos({ top: Math.max(8, Math.min(top, window.innerHeight - h - 8)), left });
  }, []);

  useLayoutEffect(() => {
    // Promote to the top layer so a modal's scroll area or transform can't clip the calendar.
    const p = popRef.current;
    if (open && p && !p.matches(":popover-open")) p.showPopover?.();
    if (open) place();
  }, [open, view, shown, place]);

  useEffect(() => {
    if (!open) return;
    const onDoc = (e: MouseEvent) => {
      const n = e.target as Node;
      if (!popRef.current?.contains(n) && !triggerRef.current?.contains(n)) setOpen(false);
    };
    const reposition = () => place();
    document.addEventListener("mousedown", onDoc);
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", reposition, true);
    return () => {
      document.removeEventListener("mousedown", onDoc);
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", reposition, true);
    };
  }, [open, place]);

  // Move DOM focus to the active day whenever it changes while open.
  useEffect(() => {
    // Hidden elements cannot take focus, so wait until the popover has been positioned (visible).
    if (open && ready && view === "days") popRef.current?.querySelector<HTMLButtonElement>(`[data-day="${focusDay}"]`)?.focus();
  }, [open, ready, view, focusDay, shown]);

  function openPicker() {
    const b = valid(value) ? value : today;
    setShown(parse(b));
    setFocusDay(b);
    setView("days");
    setPos(null);
    setOpen(true);
  }
  function close(refocus = true) {
    setOpen(false);
    if (refocus) triggerRef.current?.focus();
  }
  function pick(s: string) {
    onChange(s);
    close();
  }
  function moveFocus(s: string) {
    const { y, m } = parse(s);
    setFocusDay(s);
    if (y !== shown.y || m !== shown.m) setShown({ y, m, d: 1 });
  }
  function shiftMonth(delta: number) {
    const dt = new Date(shown.y, shown.m + delta, 1);
    setShown({ y: dt.getFullYear(), m: dt.getMonth(), d: 1 });
    const last = new Date(dt.getFullYear(), dt.getMonth() + 1, 0).getDate();
    setFocusDay(toStr(dt.getFullYear(), dt.getMonth(), Math.min(parse(focusDay).d, last)));
  }

  function onDayKey(e: React.KeyboardEvent) {
    const k = e.key;
    const dow = (new Date(parse(focusDay).y, parse(focusDay).m, parse(focusDay).d).getDay() - weekStart + 7) % 7;
    const moves: Record<string, () => void> = {
      ArrowLeft: () => moveFocus(addDays(focusDay, -1)),
      ArrowRight: () => moveFocus(addDays(focusDay, 1)),
      ArrowUp: () => moveFocus(addDays(focusDay, -7)),
      ArrowDown: () => moveFocus(addDays(focusDay, 7)),
      Home: () => moveFocus(addDays(focusDay, -dow)),
      End: () => moveFocus(addDays(focusDay, 6 - dow)),
      PageUp: () => shiftMonth(-1),
      PageDown: () => shiftMonth(1),
    };
    if (moves[k]) {
      e.preventDefault();
      moves[k]();
    } else if (k === "Escape") {
      e.preventDefault();
      e.stopPropagation(); // keep the surrounding dialog open
      close();
    } else if (k === "Tab") {
      setOpen(false);
    }
  }

  // Only the weeks that contain days of this month (4-6), starting from the configured first weekday.
  const first = new Date(shown.y, shown.m, 1);
  const lead = (first.getDay() - weekStart + 7) % 7;
  const rows = Math.ceil((lead + new Date(shown.y, shown.m + 1, 0).getDate()) / 7);
  const cells = Array.from({ length: rows * 7 }, (_, i) => {
    const dt = new Date(shown.y, shown.m, 1 - lead + i);
    return { s: toStr(dt.getFullYear(), dt.getMonth(), dt.getDate()), day: dt.getDate(), inMonth: dt.getMonth() === shown.m };
  });
  const weekdays = Array.from({ length: 7 }, (_, i) =>
    new Date(2023, 0, 1 + ((weekStart + i) % 7)).toLocaleDateString(loc, { weekday: "short" }).slice(0, 2),
  ); // 2023-01-01 is a Sunday
  const monthTitle = new Date(shown.y, shown.m, 1).toLocaleDateString(loc, { month: "long", year: "numeric" });

  return (
    <div className={cx(fieldCls, "relative flex items-center !p-0 has-[[aria-invalid=true]]:border-expense focus-within:outline focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-[var(--brand)]", className)}>
      {/* Hidden mirror so required/validation and checkForm keep working; focus is forwarded to the button. */}
      <input
        tabIndex={-1}
        aria-hidden
        readOnly
        required={required}
        value={value}
        data-missing={dataMissing}
        onFocus={() => triggerRef.current?.focus()}
        className="pointer-events-none absolute inset-0 opacity-0"
      />
      <button
        ref={triggerRef}
        id={id}
        type="button"
        aria-label={ariaLabel ?? fieldLabel ? `${ariaLabel ?? fieldLabel}${label ? `: ${label}` : ""}` : undefined}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? uid : undefined}
        onClick={() => (open ? close(false) : openPicker())}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" && !open) {
            e.preventDefault();
            openPicker();
          }
        }}
        className="flex h-full min-h-10 w-full items-center justify-between gap-2 rounded-xl bg-transparent px-3 text-left outline-none focus-visible:outline-none"
      >
        <span className={cx("tabular truncate", !label && "text-muted/70")}>{label || placeholder}</span>
        <svg aria-hidden viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" className="size-4 shrink-0 text-muted">
          <rect x="3" y="4.5" width="18" height="16" rx="3" /><path d="M3 9.5h18M8 2.5v4M16 2.5v4" />
        </svg>
      </button>

      {open && (
        <div
          ref={popRef}
          id={uid}
          role="dialog"
          popover="manual"
          aria-label="Choose date"
          style={{ position: "fixed", top: pos?.top ?? 0, left: pos?.left ?? 0, visibility: pos ? "visible" : "hidden" }}
          className="z-[60] m-0 w-[21.5rem] overflow-visible sm:w-[19rem] max-w-[calc(100vw-1rem)] rounded-2xl border border-border bg-surface p-3 text-fg shadow-2xl"
          onKeyDown={(e) => { if (e.key === "Escape") { e.stopPropagation(); close(); } }}
        >
          <div className="mb-2 flex items-center justify-between">
            <button type="button" onClick={() => setView(view === "days" ? "months" : "days")} aria-live="polite"
              className="min-h-11 rounded-lg px-3 text-sm font-semibold hover:bg-surface-2 sm:min-h-9">
              {view === "days" ? monthTitle : shown.y}
            </button>
            <div className="flex gap-1">
              <button type="button" aria-label={view === "days" ? "Previous month" : "Previous year"}
                onClick={() => (view === "days" ? shiftMonth(-1) : setShown({ ...shown, y: shown.y - 1 }))}
                className="grid size-11 place-items-center rounded-lg text-muted sm:size-9 hover:bg-surface-2 hover:text-fg"><Chevron dir="left" /></button>
              <button type="button" aria-label={view === "days" ? "Next month" : "Next year"}
                onClick={() => (view === "days" ? shiftMonth(1) : setShown({ ...shown, y: shown.y + 1 }))}
                className="grid size-11 place-items-center rounded-lg text-muted sm:size-9 hover:bg-surface-2 hover:text-fg"><Chevron dir="right" /></button>
            </div>
          </div>

          {view === "months" ? (
            <div className="grid grid-cols-3 gap-1.5 py-1">
              {Array.from({ length: 12 }, (_, m) => (
                <button key={m} type="button"
                  onClick={() => { setShown({ ...shown, m, d: 1 }); setFocusDay(toStr(shown.y, m, 1)); setView("days"); }}
                  className={cx("h-11 rounded-xl text-sm hover:bg-surface-2 sm:h-10", m === shown.m && "bg-brand/10 font-semibold text-brand")}>
                  {new Date(2023, m, 1).toLocaleDateString(loc, { month: "short" })}
                </button>
              ))}
            </div>
          ) : (
            <>
              <div className="grid grid-cols-7 text-center text-[0.6875rem] font-medium uppercase tracking-wide text-muted" aria-hidden>
                {weekdays.map((w, i) => <span key={i} className="py-1">{w}</span>)}
              </div>
              <div role="grid" aria-label={monthTitle} onKeyDown={onDayKey} className="grid grid-cols-7 gap-y-0.5">
                {cells.map((c) => {
                  const selected = c.s === value;
                  const isToday = c.s === today;
                  return (
                    <button
                      key={c.s}
                      type="button"
                      data-day={c.s}
                      tabIndex={c.s === focusDay ? 0 : -1}
                      aria-label={new Date(parse(c.s).y, parse(c.s).m, parse(c.s).d).toLocaleDateString(loc, { weekday: "long", day: "numeric", month: "long", year: "numeric" })}
                      aria-pressed={selected}
                      aria-current={isToday ? "date" : undefined}
                      onClick={() => pick(c.s)}
                      className={cx(
                        "mx-auto grid size-11 place-items-center sm:size-9 rounded-full text-sm tabular transition-colors",
                        selected ? "bg-brand font-semibold text-brand-fg" : "hover:bg-surface-2",
                        !selected && !c.inMonth && "text-muted/50",
                        !selected && isToday && "font-semibold text-brand ring-1 ring-inset ring-brand/50",
                      )}
                    >
                      {c.day}
                    </button>
                  );
                })}
              </div>
            </>
          )}

          <div className="mt-2 flex items-center justify-between border-t border-border pt-2">
            <button type="button" onClick={() => pick(today)} className="min-h-11 rounded-lg px-3 text-sm font-medium text-brand hover:bg-surface-2 sm:min-h-9">Today</button>
            {!required && value && (
              <button type="button" onClick={() => pick("")} className="min-h-11 rounded-lg px-3 text-sm text-muted hover:bg-surface-2 hover:text-fg sm:min-h-9">Clear</button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
