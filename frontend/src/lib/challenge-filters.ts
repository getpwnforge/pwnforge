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
    ...(hasText(filters) && { q: filters.text.trim().replaceAll(/\s+/gu, ' ') }),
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

export const CHALLENGE_STATUSES = [
  "todo",
  "in_progress",
  "blocked",
  "solved",
] as const satisfies readonly ChallengeStatus[];
export const DIFFICULTY_FILTERS = [
  "easy",
  "medium",
  "hard",
  "insane",
  "none",
] as const satisfies readonly DifficultyFilter[];
export const CHALLENGE_SORTS = [
  "created_at",
  "updated_at",
  "name",
  "points",
  "difficulty",
] as const satisfies readonly ChallengeSort[];
export const SORT_ORDERS = ["desc", "asc"] as const satisfies readonly SortOrder[];

// As `ChallengeSearchInput` and `SearchText` in the backend.
const MAX_CATEGORIES = 50;
export const MAX_TAGS = 10;
const MAX_TEXT_CHARS = 64;
const MAX_TEXT_WORDS = 4;
const CATEGORY = /^[a-z][a-z0-9-]{0,31}$/;
const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;

/** Why the API would refuse a text, as its own error codes: see `fieldErrorKey`. */
export type TextError = "length" | "too_many_words" | "nul_character";

export function checkText(text: string): TextError | null {
  const words = text.split(/\s+/u).filter(Boolean);
  if (text.includes("\0")) return "nul_character";
  // Code points, as the backend counts: an emoji is one.
  if ([...words.join(" ")].length > MAX_TEXT_CHARS) return "length";
  return words.length > MAX_TEXT_WORDS ? "too_many_words" : null;
}

// One order for the same choice: one address, and one entry in the cache.
// Hence a fixed locale below: that of the browser would change the order.
const among = <T extends string>(known: readonly T[], values: string[]): T[] =>
  known.filter((value) => values.includes(value));
const shaped = (shape: RegExp, values: string[], max: number): string[] =>
  [...new Set(values.map((value) => value.toLowerCase()))]
    .filter((value) => shape.test(value))
    .sort((a, b) => a.localeCompare(b, "en"))
    .slice(0, max);

const fragmentOf = (hash: string) => new URLSearchParams(hash.replace(/^#/, ""));

/**
 * The filters an address holds. Anyone can write one: what the API would
 * refuse is left out, without an error. The text comes as it is, for the field
 * to show it: `checkText` says whether it can be sent.
 */
export function readFilters(search: string, hash: string): ChallengeFilters {
  const params = new URLSearchParams(search);
  const assignee = params.get("assignee")?.toLowerCase() ?? "";
  return {
    text: fragmentOf(hash).get("q") ?? "",
    categories: shaped(CATEGORY, params.getAll("category"), MAX_CATEGORIES),
    statuses: among(CHALLENGE_STATUSES, params.getAll("status")),
    difficulties: among(DIFFICULTY_FILTERS, params.getAll("difficulty")),
    assignee: ["me", "none"].includes(assignee) || UUID.test(assignee) ? assignee : null,
    tagIds: shaped(UUID, params.getAll("tag"), MAX_TAGS),
    sort: among(CHALLENGE_SORTS, params.getAll("sort"))[0] ?? NO_FILTERS.sort,
    order: among(SORT_ORDERS, params.getAll("order"))[0] ?? NO_FILTERS.order,
  };
}

const PARAMS = ["category", "status", "difficulty", "assignee", "tag", "sort", "order"];

/**
 * The address with these filters in place of its own, its other parameters
 * kept. The text goes after the `#`, which a browser sends to no server: what
 * is searched may be a piece of a flag, and must not reach an access log.
 */
export function writeFilters(
  filters: ChallengeFilters,
  { search, hash }: { search: string; hash: string },
): { search: string; hash: string } {
  const params = new URLSearchParams(search);
  for (const name of PARAMS) params.delete(name);
  for (const value of filters.categories) params.append("category", value);
  for (const value of filters.statuses) params.append("status", value);
  for (const value of filters.difficulties) params.append("difficulty", value);
  if (filters.assignee) params.set("assignee", filters.assignee);
  for (const value of filters.tagIds) params.append("tag", value);
  if (filters.sort !== NO_FILTERS.sort) params.set("sort", filters.sort);
  if (filters.order !== NO_FILTERS.order) params.set("order", filters.order);

  const fragment = fragmentOf(hash);
  if (hasText(filters)) fragment.set("q", filters.text);
  else fragment.delete("q");
  const query = params.toString();
  const text = fragment.toString();
  return { search: query && `?${query}`, hash: text && `#${text}` };
}

/** How many choices are made, without the text or the sort. */
export function countFilters(filters: ChallengeFilters): number {
  const { categories, statuses, difficulties, tagIds, assignee } = filters;
  return [categories, statuses, difficulties, tagIds].flat().length + (assignee ? 1 : 0);
}

/** `values` with `value` taken out if it was there, added if it was not. */
export const toggled = <T>(values: readonly T[], value: T): T[] =>
  values.includes(value) ? values.filter((other) => other !== value) : [...values, value];
