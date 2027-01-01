// src/api/challenges.ts
import { segment, withCursor } from "@/api/paths";
import { workspaceKeys } from "@/api/workspaces";
import { api } from "@/lib/api";
import type {
  AttachmentResponse,
  ChallengeHistoryPage,
  ChallengePage,
  ChallengeResponse,
  ChallengeSearchInput,
  NotePage,
  NoteResponse,
} from "@/lib/api/types";
import type { ChallengeFilters } from "@/lib/challenge-filters";

/**
 * Query keys for the challenges, all under `workspaceKeys.detail(slug)`:
 * leaving or deleting a workspace takes its challenges out of the cache.
 *
 * - `lists(slug)`: every list, whatever its filters.
 * - `list(slug, filters)`: `POST /workspaces/{slug}/challenges/search`.
 * - `detail(slug, challenge)`: `GET /workspaces/{slug}/challenges/{challenge}`.
 *   The four below are under it: say `exact` to reach the challenge alone.
 * - `activity`, `notes`, `note`, `attachments`: the routes of the same names.
 */
export const challengeKeys = {
  all: (slug: string) => [...workspaceKeys.detail(slug), "challenges"] as const,
  lists: (slug: string) => [...challengeKeys.all(slug), "list"] as const,
  list: (slug: string, filters: ChallengeFilters) => [...challengeKeys.lists(slug), filters] as const,
  detail: (slug: string, challenge: string) =>
    [...challengeKeys.all(slug), "detail", challenge] as const,
  activity: (slug: string, challenge: string) =>
    [...challengeKeys.detail(slug, challenge), "activity"] as const,
  notes: (slug: string, challenge: string) =>
    [...challengeKeys.detail(slug, challenge), "notes"] as const,
  note: (slug: string, challenge: string, id: string) =>
    [...challengeKeys.detail(slug, challenge), "note", id] as const,
  attachments: (slug: string, challenge: string) =>
    [...challengeKeys.detail(slug, challenge), "attachments"] as const,
};

const root = (slug: string) => `/workspaces/${segment(slug)}/challenges`;
const one = (slug: string, challenge: string) => `${root(slug)}/${segment(challenge)}`;

/** One page of the challenges, filtered. The counts come with the first page only, and ignore the filters. */
export async function searchChallenges(
  slug: string,
  body: ChallengeSearchInput,
  signal?: AbortSignal,
): Promise<ChallengePage> {
  const { data } = await api.post<ChallengePage>(`${root(slug)}/search`, body, { signal });
  return data;
}

/** One challenge, without its flag: `has_flag` says whether there is one. */
export async function getChallenge(slug: string, challenge: string): Promise<ChallengeResponse> {
  const { data } = await api.get<ChallengeResponse>(one(slug, challenge));
  return data;
}

/** What happened to the challenge, last first. */
export async function listChallengeActivity(
  slug: string,
  challenge: string,
  cursor: string | null,
): Promise<ChallengeHistoryPage> {
  const { data } = await api.get<ChallengeHistoryPage>(
    withCursor(`${one(slug, challenge)}/activity`, cursor),
  );
  return data;
}

/** The notes of the challenge, last written first, with the start of their text. */
export async function listNotes(
  slug: string,
  challenge: string,
  cursor: string | null,
): Promise<NotePage> {
  const { data } = await api.get<NotePage>(withCursor(`${one(slug, challenge)}/notes`, cursor));
  return data;
}

/** One note, with its whole text. */
export async function getNote(slug: string, challenge: string, id: string): Promise<NoteResponse> {
  const { data } = await api.get<NoteResponse>(`${one(slug, challenge)}/notes/${segment(id)}`);
  return data;
}

/** The files of the challenge, without their content. */
export async function listAttachments(slug: string, challenge: string): Promise<AttachmentResponse[]> {
  const { data } = await api.get<AttachmentResponse[]>(`${one(slug, challenge)}/attachments`);
  return data;
}
