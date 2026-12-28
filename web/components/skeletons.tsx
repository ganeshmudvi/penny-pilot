import { Card, cx } from "./ui";

/** A placeholder bar. Fades in after a moment, so a fast response never flashes grey boxes. */
export function Bone({ className }: { className?: string }) {
  return <span aria-hidden className={cx("bone block rounded-lg", className)} />;
}

/** Announces "Loading" once to screen readers; the bones themselves are hidden from them. */
function Busy({ className, children }: { className?: string; children: React.ReactNode }) {
  return <div role="status" className={className}><span className="sr-only">Loading…</span>{children}</div>;
}

function Rows({ rows, icon }: { rows: number; icon?: boolean }) {
  return (
    <div className="divide-y divide-border">
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="flex items-center gap-3 py-3">
          {icon && <Bone className="size-10 shrink-0 !rounded-full" />}
          <div className="min-w-0 flex-1 space-y-2">
            <Bone className={cx("h-4", ["w-2/5", "w-1/2", "w-1/3"][i % 3])} />
            <Bone className={cx("h-3", ["w-3/5", "w-2/5", "w-1/2"][i % 3])} />
          </div>
          <Bone className="h-4 w-20 shrink-0" />
        </div>
      ))}
    </div>
  );
}

/** Rows for a list whose card is already on screen. */
export function ListSkeleton({ rows = 4, icon }: { rows?: number; icon?: boolean }) {
  return <Busy><Rows rows={rows} icon={icon} /></Busy>;
}

/** A titled card holding a list. */
export function CardListSkeleton({ rows = 4, className }: { rows?: number; className?: string }) {
  return <Busy className={className}><Card><Bone className="mb-3 h-4 w-32" /><Rows rows={rows} /></Card></Busy>;
}

function Stats({ n }: { n: 2 | 3 }) {
  return (
    <div className={cx("grid grid-cols-1 gap-4", n === 3 ? "sm:grid-cols-3" : "sm:grid-cols-2")}>
      {Array.from({ length: n }, (_, i) => <Card key={i}><Bone className="h-4 w-24" /><Bone className="mb-1.5 mt-2.5 h-7 w-40 max-w-full" /></Card>)}
    </div>
  );
}

/** Headline figures, then optionally a chart and a list. */
export function StatsSkeleton({ n, chart, rows = 0 }: { n: 2 | 3; chart?: boolean; rows?: number }) {
  return (
    <Busy className="space-y-4">
      <Stats n={n} />
      {chart && <Card><Bone className="mb-3 h-4 w-32" /><Bone className="h-56 w-full" /></Card>}
      {rows > 0 && <Card><Bone className="mb-3 h-4 w-32" /><Rows rows={rows} /></Card>}
    </Busy>
  );
}

/** Cards in two columns, such as accounts, budgets or goals. `tall` adds the progress bar and buttons. */
export function CardGridSkeleton({ n = 4, tall, lead }: { n?: number; tall?: boolean; lead?: boolean }) {
  return (
    <Busy className="space-y-4">
      {lead && <Card><Bone className="h-4 w-48" /><Bone className="mb-1.5 mt-2.5 h-7 w-40" /><Bone className="h-3 w-3/4" /></Card>}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        {Array.from({ length: n }, (_, i) => (
          <Card key={i}>
            <Bone className="h-5 w-36" />
            <Bone className="mt-2 h-3 w-24" />
            <Bone className="mt-4 h-7 w-32" />
            {tall && <><Bone className="mt-4 h-2.5 w-full" /><Bone className="mt-3 h-3 w-2/3" /></>}
          </Card>
        ))}
      </div>
    </Busy>
  );
}

export function DashboardSkeleton() {
  return (
    <Busy className="grid grid-cols-1 gap-4 lg:grid-cols-6">
      <div className="lg:col-span-6"><Stats n={3} /></div>
      {[0, 1].map((i) => <Card key={i} className="lg:col-span-3"><Bone className="mb-3 h-4 w-32" /><Bone className="h-56 w-full" /></Card>)}
      {[0, 1].map((i) => <Card key={i} className="lg:col-span-3"><Bone className="mb-3 h-4 w-32" /><Rows rows={4} /></Card>)}
    </Busy>
  );
}

/** Fields inside a dialog, so it opens at about its final height instead of growing. */
export function FormSkeleton({ fields = 6 }: { fields?: number }) {
  return (
    <Busy className="space-y-4">
      <Bone className="h-12 w-full" />
      <Bone className="h-16 w-full" />
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        {Array.from({ length: fields }, (_, i) => <div key={i}><Bone className="mb-1.5 h-3 w-20" /><Bone className="h-11 w-full sm:h-10" /></div>)}
      </div>
      <Bone className="h-11 w-full" />
    </Busy>
  );
}
