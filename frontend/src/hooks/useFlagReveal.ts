// src/hooks/useFlagReveal.ts
import { useCallback, useEffect, useRef, useState } from "react";

import { revealFlag } from "@/api/challenges";
import { toApiError, type ApiError } from "@/lib/api-error";
import { onFlagChange } from "@/lib/flag-change";
import { onSessionEnd } from "@/lib/session-end";

/** How long a flag stays on screen. */
export const FLAG_SHOWN_MS = 60_000;

export type FlagReveal = Readonly<{
  /** `null` until revealed, and once hidden. */
  flag: string | null;
  isPending: boolean;
  error: ApiError | null;
  /** Never on mount: the API writes down each one, and takes 30 a minute. Does not reject. */
  reveal: () => Promise<void>;
  hide: () => void;
}>;

type State = Pick<FlagReveal, "flag" | "isPending" | "error">;
const HIDDEN: State = { flag: null, isPending: false, error: null };

/**
 * The flag of a challenge, once asked for. It lives in the state of this hook
 * and nowhere else: a query or a mutation would keep it in a cache for minutes.
 *
 * It goes after a minute, with the component, when another challenge takes its
 * place, with the session, and when this tab replaces it, erases it or takes the
 * solve back. An answer that comes after any of these is not shown.
 */
export function useFlagReveal(slug: string, challenge: string): FlagReveal {
  const key = `${slug}/${challenge}`;
  const [held, setHeld] = useState({ ...HIDDEN, key });
  // That of another challenge is not shown, not even for one render.
  const { flag, isPending, error } = held.key === key ? held : HIDDEN;
  const call = useRef(0);

  const hide = useCallback(() => {
    call.current += 1;
    setHeld({ ...HIDDEN, key });
  }, [key]);

  // Another challenge, or nobody left to show it to.
  useEffect(() => hide, [hide]);
  useEffect(() => onSessionEnd(hide), [hide]);
  useEffect(() => onFlagChange({ slug, challenge }, hide), [slug, challenge, hide]);
  // On `held` and not on the flag: the same one revealed again has its whole minute.
  useEffect(() => {
    if (held.flag === null) return;
    const timer = setTimeout(hide, FLAG_SHOWN_MS);
    return () => clearTimeout(timer);
  }, [held, hide]);

  const reveal = useCallback(async () => {
    const mine = ++call.current;
    const show = (state: Partial<State>) => {
      if (mine === call.current) setHeld({ ...HIDDEN, ...state, key });
    };
    show({ isPending: true });
    try {
      show({ flag: await revealFlag(slug, challenge) });
    } catch (raw) {
      show({ error: toApiError(raw) });
    }
  }, [slug, challenge, key]);

  return { flag, isPending, error, reveal, hide };
}
