// src/lib/pages.ts

/** Where the next page starts. `null` for the first one. */
export type Cursor = string | null;

/** What `getNextPageParam` expects: nothing once the API gives no cursor. */
export const nextCursor = (page: { next_cursor?: string | null }): string | undefined =>
  page.next_cursor ?? undefined;

/** Each item once, where it came first: one that moved between two reads is on both pages. */
export function uniqueById<T extends { id: string }>(items: readonly T[]): T[] {
  const seen = new Set<string>();
  return items.filter(({ id }) => !seen.has(id) && seen.add(id));
}
