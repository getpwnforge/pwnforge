// src/api/challenges.ts
import { segment, withCursor } from "@/api/paths";
import { workspaceKeys } from "@/api/workspaces";
import { api } from "@/lib/api";
import { ApiError, readBlobError, toApiError } from "@/lib/api-error";
import type {
  AttachmentResponse,
  ChallengeHistoryPage,
  ChallengePage,
  ChallengeResponse,
  ChallengeSearchInput,
  CreateChallengeInput,
  CreateNoteInput,
  NotePage,
  NoteResponse,
  OpenStatus,
  RevealedFlag,
  UpdateChallengeInput,
  UpdateNoteInput,
} from "@/lib/api/types";
import type { ChallengeFilters } from "@/lib/challenge-filters";
import type { Wire } from "@/lib/transfer";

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

/** A new challenge, always `todo`. */
export async function createChallenge(slug: string, body: CreateChallengeInput): Promise<ChallengeResponse> {
  const { data } = await api.post<ChallengeResponse>(root(slug), body);
  return data;
}

/** Changes what describes the challenge. Its slug stays, even under a new name. */
export async function updateChallenge(
  slug: string,
  challenge: string,
  patch: UpdateChallengeInput,
): Promise<ChallengeResponse> {
  const { data } = await api.patch<ChallengeResponse>(one(slug, challenge), patch);
  return data;
}

/** Deletes the challenge with its notes and its files. */
export async function deleteChallenge(slug: string, challenge: string): Promise<void> {
  await api.delete(one(slug, challenge));
}

/** Moves the challenge to a status other than `solved`. */
export async function setChallengeStatus(
  slug: string,
  challenge: string,
  status: OpenStatus,
): Promise<ChallengeResponse> {
  const { data } = await api.patch<ChallengeResponse>(`${one(slug, challenge)}/status`, { status });
  return data;
}

/** Takes the solve back: the flag goes, and the challenge is in progress again. */
export async function unsolveChallenge(slug: string, challenge: string): Promise<ChallengeResponse> {
  const { data } = await api.delete<ChallengeResponse>(`${one(slug, challenge)}/solve`);
  return data;
}

/** Assigns a member. Nothing changes if they already are. */
export async function assignChallenge(slug: string, challenge: string, userId: string): Promise<ChallengeResponse> {
  const { data } = await api.post<ChallengeResponse>(`${one(slug, challenge)}/assignees/${segment(userId)}`);
  return data;
}

/** Nothing changes if they were not assigned. */
export async function unassignChallenge(slug: string, challenge: string, userId: string): Promise<ChallengeResponse> {
  const { data } = await api.delete<ChallengeResponse>(`${one(slug, challenge)}/assignees/${segment(userId)}`);
  return data;
}

/** Replaces all the tags of the challenge. */
export async function setChallengeTags(
  slug: string,
  challenge: string,
  tagIds: readonly string[],
): Promise<ChallengeResponse> {
  const { data } = await api.patch<ChallengeResponse>(`${one(slug, challenge)}/tags`, { tag_ids: tagIds });
  return data;
}

/** A new note of the caller, at revision 1. */
export async function createNote(slug: string, challenge: string, body: CreateNoteInput): Promise<NoteResponse> {
  const { data } = await api.post<NoteResponse>(`${one(slug, challenge)}/notes`, body);
  return data;
}

/**
 * Changes a note from the revision it was read at. Refused as `stale_revision`
 * if it has changed since.
 */
export async function updateNote(
  slug: string,
  challenge: string,
  id: string,
  patch: UpdateNoteInput,
): Promise<NoteResponse> {
  const { data } = await api.patch<NoteResponse>(`${one(slug, challenge)}/notes/${segment(id)}`, patch);
  return data;
}

export async function deleteNote(slug: string, challenge: string, id: string): Promise<void> {
  await api.delete(`${one(slug, challenge)}/notes/${segment(id)}`);
}

/** Replaces all the tags of the note. Its revision stays: a draft under way is not in conflict. */
export async function setNoteTags(
  slug: string,
  challenge: string,
  id: string,
  tagIds: readonly string[],
): Promise<NoteResponse> {
  const { data } = await api.patch<NoteResponse>(`${one(slug, challenge)}/notes/${segment(id)}/tags`, {
    tag_ids: tagIds,
  });
  return data;
}

/**
 * Adds a file, sent as it is. `wire` comes from `withStallLimit`: nothing else
 * bounds the wait. The queue of `stores/uploads` is the one to call it.
 */
export async function uploadAttachment(
  slug: string,
  challenge: string,
  file: File,
  { signal, onProgress }: Wire,
): Promise<AttachmentResponse> {
  const { data } = await api.post<AttachmentResponse>(`${one(slug, challenge)}/attachments`, file, {
    headers: {
      "Content-Type": "application/octet-stream",
      // Half a surrogate pair, which a name on disk may hold, cannot be encoded.
      "X-Filename": encodeURIComponent(file.name.replace(/\p{Surrogate}/gu, "\uFFFD")),
    },
    signal,
    onUploadProgress: ({ loaded }) => onProgress(loaded),
  });
  return data;
}

/** The bytes of a file. `wire` comes from `withStallLimit`: nothing else bounds the wait. */
export async function downloadAttachment(
  slug: string,
  challenge: string,
  id: string,
  { signal, onProgress }: Wire,
): Promise<Blob> {
  try {
    const { data } = await api.get<Blob>(`${one(slug, challenge)}/attachments/${segment(id)}`, {
      responseType: "blob",
      signal,
      onDownloadProgress: ({ loaded }) => onProgress(loaded),
    });
    return data;
  } catch (error) {
    throw await readBlobError(error);
  }
}

export async function deleteAttachment(slug: string, challenge: string, id: string): Promise<void> {
  await api.delete(`${one(slug, challenge)}/attachments/${segment(id)}`);
}

/**
 * The same error without the request it came from: axios keeps there the body
 * sent and the answer, and one line that logs the error would print the flag.
 */
async function withoutCause<T>(call: Promise<T>): Promise<T> {
  try {
    return await call;
  } catch (raw) {
    const { code, status, fields, retryAfterSecs } = toApiError(raw);
    throw new ApiError(code, status, { fields, retryAfterSecs });
  }
}

// The three calls below carry a flag. Only `useFlagReveal` and `useFlags` use
// them: a query or a mutation would keep the flag in its cache.

/** Marks the challenge as solved by the caller, with its flag if any. */
export async function solveChallenge(
  slug: string,
  challenge: string,
  flag: string | null,
): Promise<ChallengeResponse> {
  const { data } = await withoutCause(api.post<ChallengeResponse>(`${one(slug, challenge)}/solve`, { flag }));
  return data;
}

/** Replaces the flag of a solved challenge. `null` erases it, and so does a blank text. */
export async function setFlag(slug: string, challenge: string, flag: string | null): Promise<ChallengeResponse> {
  const { data } = await withoutCause(api.patch<ChallengeResponse>(`${one(slug, challenge)}/flag`, { flag }));
  return data;
}

/** The flag in clear. The API writes down who asked, each time. */
export async function revealFlag(slug: string, challenge: string): Promise<string> {
  const { data } = await withoutCause(api.post<RevealedFlag>(`${one(slug, challenge)}/flag/reveal`));
  return data.flag;
}
