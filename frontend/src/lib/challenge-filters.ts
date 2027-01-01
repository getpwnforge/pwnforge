// src/lib/challenge-filters.ts
import type {
  ChallengeSearchInput,
  ChallengeSort,
  ChallengeStatus,
  DifficultyFilter,
  SortOrder,
} from "@/lib/api/types";

/** What a list of challenges is asked for. */
export type ChallengeFilters = Readonly<{
  /** As typed. See `toSearchInput` for what is sent. */
  text: string;
  /** Slugs. */
  categories: readonly string[];
  statuses: readonly ChallengeStatus[];
  difficulties: readonly DifficultyFilter[];
  /** An account id, `me`, or `none` for the challenges nobody has. */
  assignee: string | null;
  tagIds: readonly string[];
  sort: ChallengeSort;
  order: SortOrder;
}>;

/** Every challenge, last created first: what the API does with an empty body. */
export const NO_FILTERS: ChallengeFilters = {
  text: "",
  categories: [],
  statuses: [],
  difficulties: [],
  assignee: null,
  tagIds: [],
  sort: "created_at",
  order: "desc",
};

/**
 * The most the API gives at once. The board and the table read the same list,
 * and most workspaces then hold in one page.
 */
const PAGE_SIZE = 100;

/** Whether the text holds a word. Without one, the API lists and does not search. */
export const hasText = ({ text }: Pick<ChallengeFilters, "text">) => text.trim() !== "";

/** The body of the search for one page of the list. */
export function toSearchInput(filters: ChallengeFilters, cursor: string | null): ChallengeSearchInput {
  return {
    ...(hasText(filters) && { q: filters.text.trim().split(/\s+/u).join(" ") }),
    categories: [...filters.categories],
    statuses: [...filters.statuses],
    difficulties: [...filters.difficulties],
    tag_ids: [...filters.tagIds],
    assignee: filters.assignee,
    sort: filters.sort,
    order: filters.order,
    limit: PAGE_SIZE,
    cursor,
  };
}
