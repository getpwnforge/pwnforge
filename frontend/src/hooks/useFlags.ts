// src/hooks/useFlags.ts
import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect } from "react";

import { setFlag, solveChallenge } from "@/api/challenges";
import { useSecretCall, type SecretCall } from "@/hooks/useSecretCall";
import { ApiError } from "@/lib/api-error";
import type { ChallengeResponse } from "@/lib/api/types";
import { applyChallenge, type ChallengeTarget } from "@/lib/challenge-cache";
import { flagChanged } from "@/lib/flag-change";
import { onSessionEnd, sameSession } from "@/lib/session-end";

type FlagVars = ChallengeTarget & Readonly<{ flag: string | null }>;

/** What the API trims to nothing. Not `trim()`, whose list of spaces is not quite the same. */
const BLANK = /^\p{White_Space}*$/u;

/** The API takes a blank flag for none and would erase the one it has, which nobody could find again. */
async function replaceFlag(slug: string, challenge: string, flag: string | null): Promise<ChallengeResponse> {
  if (flag !== null && BLANK.test(flag)) throw new ApiError("flag_blank", null);
  const answer = await setFlag(slug, challenge, flag);
  flagChanged({ slug, challenge });
  return answer;
}

/** A flag goes through `useSecretCall`, and the answer sets the detail. */
function useSecretWrite(
  write: (slug: string, challenge: string, flag: string | null) => Promise<ChallengeResponse>,
): SecretCall<FlagVars, ChallengeResponse> {
  const queryClient = useQueryClient();
  const call = useSecretCall(
    useCallback(
      async ({ slug, challenge, flag }: FlagVars) => {
        const isSameSession = sameSession();
        const answer = await write(slug, challenge, flag);
        // The cache may be another account's by now.
        if (isSameSession()) void applyChallenge(queryClient, slug, answer);
        return answer;
      },
      [queryClient, write],
    ),
  );
  const { reset } = call;
  useEffect(() => onSessionEnd(reset), [reset]);
  return call;
}

/** Solves the challenge, with its flag or without: `null` or blank. Sets the detail; the lists and the history are stale. */
export function useSolveChallenge(): SecretCall<FlagVars, ChallengeResponse> {
  return useSecretWrite(solveChallenge);
}

/**
 * Corrects the flag of a solved challenge. Only `null` erases it: a blank text
 * fails as `flag_blank`, and nothing is sent. Same cache as `useSolveChallenge`.
 */
export function useSetFlag(): SecretCall<FlagVars, ChallengeResponse> {
  return useSecretWrite(replaceFlag);
}
