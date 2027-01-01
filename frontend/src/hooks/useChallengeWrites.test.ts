// src/hooks/useChallengeWrites.test.ts
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { challengeKeys } from "@/api/challenges";
import { useDownloadAttachment, useSetNoteTags } from "@/hooks/useChallengeWrites";
import type { NoteResponse } from "@/lib/api/types";
import { refreshChallenge } from "@/lib/challenge-cache";
import * as save from "@/lib/save-file";
import { STALL_MS } from "@/lib/transfer";
import { attachmentResponse, noteResponse } from "@/test/api-fixtures";
import { fakeApi, type FakeRoute } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

const at = { slug: "ws", challenge: "heap-101" };
const file = attachmentResponse();
const ROUTE = `GET /workspaces/ws/challenges/heap-101/attachments/${file.id}`;

afterEach(() => void vi.useRealTimers());

describe("useDownloadAttachment", () => {
  function setup(route: FakeRoute) {
    const saved = vi.spyOn(save, "saveFile").mockImplementation(() => undefined);
    fakeApi({ [ROUTE]: route });
    const client = testQueryClient();
    const { result } = renderHook(() => useDownloadAttachment(), { wrapper: withClient(client) });
    return { saved, client, result };
  }

  it("asks for bytes, saves them under the file's name, and keeps none in the cache", async () => {
    const content = new Blob(["PK"]);
    let asked: unknown;
    const { saved, client, result } = setup((config) => {
      asked = config.responseType;
      return { status: 200, data: content };
    });
    await act(() => result.current.mutateAsync({ ...at, file }));
    expect(asked).toBe("blob");
    expect(saved.mock.calls).toEqual([[content, "chall.zip"]]);
    expect(client.getMutationCache().getAll()[0].state.data).toBeUndefined();
  });

  it("says why the API refused, though the refusal comes as a file", async () => {
    const refusal = new Blob([JSON.stringify({ error: "too_many_transfers" })], { type: "application/json" });
    const { saved, result } = setup({ status: 429, data: refusal });
    await act(() => result.current.mutateAsync({ ...at, file }).catch(() => undefined));
    await waitFor(() => expect(result.current.error).toMatchObject({ code: "too_many_transfers", status: 429 }));
    expect(saved).not.toHaveBeenCalled();
  });

  it("falls back on the status when a proxy answers a page", async () => {
    const { result } = setup({ status: 503, data: new Blob(["<html>"]) });
    await act(() => result.current.mutateAsync({ ...at, file }).catch(() => undefined));
    await waitFor(() => expect(result.current.error).toMatchObject({ code: "service_unavailable" }));
  });

  it("fails after a minute without a byte, and not before when they come", async () => {
    vi.useFakeTimers();
    const { saved, result } = setup(async ({ onDownloadProgress }) => {
      const report = onDownloadProgress as (event: { loaded: number }) => void;
      await new Promise((done) => setTimeout(done, STALL_MS - 1));
      report({ loaded: 1 });
      return new Promise(() => {});
    });
    act(() => result.current.mutate({ ...at, file }));
    await act(() => vi.advanceTimersByTimeAsync(2 * STALL_MS - 2));
    expect(result.current.isPending).toBe(true);
    await act(() => vi.advanceTimersByTimeAsync(2));
    expect(result.current.error).toMatchObject({ code: "transfer_stalled" });
    expect(saved).not.toHaveBeenCalled();
  });
});

it("a note answered late does not replace a later revision", async () => {
  const note = noteResponse();
  fakeApi({
    [`PATCH /workspaces/ws/challenges/heap-101/notes/${note.id}/tags`]: { status: 200, data: note },
  });
  const client = testQueryClient();
  const key = challengeKeys.note("ws", "heap-101", note.id);
  client.setQueryData(key, noteResponse({ revision: 2, body: "later" }));
  const { result } = renderHook(() => useSetNoteTags(), { wrapper: withClient(client) });
  await act(() => result.current.mutateAsync({ ...at, id: note.id, tagIds: [] }));
  expect(client.getQueryData<NoteResponse>(key)?.body).toBe("later");
});

it("refreshing a challenge leaves its notes and its files alone", async () => {
  const client = testQueryClient();
  const notes = challengeKeys.notes("ws", "heap-101");
  client.setQueryData(notes, {});
  await refreshChallenge(client, at);
  expect(client.getQueryState(notes)?.isInvalidated).toBe(false);
});
