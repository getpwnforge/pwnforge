// src/hooks/useChallengeRights.ts
import { useEffect, useMemo, useState } from "react";

import { useAuth } from "@/hooks/useAuth";
import type { WorkspaceResponse } from "@/lib/api/types";
import { challengeRights, type ChallengeRights } from "@/lib/challenge-rights";

/** The longest a browser timer may be, 24.8 days. Beyond, it fires at once. */
const MAX_TIMER_MS = 2 ** 31 - 1;

/** The time, read again once `instant` has come. */
function useTimeAt(instant: string | null | undefined): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const target = instant ? Date.parse(instant) : 0;
    if (target <= now) return;
    // From the clock, not from `now`: the page may be open since long.
    const left = Math.max(target - Date.now(), 0);
    const timer = setTimeout(() => setNow(Date.now()), Math.min(left, MAX_TIMER_MS));
    return () => clearTimeout(timer);
  }, [instant, now]);
  return now;
}

/**
 * What the caller may do with the challenges of the workspace, and why not.
 * Once for a page: `rights.challenge(c)` is a plain function, fit for a loop.
 * The page renders again when the end of the event locks the challenges.
 */
export function useChallengeRights(workspace: WorkspaceResponse): ChallengeRights {
  const me = useAuth().user?.id;
  const now = useTimeAt(workspace.lock_after_end ? workspace.ends_at : null);
  return useMemo(() => challengeRights({ workspace, me, now }), [workspace, me, now]);
}
