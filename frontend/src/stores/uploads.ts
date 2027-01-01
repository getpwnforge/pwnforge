// src/stores/uploads.ts
import type { QueryClient } from "@tanstack/react-query";
import { create } from "zustand";

import { challengeKeys, uploadAttachment } from "@/api/challenges";
import { workspaceKeys } from "@/api/workspaces";
import { toApiError } from "@/lib/api-error";
import type { AttachmentResponse, StorageResponse } from "@/lib/api/types";
import { refreshFiles, type ChallengeTarget } from "@/lib/challenge-cache";
import { onSessionEnd } from "@/lib/session-end";
import { withStallLimit } from "@/lib/transfer";

/** The server's own limit for one file. */
export const MAX_FILE_BYTES = 50 * 1024 * 1024;
/** What the server takes at once from one account. */
export const UPLOADS_AT_ONCE = 2;
/** How many times an upload is sent again after a 503: 1, 2, then 4 seconds later. */
export const MAX_RETRIES = 3;
/** While the account's other uploads, in another tab, leave no room. */
export const BUSY_RETRY_MS = 10_000;
export const BUSY_LIMIT_MS = 10 * 60_000;

/**
 * - `queued`: behind the others of this tab.
 * - `waiting`: refused for now, sent again by itself. `errorCode` says why.
 * - `failed`: over, `errorCode` says why. Only `retryUpload` sends it again.
 */
export type UploadStatus = "queued" | "sending" | "waiting" | "done" | "failed" | "canceled";

export type Upload = Readonly<
  ChallengeTarget & {
    id: string;
    name: string;
    size: number;
    /** The bytes sent. Back to 0 each time the file is sent again. */
    sent: number;
    status: UploadStatus;
    /** The tries after a 503, out of `MAX_RETRIES`. */
    retries: number;
    /** Ready for `errors:api.<code>`. */
    errorCode: string | null;
  }
>;

/** The uploads of this tab, whatever their challenge: one goes on when its page is left. */
export const useUploadStore = create<{ uploads: readonly Upload[] }>(() => ({ uploads: [] }));

/** What an upload needs and no page does. */
type Job = {
  /** Let go once it is stored. */
  file: File | null;
  queryClient: QueryClient;
  abort?: AbortController;
  timer?: ReturnType<typeof setTimeout>;
  /** When it was last sent. */
  startedAt: number;
  /** What it became, and when. */
  stored?: { id: string; at: number };
  /** When the server first had no room for it. */
  busySince?: number;
};
const jobs = new Map<string, Job>();
let lastId = 0;

const all = () => useUploadStore.getState().uploads;
const find = (id: string) => all().find((upload) => upload.id === id);
/** An upload the server may be holding a place for, or that will ask for one by itself. */
const isActive = ({ status }: Upload) => status === "queued" || status === "sending" || status === "waiting";

function askBeforeClosing(event: BeforeUnloadEvent) {
  event.preventDefault();
}

function setUploads(uploads: readonly Upload[]) {
  useUploadStore.setState({ uploads });
  // Only while there is something to lose: it keeps the page out of the browser's back cache.
  if (uploads.some(isActive)) window.addEventListener("beforeunload", askBeforeClosing);
  else window.removeEventListener("beforeunload", askBeforeClosing);
}

function patch(id: string, change: Partial<Upload>) {
  setUploads(all().map((upload) => (upload.id === id ? { ...upload, ...change } : upload)));
}

/**
 * The space left in the workspace once everything ahead of `id` is stored, or
 * null while it is unknown. `used_bytes` counts an upload from its first byte:
 * those sent before it was read are in it, the others are not.
 */
function bytesLeft(slug: string, queryClient: QueryClient, id?: string): number | null {
  const state = queryClient.getQueryState<StorageResponse>(workspaceKeys.storage(slug));
  if (!state?.data) return null;
  let left = state.data.limit_bytes - state.data.used_bytes;
  for (const upload of all()) {
    if (upload.slug !== slug || upload.id === id) continue;
    const { status, size } = upload;
    const sentSince = (jobs.get(upload.id)?.startedAt ?? 0) >= state.dataUpdatedAt;
    const coming = status === "queued" || status === "waiting";
    if (coming || ((status === "sending" || status === "done") && sentSince)) left -= size;
  }
  return left;
}

/**
 * How many files the challenge may still get once everything ahead of `id` is
 * stored, or null while its files or the limit are unknown. The list holds the
 * files once stored: an upload under way is not in it yet.
 */
function filesLeft({ slug, challenge }: ChallengeTarget, queryClient: QueryClient, id?: string): number | null {
  const limit = queryClient.getQueryData<StorageResponse>(workspaceKeys.storage(slug))?.files_per_challenge;
  const state = queryClient.getQueryState<AttachmentResponse[]>(challengeKeys.attachments(slug, challenge));
  if (limit === undefined || !state?.data) return null;
  const listed = state.data;
  const ahead = all().filter((upload) => {
    if (upload.slug !== slug || upload.challenge !== challenge || upload.id === id) return false;
    const stored = jobs.get(upload.id)?.stored;
    // Stored since the list was read. One that is no longer in a later list was deleted.
    if (stored) return stored.at >= state.dataUpdatedAt && !listed.some((file) => file.id === stored.id);
    return isActive(upload);
  });
  return limit - listed.length - ahead.length;
}

