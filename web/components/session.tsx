"use client";
import { createContext, useContext } from "react";
import type { Profile } from "@/lib/api";

interface Ctx {
  profile: Profile;
  setProfile: (p: Profile) => void;
  refreshKey: number;
  /** Bump to make data views refetch (after a mutation made elsewhere, e.g. quick-add). */
  bump: () => void;
}

export const SessionContext = createContext<Ctx | null>(null);

export function useSession(): Ctx {
  const c = useContext(SessionContext);
  if (!c) throw new Error("useSession outside provider");
  return c;
}
