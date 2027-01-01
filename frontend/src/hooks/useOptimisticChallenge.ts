// src/hooks/useOptimisticChallenge.ts
import { useQueryClient, type InfiniteData, type QueryClient } from "@tanstack/react-query";

import { assignChallenge, challengeKeys, setChallengeStatus, unassignChallenge } from "@/api/challenges";
import { useMutation } from "@/hooks/useMutation";
import type {
  ChallengeAssignee,
  ChallengePage,
  ChallengeResponse,
  ChallengeStatus,
  ChallengeSummary,
  OpenStatus,
  Person,
} from "@/lib/api/types";
import {
  OPTIMISTIC_KEY,
  optimisticChanges,
  refreshChallenge,
  type ChallengeTarget,
} from "@/lib/challenge-cache";
import type { Cursor } from "@/lib/pages";

type Pages = InfiniteData<ChallengePage, Cursor>;
/** How many assignees a list names: `assignee_count` has them all. */
const ASSIGNEES_IN_A_LIST = 5;

/** What is known of the challenge: its detail, or else a line of a list. */
function known(queryClient: QueryClient, { slug, challenge }: ChallengeTarget) {
  return (
    queryClient.getQueryData<ChallengeResponse>(challengeKeys.detail(slug, challenge)) ??
    queryClient
      .getQueriesData<Pages>({ queryKey: challengeKeys.lists(slug) })
      .flatMap(([, list]) => list?.pages.flatMap((page) => page.items) ?? [])
      .find((item) => item.slug === challenge)
  );
}

type Changes = Readonly<{
  detail: (challenge: ChallengeResponse) => Partial<ChallengeResponse>;
  item: (challenge: ChallengeSummary) => Partial<ChallengeSummary>;
  page?: (page: ChallengePage) => Partial<ChallengePage>;
}>;

/** Changes the detail and the line of every list. */
function patch(queryClient: QueryClient, { slug, challenge }: ChallengeTarget, { detail, item, page }: Changes) {
  queryClient.setQueryData<ChallengeResponse>(
    challengeKeys.detail(slug, challenge),
    (shown) => shown && { ...shown, ...detail(shown) },
  );
  queryClient.setQueriesData<Pages>(
    { queryKey: challengeKeys.lists(slug) },
    (list) =>
      list && {
        ...list,
        pages: list.pages.map((shown) => ({
          ...shown,
          ...page?.(shown),
          items: shown.items.map((line) => (line.slug === challenge ? { ...line, ...item(line) } : line)),
        })),
      },
  );
}

/** One thing of a challenge that a click changes. */
type Field<V, T> = Readonly<{
  send: (vars: V) => Promise<ChallengeResponse>;
  /** Names it: two changes of the same one follow each other. */
  name: (vars: V) => string;
  /** What it becomes. */
  next: (vars: V) => T;
  /**
   * What the cache says it is. Nothing for a challenge the cache does not have.
   * `doubt` is the answer when the cache cannot tell.
   */
  read: (queryClient: QueryClient, vars: V, doubt?: T) => T | undefined;
  write: (queryClient: QueryClient, vars: V, from: T, to: T) => void;
  same: (a: T, b: T) => boolean;
}>;

/** `before` is what a refusal goes back to. */
type Undo<T> = { name: string; before: T | undefined };

/**
 * A change shown before the server answers, and taken back if it refuses.
 *
 * - The requests leave one at a time, in the order of the clicks.
 * - A refusal takes back its own change alone, and only if it still shows: not
 *   a later click, nor what another write answered meanwhile.
 * - Nothing is set from the answer. It may come after the one of a later
 *   write, a solve for instance, and would bring the former status back.
 * - The last one reads the challenge, its history and the lists again.
 */
function useOptimisticChange<V extends ChallengeTarget, T>({ send, name, next, read, write, same }: Field<V, T>) {
  const queryClient = useQueryClient();
  return useMutation({
    mutationKey: OPTIMISTIC_KEY,
    scope: { id: OPTIMISTIC_KEY.join(".") },
    mutationFn: send,
    onMutate: async (vars): Promise<Undo<T>> => {
      // A read under way would bring back what this replaces.
      await Promise.all([
        queryClient.cancelQueries({ queryKey: challengeKeys.lists(vars.slug) }),
        queryClient.cancelQueries({ queryKey: challengeKeys.detail(vars.slug, vars.challenge), exact: true }),
      ]);
      const before = read(queryClient, vars);
      if (before !== undefined) write(queryClient, vars, before, next(vars));
      return { name: name(vars), before };
    },
    onError: (_error, vars, undo) => {
      if (undo?.before === undefined) return;
      // The next change of the same thing started from this one, which never was.
      const following = optimisticChanges(queryClient, vars.slug, vars.challenge)
        .map(({ state }) => state.context as Undo<T> | undefined)
        .find((later) => later !== undefined && later !== undo && later.name === undo.name);
      if (following) {
        following.before = undo.before;
        return;
      }
      const now = read(queryClient, vars, next(vars));
      if (now !== undefined && same(now, next(vars))) write(queryClient, vars, now, undo.before);
    },
    // Not waited for, or the next click would only leave once they are read.
    onSettled: (_answer, _error, vars) => void refreshChallenge(queryClient, vars, 1),
  });
}

