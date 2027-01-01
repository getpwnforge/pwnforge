// src/hooks/useUploads.test.ts
import { act, renderHook, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";

import { challengeKeys } from "@/api/challenges";
import { workspaceKeys } from "@/api/workspaces";
import { useUploads } from "@/hooks/useUploads";
import { attachmentResponse } from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

const HEAP = "/workspaces/ws/challenges/heap/attachments";
const ROP = "/workspaces/ws/challenges/rop/attachments";
const [LIST, LIST_ROP] = [`GET ${HEAP}`, `GET ${ROP}`];
const none = { status: 200, data: [] };
const STORAGE = "GET /workspaces/ws/storage";
const stored = { status: 201, data: attachmentResponse() };

it("shows the uploads of its challenge, which go on once the page is left", async () => {
  const answer = deferred<FakeReply>();
  fakeApi({
    [`POST ${HEAP}`]: () => answer.promise,
    [`POST ${ROP}`]: stored,
    [LIST]: none,
    [LIST_ROP]: none,
    [STORAGE]: { status: 200, data: { used_bytes: 0, limit_bytes: 1_000, files_per_challenge: 2 } },
  });
  const wrapper = withClient(testQueryClient());
  const rop = renderHook(() => useUploads("ws", "rop"), { wrapper });
  const heap = renderHook(() => useUploads("ws", "heap"), { wrapper });
  act(() => {
    heap.result.current.add([new File(["abc"], "a.zip")]);
    rop.result.current.add([new File(["abc"], "b.zip")]);
  });
  await waitFor(() => expect(rop.result.current.uploads).toMatchObject([{ name: "b.zip", status: "done" }]));
  expect(heap.result.current.uploads).toMatchObject([{ name: "a.zip", status: "sending" }]);
  heap.unmount();
  answer.resolve(stored);
  const back = renderHook(() => useUploads("ws", "heap"), { wrapper });
  await waitFor(() => expect(back.result.current.uploads).toMatchObject([{ status: "done", sent: 3 }]));
  act(() => back.result.current.dismiss(back.result.current.uploads[0].id));
  expect(back.result.current.uploads).toEqual([]);
  expect(rop.result.current.uploads).toHaveLength(1);
});

it("reads the space by itself, and refuses what does not fit", async () => {
  const server = fakeApi({ [LIST]: none, [STORAGE]: { status: 200, data: { used_bytes: 999, limit_bytes: 1_000, files_per_challenge: 2 } } });
  const client = testQueryClient();
  const { result } = renderHook(() => useUploads("ws", "heap"), { wrapper: withClient(client) });
  await waitFor(() => expect(client.getQueryData(workspaceKeys.storage("ws"))).toBeDefined());
  act(() => result.current.add([new File(["abc"], "a.zip")]));
  expect(result.current.uploads).toMatchObject([{ status: "failed", errorCode: "workspace_quota_exceeded" }]);
  expect(server.count(`POST ${HEAP}`)).toBe(0);
});

it("reads the files by itself, and refuses one too many", async () => {
  const server = fakeApi({
    [LIST]: { status: 200, data: [attachmentResponse({ id: "f1" }), attachmentResponse({ id: "f2" })] },
    [STORAGE]: { status: 200, data: { used_bytes: 0, limit_bytes: 1_000, files_per_challenge: 2 } },
  });
  const client = testQueryClient();
  const { result } = renderHook(() => useUploads("ws", "heap"), { wrapper: withClient(client) });
  await waitFor(() => {
    expect(client.getQueryData(workspaceKeys.storage("ws"))).toBeDefined();
    expect(client.getQueryData(challengeKeys.attachments("ws", "heap"))).toBeDefined();
  });
  act(() => result.current.add([new File(["abc"], "a.zip")]));
  expect(result.current.uploads).toMatchObject([{ status: "failed", errorCode: "attachment_limit_reached" }]);
  expect(server.count(`POST ${HEAP}`)).toBe(0);
});
