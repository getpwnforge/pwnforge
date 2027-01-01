// src/hooks/useFlags.ts
import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";

import { setFlag, solveChallenge } from "@/api/challenges";
import { toApiError, type ApiError } from "@/lib/api-error";
import type { ChallengeResponse } from "@/lib/api/types";
import { applyChallenge, type ChallengeTarget } from "@/lib/challenge-cache";
import { onSessionEnd, sameSession } from "@/lib/session-end";

/** A write that carries a flag. */
export type SecretCall<V> = Readonly<{
  /** Rejects with an `ApiError`, which `error` has too. */
  send: (vars: V) => Promise<ChallengeResponse>;
  isPending: boolean;
  error: ApiError | null;
  /** Forgets the error, and a call under way: its answer changes nothing here. */
  reset: () => void;
}>;

/** `flag`: `null` or blank for none. */
type FlagVars = ChallengeTarget & Readonly<{ flag: string | null }>;

const IDLE: Pick<SecretCall<never>, "isPending" | "error"> = { isPending: false, error: null };

/**
 * Not `useMutation`, which keeps what it was given in its cache for minutes:
 * nothing here holds the flag once the request has left.
 */
function useSecretWrite(
  write: (slug: string, challenge: string, flag: string | null) => Promise<ChallengeResponse>,
): SecretCall<FlagVars> {
  const queryClient = useQueryClient();
  const [state, setState] = useState(IDLE);
  const call = useRef(0);

  const reset = useCallback(() => {
    call.current += 1;
    setState(IDLE);
  }, []);
  useEffect(() => onSessionEnd(reset), [reset]);

  const send = useCallback(
    async ({ slug, challenge, flag }: FlagVars) => {
      const mine = ++call.current;
      const isSameSession = sameSession();
      const show = (next: typeof IDLE) => {
        if (mine === call.current) setState(next);
      };
      show({ isPending: true, error: null });
      try {
        const answer = await write(slug, challenge, flag);
        // The cache may be another account's by now.
        if (isSameSession()) void applyChallenge(queryClient, slug, answer);
        show(IDLE);
        return answer;
      } catch (raw) {
        const error = toApiError(raw);
        show({ isPending: false, error });
        throw error;
      }
    },
    [queryClient, write],
  );

  return { ...state, send, reset };
}

/** Solves the challenge, with its flag or without. Sets the detail; the lists and the history are stale. */
export function useSolveChallenge(): SecretCall<FlagVars> {
  return useSecretWrite(solveChallenge);
}

/** Corrects the flag of a solved challenge; `null` erases it. Same cache as `useSolveChallenge`. */
export function useSetFlag(): SecretCall<FlagVars> {
  return useSecretWrite(setFlag);
}
