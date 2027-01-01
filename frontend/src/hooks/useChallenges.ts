// src/hooks/useChallenges.ts
import {
  partialMatchKey,
  skipToken,
  useInfiniteQuery,
  useQuery,
  type InfiniteData,
} from "@tanstack/react-query";

import {
  challengeKeys,
  getChallenge,
  getNote,
  listAttachments,
  listChallengeActivity,
  listNotes,
  searchChallenges,
} from "@/api/challenges";
import type {
  CategoryCounts,
  ChallengeCounts,
  ChallengeHistoryPage,
  ChallengePage,
  ChallengeSummary,
  NotePage,
} from "@/lib/api/types";
import { hasText, toSearchInput, type ChallengeFilters } from "@/lib/challenge-filters";
import { nextCursor, uniqueById, type Cursor } from "@/lib/pages";
import { retryUnlessNotFound } from "@/lib/query-client";
import { SearchDropped, searchGate, type SearchOrigin } from "@/lib/search-gate";

/** The pages loaded so far, as one list. */
export type ChallengeList = Readonly<{
  items: ChallengeSummary[];
  /** Of the whole workspace, whatever the filters. */
  counts: ChallengeCounts | null;
  /** The same by category. A category without a challenge is absent. */
  categoryCounts: CategoryCounts[];
}>;

const toList = ({ pages }: InfiniteData<ChallengePage, Cursor>): ChallengeList => ({
  items: uniqueById(pages.flatMap((page) => page.items)),
  counts: pages[0]?.counts ?? null,
  categoryCounts: pages[0]?.category_counts ?? [],
});

/** A search another one replaced is sent again, if its list is still on screen. */
const retrySearch = (failures: number, error: Error) =>
  error instanceof SearchDropped ? failures < 3 : retryUnlessNotFound(failures, error);

/**
 * The challenges of a workspace, for the table as for the board: `groupByStatus`
 * splits the same list. While other filters load, the list on screen stays and
 * `isPlaceholderData` is true.
 *
 * With a text, the request waits for its turn in `searchGate`. Say `palette`
 * as `origin` for a second place where a text is typed. Without one, it leaves
 * at once: the API counts only the searches with a text.
 */
export function useChallenges(
  slug: string | undefined,
  filters: ChallengeFilters,
  { origin = "list" }: { origin?: SearchOrigin } = {},
) {
  return useInfiniteQuery({
    queryKey: challengeKeys.list(slug ?? "", filters),
    queryFn: slug
      ? ({ pageParam, signal }: { pageParam: Cursor; signal: AbortSignal }) => {
          const body = toSearchInput(filters, pageParam);
          return hasText(filters)
            ? searchGate.run(origin, (wire) => searchChallenges(slug, body, wire), signal)
            : searchChallenges(slug, body, signal);
        }
      : skipToken,
    initialPageParam: null as Cursor,
    getNextPageParam: nextCursor,
    select: toList,
    // Within the same workspace only: another one's challenges must not show.
    placeholderData: (previous, query) =>
      slug && query && partialMatchKey(query.queryKey, challengeKeys.lists(slug))
        ? previous
        : undefined,
    // A search is counted: 60 a minute. Coming back to the tab is not one.
    refetchOnWindowFocus: !hasText(filters),
    retry: retrySearch,
  });
}

/** One challenge, by its slug. */
export function useChallenge(slug: string | undefined, challenge: string | undefined) {
  return useQuery({
    queryKey: challengeKeys.detail(slug ?? "", challenge ?? ""),
    queryFn: slug && challenge ? () => getChallenge(slug, challenge) : skipToken,
    retry: retryUnlessNotFound,
  });
}

const toEvents = ({ pages }: InfiniteData<ChallengeHistoryPage, Cursor>) =>
  uniqueById(pages.flatMap((page) => page.items));

/** What happened to the challenge, last first. */
export function useChallengeActivity(slug: string | undefined, challenge: string | undefined) {
  return useInfiniteQuery({
    queryKey: challengeKeys.activity(slug ?? "", challenge ?? ""),
    queryFn:
      slug && challenge
        ? ({ pageParam }: { pageParam: Cursor }) => listChallengeActivity(slug, challenge, pageParam)
        : skipToken,
    initialPageParam: null as Cursor,
    getNextPageParam: nextCursor,
    select: toEvents,
    retry: retryUnlessNotFound,
  });
}

const toNotes = ({ pages }: InfiniteData<NotePage, Cursor>) =>
  uniqueById(pages.flatMap((page) => page.notes));

/** The notes of the challenge, last written first. */
export function useNotes(slug: string | undefined, challenge: string | undefined) {
  return useInfiniteQuery({
    queryKey: challengeKeys.notes(slug ?? "", challenge ?? ""),
    queryFn:
      slug && challenge
        ? ({ pageParam }: { pageParam: Cursor }) => listNotes(slug, challenge, pageParam)
        : skipToken,
    initialPageParam: null as Cursor,
    getNextPageParam: nextCursor,
    select: toNotes,
    retry: retryUnlessNotFound,
  });
}

/** One note, with its whole text. */
export function useNote(
  slug: string | undefined,
  challenge: string | undefined,
  id: string | undefined,
) {
  return useQuery({
    queryKey: challengeKeys.note(slug ?? "", challenge ?? "", id ?? ""),
    queryFn: slug && challenge && id ? () => getNote(slug, challenge, id) : skipToken,
    retry: retryUnlessNotFound,
  });
}

/** The files of the challenge. */
export function useAttachments(slug: string | undefined, challenge: string | undefined) {
  return useQuery({
    queryKey: challengeKeys.attachments(slug ?? "", challenge ?? ""),
    queryFn: slug && challenge ? () => listAttachments(slug, challenge) : skipToken,
    retry: retryUnlessNotFound,
  });
}