const STATUS: Field<ChallengeTarget & { status: OpenStatus }, ChallengeStatus> = {
  send: ({ slug, challenge, status }) => setChallengeStatus(slug, challenge, status),
  name: () => "status",
  next: ({ status }) => status,
  read: (queryClient, target) => known(queryClient, target)?.status,
  write: (queryClient, target, from, to) => {
    if (from === to) return;
    patch(queryClient, target, {
      detail: () => ({ status: to }),
      item: () => ({ status: to }),
      page: ({ counts }) => ({
        counts: counts && { ...counts, [from]: Math.max(0, counts[from] - 1), [to]: counts[to] + 1 },
      }),
    });
  },
  same: (a, b) => a === b,
};

/**
 * Changes the status at once in the detail, the lists and their counts. In a
 * list filtered by status, the line stays until the list is read again.
 */
export function useSetChallengeStatus() {
  return useOptimisticChange(STATUS);
}

/** Someone assigned, `null` for nobody. Only an id when a list counts them without a name. */
type Assignee = Pick<Person, "user_id"> & Partial<ChallengeAssignee>;

/** The rest of the field, the same whether someone is assigned or no longer is. */
function assigneeField<V extends ChallengeTarget>(userId: (vars: V) => string) {
  return {
    name: (vars: V) => `assignee ${userId(vars)}`,
    write: (queryClient: QueryClient, vars: V, from: Assignee | null, to: Assignee | null) => {
      if ((from === null) === (to === null)) return;
      const without = (list: readonly ChallengeAssignee[]) => list.filter((one) => one.user_id !== userId(vars));
      // In the order of the API, so that one put back finds their place again.
      const change = (list: readonly ChallengeAssignee[]) =>
        to?.handle === undefined
          ? without(list)
          : [...without(list), to as ChallengeAssignee].sort(
              (a, b) => Date.parse(a.assigned_at) - Date.parse(b.assigned_at),
            );
      patch(queryClient, vars, {
        detail: ({ assignees }) => ({ assignees: change(assignees) }),
        item: ({ assignees, assignee_count }) => ({
          assignees: change(assignees).slice(0, ASSIGNEES_IN_A_LIST),
          assignee_count: Math.max(0, assignee_count + (to ? 1 : -1)),
        }),
      });
    },
    same: (a: Assignee | null, b: Assignee | null) => a?.user_id === b?.user_id,
  };
}

/** Whether `id` is assigned. The cache cannot tell when it only has a list that does not name everyone. */
function readAssignee(queryClient: QueryClient, target: ChallengeTarget, id: string, doubt: Assignee | null) {
  const challenge = known(queryClient, target);
  if (!challenge) return undefined;
  const named: Assignee | undefined = challenge.assignees.find(({ user_id }) => user_id === id);
  if (named) return named;
  const all = !("assignee_count" in challenge) || challenge.assignee_count <= challenge.assignees.length;
  return all ? null : doubt;
}

/** Only what an assignee has: a member of the workspace has more, which must not stay in the cache. */
const toAssignee = ({ user_id, handle, first_name, last_name, avatar_version }: Person): ChallengeAssignee => ({
  user_id,
  handle,
  first_name,
  last_name,
  avatar_version,
  assigned_at: new Date().toISOString(),
});

const ASSIGN: Field<ChallengeTarget & { person: Person }, Assignee | null> = {
  ...assigneeField(({ person }) => person.user_id),
  send: ({ slug, challenge, person }) => assignChallenge(slug, challenge, person.user_id),
  next: ({ person }) => toAssignee(person),
  read: (queryClient, vars, doubt = null) => readAssignee(queryClient, vars, vars.person.user_id, doubt),
};

/** Shows the person at once in the detail and the lists, which name five of them at most and count them all. */
export function useAssign() {
  return useOptimisticChange(ASSIGN);
}

const UNASSIGN: Field<ChallengeTarget & { userId: string }, Assignee | null> = {
  ...assigneeField(({ userId }) => userId),
  send: ({ slug, challenge, userId }) => unassignChallenge(slug, challenge, userId),
  next: () => null,
  read: (queryClient, vars, doubt = { user_id: vars.userId }) =>
    readAssignee(queryClient, vars, vars.userId, doubt),
};

/** Takes the person out at once, as `useAssign` adds one. */
export function useUnassign() {
  return useOptimisticChange(UNASSIGN);
}
