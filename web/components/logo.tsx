import Image from "next/image";
import { cx } from "./ui";

/** The Penny Pilot mark (a P with a coin for a bowl and a rising line). Decorative: the name always sits beside it. */
export function LogoMark({ className }: { className?: string }) {
  return <Image src="/brand/logo-mark.svg" alt="" width={64} height={64} unoptimized priority className={cx("shrink-0 rounded-[22%]", className)} />;
}

/** Mark plus name, for sign-in style pages. */
export function LogoLockup({ children }: { children?: React.ReactNode }) {
  return (
    <div className="flex items-center gap-3">
      <LogoMark className="size-12" />
      <div>
        <h1 className="text-3xl font-bold tracking-tight">Penny Pilot</h1>
        {children}
      </div>
    </div>
  );
}