/** Why the server would refuse the file, known before a byte of it is sent. In the order of its own checks. */
function refusal(target: ChallengeTarget, file: File, queryClient: QueryClient, id?: string): string | null {
  const { slug, challenge } = target;
  if (file.size > MAX_FILE_BYTES) return "attachment_too_large";
  // Someone may have made room since. What was read is read again, for a retry.
  const files = filesLeft(target, queryClient, id);
  if (files !== null && files < 1) {
    void queryClient.invalidateQueries({ queryKey: challengeKeys.attachments(slug, challenge) });
    return "attachment_limit_reached";
  }
  const left = bytesLeft(slug, queryClient, id);
  if (left !== null && file.size > left) {
    void queryClient.invalidateQueries({ queryKey: workspaceKeys.storage(slug) });
    return "workspace_quota_exceeded";
  }
  return null;
}

/** Queues files for a challenge. One the server would refuse is there too, as `failed`. */
export function addUploads(
  target: ChallengeTarget,
  files: readonly File[],
  queryClient: QueryClient,
): void {
  const { slug, challenge } = target;
  for (const file of files) {
    const errorCode = refusal(target, file, queryClient);
    // Not `randomUUID`, which a page served over plain HTTP does not have.
    const id = `upload-${++lastId}`;
    jobs.set(id, { file, queryClient, startedAt: 0 });
    const { name, size } = file;
    const status = errorCode ? "failed" : "queued";
    setUploads([...all(), { id, slug, challenge, name, size, sent: 0, status, retries: 0, errorCode }]);
  }
  sendNext();
}

/** One waiting keeps its place, or each in the queue would go and be refused in turn. */
function sendNext(): void {
  const taken = all().filter(({ status }) => status === "sending" || status === "waiting").length;
  const next = all().filter(({ status }) => status === "queued");
  for (const { id } of next.slice(0, Math.max(0, UPLOADS_AT_ONCE - taken))) void send(id);
}

async function send(id: string): Promise<void> {
  const upload = find(id);
  const job = jobs.get(id);
  if (!upload || !job?.file) return;
  const { file } = job;
  const abort = new AbortController();
  job.abort = abort;
  job.startedAt = Date.now();
  patch(id, { status: "sending", sent: 0, errorCode: null });
  try {
    const { id: storedId } = await withStallLimit((wire) => uploadAttachment(upload.slug, upload.challenge, file, wire), {
      size: file.size,
      signal: abort.signal,
      onProgress: (sent) => patch(id, { sent: Math.min(sent, file.size) }),
    });
    job.file = null;
    job.stored = { id: storedId, at: Date.now() };
    patch(id, { status: "done", sent: file.size });
  } catch (raw) {
    // Canceled, dismissed or signed out: whoever did it has seen to the rest.
    if (abort.signal.aborted) return;
    const error = toApiError(raw);
    const wait = waitBefore(error.status, error.code, upload, job);
    if (wait !== null) {
      const retries = upload.retries + (error.status === 503 ? 1 : 0);
      patch(id, { status: "waiting", sent: 0, retries, errorCode: error.code });
      job.timer = setTimeout(() => void send(id), wait);
      return;
    }
    patch(id, { status: "failed", errorCode: error.code });
  }
  ended(upload, job);
}

/**
 * How long until the file may be sent again by itself, or null if it may not.
 *
 * Only after the two refusals that say nothing was stored. When the line was
 * cut, or a proxy gave up on the server, the file may be there, and sending it
 * again would make two.
 */
function waitBefore(status: number | null, code: string, { retries }: Upload, job: Job): number | null {
  if (status === 503) return retries < MAX_RETRIES ? 1_000 * 2 ** retries : null;
  if (code !== "too_many_transfers") return null;
  job.busySince ??= Date.now();
  return Date.now() + BUSY_RETRY_MS - job.busySince <= BUSY_LIMIT_MS ? BUSY_RETRY_MS : null;
}

/** The place goes to the next. What is shown is read again even after a failure: the file may be there. */
function ended(target: ChallengeTarget, { queryClient }: Job) {
  sendNext();
  void refreshFiles(queryClient, target);
}

function stop(id: string): void {
  const job = jobs.get(id);
  clearTimeout(job?.timer);
  job?.abort?.abort();
}

/** Stops an upload that is not over. */
export function cancelUpload(id: string): void {
  const upload = find(id);
  const job = jobs.get(id);
  if (!upload || !job || !isActive(upload)) return;
  stop(id);
  job.file = null;
  patch(id, { status: "canceled" });
  if (upload.status === "sending") ended(upload, job);
  else sendNext();
}

/** Sends a failed upload again, from its first byte, with every check and every try anew. */
export function retryUpload(id: string): void {
  const upload = find(id);
  const job = jobs.get(id);
  if (upload?.status !== "failed" || !job?.file) return;
  job.busySince = undefined;
  const errorCode = refusal(upload, job.file, job.queryClient, id);
  patch(id, { status: errorCode ? "failed" : "queued", sent: 0, retries: 0, errorCode });
  sendNext();
}

/** Takes an upload out of the list, stopped if it was not over. */
export function dismissUpload(id: string): void {
  cancelUpload(id);
  jobs.delete(id);
  setUploads(all().filter((upload) => upload.id !== id));
}

// Nothing leaves under the next account, which does not see the names either.
onSessionEnd(() => {
  for (const id of jobs.keys()) stop(id);
  jobs.clear();
  setUploads([]);
});
