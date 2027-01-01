// src/lib/challenge-display.ts
import { avatarUrl } from "@/lib/avatar";
import type { AccentColor, CategoryResponse, Person } from "@/lib/api/types";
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
