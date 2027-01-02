import type { NoteKind } from "@/lib/api/types";

/** In the order of the work: what was seen, what to try, what was found. `satisfies` refuses an unknown one. */
export const NOTE_KINDS = [
  "analysis",
  "idea",
  "plan",
  "gotcha",
  "finding",
  "reference",
  "other",
] as const satisfies readonly NoteKind[];
