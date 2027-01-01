// src/lib/challenge-cache.ts
import type { Mutation, QueryClient } from "@tanstack/react-query";

import { challengeKeys } from "@/api/challenges";
import { workspaceKeys } from "@/api/workspaces";
import type { ChallengeResponse, NoteResponse } from "@/lib/api/types";
import { sameSession } from "@/lib/session-end";

// What the writes on a challenge do to the cache, shared by their hooks.

/** What every write on a challenge names. */
export type ChallengeTarget = Readonly<{ slug: string; challenge: string }>;

/** The key of the changes shown before the server answers (`useOptimisticChallenge`). */
export const OPTIMISTIC_KEY = ["challenges", "optimistic"] as const;

/** Those still on their way in a workspace, or on one of its challenges, in the order they were made. */
export function optimisticChanges(queryClient: QueryClient, slug: string, challenge?: string): Mutation[] {
  return queryClient.getMutationCache().findAll({
    mutationKey: OPTIMISTIC_KEY,
    status: "pending",
    predicate: ({ state }) => {
      const target = state.variables as ChallengeTarget;
      return target.slug === slug && (challenge === undefined || target.challenge === challenge);
    },
  });
}

/**
 * The challenge, its history and the lists are stale.
 *
 * While an optimistic change is on its way, they are only marked: read now,
 * they would bring back what it replaces. It reads them when it ends, and
 * gives `own` as 1, being itself among those on their way.
 */
export function refreshChallenge(queryClient: QueryClient, { slug, challenge }: ChallengeTarget, own = 0) {
  const refetchType = (only?: string) =>
    optimisticChanges(queryClient, slug, only).length > own ? "none" : "active";
  return Promise.all([
    queryClient.invalidateQueries({ queryKey: challengeKeys.lists(slug), refetchType: refetchType() }),
    queryClient.invalidateQueries({
      queryKey: challengeKeys.detail(slug, challenge),
      exact: true,
      refetchType: refetchType(challenge),
    }),
    queryClient.invalidateQueries({ queryKey: challengeKeys.activity(slug, challenge) }),
  ]);
}

/**
 * Sets the detail from the answer of a write; the lists and the history are
 * stale.
 *
 * Two answers may come in the wrong order. An older one never replaces what a
 * later write answered, or a challenge just solved would read as open again:
 * the detail is then stale instead.
 */
export async function applyChallenge(queryClient: QueryClient, slug: string, answer: ChallengeResponse) {
  const target = { slug, challenge: answer.slug };
  const queryKey = challengeKeys.detail(slug, answer.slug);
  const isSameSession = sameSession();
  // A read under way may have left before the write.
  await queryClient.cancelQueries({ queryKey, exact: true });
  if (!isSameSession()) return;
  const shown = queryClient.getQueryData<ChallengeResponse>(queryKey);
  if (shown && Date.parse(shown.updated_at) > Date.parse(answer.updated_at)) {
    return refreshChallenge(queryClient, target);
  }
  queryClient.setQueryData(queryKey, answer);
  return Promise.all([
    queryClient.invalidateQueries({
      queryKey: challengeKeys.lists(slug),
      refetchType: optimisticChanges(queryClient, slug).length > 0 ? "none" : "active",
    }),
    queryClient.invalidateQueries({ queryKey: challengeKeys.activity(slug, answer.slug) }),
  ]);
}

/** Sets a note from the answer of a write, unless a later revision is known; the notes are stale. */
export async function applyNote(
  queryClient: QueryClient,
  { slug, challenge }: ChallengeTarget,
  answer: NoteResponse,
) {
  const queryKey = challengeKeys.note(slug, challenge, answer.id);
  const isSameSession = sameSession();
  await queryClient.cancelQueries({ queryKey, exact: true });
  if (!isSameSession()) return;
  queryClient.setQueryData<NoteResponse>(queryKey, (shown) =>
    shown && shown.revision > answer.revision ? shown : answer,
  );
  return queryClient.invalidateQueries({ queryKey: challengeKeys.notes(slug, challenge) });
}

/** A file came or went: the files, the challenge, its history, the lists and the space are stale. */
export function refreshFiles(queryClient: QueryClient, target: ChallengeTarget) {
  return Promise.all([
    queryClient.invalidateQueries({ queryKey: challengeKeys.attachments(target.slug, target.challenge) }),
    queryClient.invalidateQueries({ queryKey: workspaceKeys.storage(target.slug) }),
    refreshChallenge(queryClient, target),
  ]);
}
