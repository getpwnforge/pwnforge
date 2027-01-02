// src/lib/challenge-display.ts
import { avatarUrl } from "@/lib/avatar";
import type {
  AccentColor,
  CategoryResponse,
  ChallengeCounts,
  ChallengeStatus,
  ChallengeSummary,
  Person,
} from "@/lib/api/types";
import { displayName } from "@/lib/display-name";
import { WS_COLORS } from "@/lib/ws-color";

/** A person as `UserAvatar` and `UserAvatarGroup` take one. */
export function toAvatar(person: Person): { id: string; name: string; src: string | null } {
  return {
    id: person.user_id,
    name: displayName(person),
    src: avatarUrl("users", person.user_id, person.avatar_version, 64),
  };
}

/**
 * The colour of a category, out of `GET /categories`. Nothing for a category
 * the list does not have, or a colour this build does not know: the name goes
 * into a style, so only one of the palette ever does.
 */
export function categoryColor(categories: readonly CategoryResponse[], slug: string): AccentColor | undefined {
  const color = categories.find((category) => category.slug === slug)?.color;
  return WS_COLORS.find((known) => known === color);
}

/** How many challenges a workspace has, whatever their status. None before the list is read. */
export const totalOf = (counts: ChallengeCounts | null | undefined): number =>
  counts ? counts.todo + counts.in_progress + counts.blocked + counts.solved : 0;

/** The columns of the board, out of the list the table shows, in its order. */
export function groupByStatus(
  items: readonly ChallengeSummary[],
): Record<ChallengeStatus, ChallengeSummary[]> {
  const columns: Record<ChallengeStatus, ChallengeSummary[]> = {
    todo: [],
    in_progress: [],
    blocked: [],
    solved: [],
  };
  for (const item of items) columns[item.status].push(item);
  return columns;
}
