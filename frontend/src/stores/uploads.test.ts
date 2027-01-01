// src/stores/uploads.test.ts
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";

import { challengeKeys } from "@/api/challenges";
import { workspaceKeys } from "@/api/workspaces";
import { runSessionEnd } from "@/lib/session-end";
import { ANSWER_MS, STALL_MS } from "@/lib/transfer";
import {
  addUploads,
  BUSY_LIMIT_MS,
  BUSY_RETRY_MS,
  cancelUpload,
  dismissUpload,
  MAX_FILE_BYTES,
  retryUpload,
  useUploadStore,
} from "@/stores/uploads";
import { attachmentResponse } from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply, type FakeRoute } from "@/test/fake-api";
import { testQueryClient } from "@/test/query";

const HEAP = { slug: "ws", challenge: "heap" };
const ROP = { slug: "ws", challenge: "rop" };
const route = ({ slug, challenge }: typeof HEAP) => `POST /workspaces/${slug}/challenges/${challenge}/attachments`;
const STORAGE = workspaceKeys.storage("ws");
const stored = { status: 201, data: attachmentResponse() };
const unavailable = { status: 503, data: { error: "service_unavailable" } };
const busy = { status: 429, data: { error: "too_many_transfers" } };

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

/** A file that says it weighs `size`, without the bytes. */
function file(name = "a.bin", size = 100) {
  const made = new File(["x"], name);
  Object.defineProperty(made, "size", { value: size });
  return made;
}
const pass = (ms = 0) => vi.advanceTimersByTimeAsync(ms);
const uploads = () => useUploadStore.getState().uploads;
const statuses = () => uploads().map(({ status }) => status);
const [first, second] = [() => uploads()[0], () => uploads()[1]];

function setup(heap: FakeRoute = stored, rop: FakeRoute = stored) {
  const server = fakeApi({ [route(HEAP)]: heap, [route(ROP)]: rop });
  const client = testQueryClient();
  const space = (left: number) => client.setQueryData(STORAGE, { used_bytes: 1_000, limit_bytes: 1_000 + left });
  return { server, client, space, add: (files: File[], to = HEAP) => addUploads(to, files, client) };
}

/** A server that answers when told to, in the order it was asked, and can report progress. */
function byHand() {
  const calls: { answer: (reply: FakeReply) => void; progress: (loaded: number) => void; signal: AbortSignal }[] = [];
  const reply: FakeRoute = ({ onUploadProgress, signal }) => {
    const { promise, resolve } = deferred<FakeReply>();
    calls.push({
      answer: resolve,
      progress: (loaded) => onUploadProgress?.({ loaded } as never),
      signal: signal as AbortSignal,
    });
    return promise;
  };
  return { calls, reply };
}

describe("the queue", () => {
  it("sends two at a time, whatever the challenge, then the next in order", async () => {
    const { calls, reply } = byHand();
    const { add } = setup(reply, reply);
    add([file("a"), file("b")]);
    add([file("c")], ROP);
    add([file("d")]);
    await pass();
    expect(statuses()).toEqual(["sending", "sending", "queued", "queued"]);
    calls[1].answer(stored);
    await pass();
    expect(statuses()).toEqual(["sending", "done", "sending", "queued"]);
    expect(calls).toHaveLength(3);
  });

  it("says how much is sent", async () => {
    const { calls, reply } = byHand();
    setup(reply).add([file("a", 100)]);
    await pass();
    calls[0].progress(40);
    expect(first()).toMatchObject({ name: "a", size: 100, sent: 40, status: "sending", errorCode: null });
    // The browser may count a little more than the file.
    calls[0].progress(120);
    expect(first().sent).toBe(100);
    calls[0].answer(stored);
    await pass();
    expect(first()).toMatchObject({ sent: 100, status: "done" });
  });

  it("makes what the page shows stale at each end, a failure included", async () => {
    for (const reply of [stored, { status: 502 }]) {
      const { client, add, space } = setup(reply);
      const keys = [
        STORAGE,
        challengeKeys.attachments("ws", "heap"),
        challengeKeys.activity("ws", "heap"),
        challengeKeys.detail("ws", "heap"),
        challengeKeys.lists("ws"),
      ];
      for (const key of keys) client.setQueryData(key, {});
      space(1_000);
      add([file()]);
      await pass();
      expect(keys.filter((key) => !client.getQueryState(key)?.isInvalidated)).toEqual([]);
    }
  });
});

describe("before a byte is sent", () => {
  it("refuses a file over 50 MiB, and takes one of exactly that", async () => {
    const { server, add } = setup();
    add([file("over", MAX_FILE_BYTES + 1), file("exact", MAX_FILE_BYTES)]);
    await pass();
    expect(first()).toMatchObject({ status: "failed", errorCode: "attachment_too_large" });
    expect(second().status).toBe("done");
    expect(server.requests).toHaveLength(1);
  });

  it("refuses what the workspace has no room for, the files ahead of it counted", async () => {
    const { reply } = byHand();
    const { server, client, space, add } = setup(reply);
    space(250);
    add([file("a"), file("b"), file("c"), file("d", 50)]);
    await pass();
    expect(statuses()).toEqual(["sending", "sending", "failed", "queued"]);
    expect(uploads()[2].errorCode).toBe("workspace_quota_exceeded");
    expect(server.requests).toHaveLength(2);
    // The space is read again, for the retry.
    expect(client.getQueryState(STORAGE)?.isInvalidated).toBe(true);
  });

  it("counts one waiting for the server, but none of another workspace or that failed", async () => {
    const { space, add } = setup(unavailable, { status: 502 });
    space(100);
    add([file("failed")], ROP);
    await pass();
    add([file("elsewhere")], { slug: "other", challenge: "heap" });
    add([file("waits")]);
    await pass();
    add([file("late", 1)]);
    expect(statuses().slice(0, 1)).toEqual(["failed"]);
    expect(uploads()[2].status).toBe("waiting");
    expect(uploads()[3].errorCode).toBe("workspace_quota_exceeded");
  });

  it("counts a file once: sent before the space was read, it is in it", async () => {
    const { calls, reply } = byHand();
    const { space, add } = setup(reply);
    space(150);
    await pass(10);
    add([file("a")]);
    await pass(10);
    add([file("b")]);
    expect(second().errorCode).toBe("workspace_quota_exceeded");
    // Stored, and the space not read again yet: it still counts.
    calls[0].answer(stored);
    await pass(10);
    add([file("c")]);
    expect(uploads()[2].errorCode).toBe("workspace_quota_exceeded");
    // Read since: 100 left, of which nothing is taken twice.
    space(100);
    add([file("d")]);
    expect(uploads()[3].status).toBe("sending");
  });

  it("checks the size alone while the space is unknown", async () => {
    const { add } = setup();
    add([file("a", 10_000_000)]);
    await pass();
    expect(first().status).toBe("done");
  });
});

describe("the files a challenge may have", () => {
  const FILES = challengeKeys.attachments("ws", "heap");
  const ids = (...names: string[]) => names.map((id) => attachmentResponse({ id }));
  /** A challenge that may have `limit` files and has those of `ids`. */
  function setupFiles(limit: number, listed: string[], heap?: FakeRoute) {
    const all = setup(heap);
    all.client.setQueryData(STORAGE, { used_bytes: 0, limit_bytes: 1e9, files_per_challenge: limit });
    all.client.setQueryData(FILES, ids(...listed));
    return all;
  }
  const codes = () => uploads().map(({ errorCode }) => errorCode);
  const FULL = "attachment_limit_reached";

  it("count those it has and those ahead in the queue, and nothing is sent past them", async () => {
    const { reply } = byHand();
    const { server, client, add } = setupFiles(4, ["f1"], reply);
    add([file("a"), file("b"), file("c"), file("d")]);
    await pass();
    expect(statuses()).toEqual(["sending", "sending", "queued", "failed"]);
    expect(codes()).toEqual([null, null, null, FULL]);
    expect(server.requests).toHaveLength(2);
    // The list is read again, for the retry.
    expect(client.getQueryState(FILES)?.isInvalidated).toBe(true);
  });

  it("count one waiting for the server, but none that failed, nor of another challenge", async () => {
    let answer: FakeReply = { status: 502 };
    const { add } = setupFiles(1, [], () => answer);
    add([file("failed")]);
    await pass();
    add([file("elsewhere")], ROP);
    answer = unavailable;
    add([file("waits")]);
    await pass();
    add([file("late")]);
    expect(statuses()).toEqual(["failed", "done", "waiting", "failed"]);
    expect(codes()[3]).toBe(FULL);
  });

  it("count a stored one once, whether the list has it yet or not", async () => {
    const { client, add } = setupFiles(2, [], { status: 201, data: attachmentResponse({ id: "new" }) });
    await pass(10);
    add([file("a")]);
    await pass(10);
    // The list read before it was stored: one place is left, not two.
    const { reply } = byHand();
    fakeApi({ [route(HEAP)]: reply });
    add([file("b"), file("c")]);
    expect(codes()).toEqual([null, null, FULL]);
    cancelUpload(second().id);
    // Read since, with it: still one place.
    client.setQueryData(FILES, ids("new"));
    add([file("d"), file("e")]);
    expect(codes().slice(3)).toEqual([null, FULL]);
  });

  it("count a stored one once in a list read at the same instant", async () => {
    const { client, add } = setupFiles(2, [], { status: 201, data: attachmentResponse({ id: "new" }) });
    add([file("a")]);
    await pass();
    client.setQueryData(FILES, ids("new"));
    add([file("b")]);
    expect(codes()).toEqual([null, null]);
  });

  it("give back the place of one deleted since", async () => {
    const { client, add } = setupFiles(1, [], { status: 201, data: attachmentResponse({ id: "new" }) });
    add([file("a")]);
    await pass(10);
    client.setQueryData(FILES, []);
    add([file("b")]);
    expect(codes()).toEqual([null, null]);
  });

  it("are checked again on a retry, which does not count itself", async () => {
    const { client, server, add } = setupFiles(1, ["f1"]);
    add([file()]);
    retryUpload(first().id);
    await pass();
    expect(first()).toMatchObject({ status: "failed", errorCode: FULL });
    expect(server.requests).toHaveLength(0);
    client.setQueryData(FILES, []);
    retryUpload(first().id);
    await pass();
    expect(first().status).toBe("done");
  });

  it("are left to the server while the limit or the list is unknown", async () => {
    for (const unknown of [STORAGE, FILES]) {
      const { client, server, add } = setupFiles(0, ["f1"]);
      client.removeQueries({ queryKey: unknown });
      add([file()]);
      await pass();
      expect(server.requests).toHaveLength(1);
    }
    // A backend from before the limit was given.
    const { space, client, server, add } = setup();
    space(1_000);
    client.setQueryData(FILES, ids("f1"));
    add([file()]);
    await pass();
    expect(server.requests).toHaveLength(1);
  });
});

describe("a refusal that passes", () => {
  it("is tried again after 1, 2 and 4 seconds on a 503, then fails", async () => {
    const { server, add } = setup(unavailable);
    add([file()]);
    await pass();
    for (const [index, seconds] of [1, 2, 4].entries()) {
      expect(first()).toMatchObject({ status: "waiting", retries: index + 1, sent: 0, errorCode: "service_unavailable" });
      await pass(seconds * 1_000 - 1);
      expect(server.requests).toHaveLength(index + 1);
      await pass(1);
      expect(server.requests).toHaveLength(index + 2);
    }
    expect(first()).toMatchObject({ status: "failed", retries: 3, errorCode: "service_unavailable" });
    await pass(BUSY_LIMIT_MS);
    expect(server.requests).toHaveLength(4);
  });

  it("is tried every 10 seconds while another tab sends, and goes as soon as there is room", async () => {
    let answer: FakeReply = busy;
    const { server, add } = setup(() => answer);
    add([file()]);
    await pass();
    // Far more often than a 503 is.
    await pass(12 * BUSY_RETRY_MS);
    expect(server.requests).toHaveLength(13);
    expect(first()).toMatchObject({ status: "waiting", retries: 0, errorCode: "too_many_transfers" });
    answer = stored;
    await pass(BUSY_RETRY_MS);
    expect(first()).toMatchObject({ status: "done", errorCode: null });
  });

  it("gives up after 10 minutes of it", async () => {
    const { server, add } = setup(busy);
    add([file()]);
    await pass(BUSY_LIMIT_MS - 1);
    expect(first().status).toBe("waiting");
    await pass(1);
    expect(first()).toMatchObject({ status: "failed", errorCode: "too_many_transfers" });
    expect(server.requests).toHaveLength(61);
    // Asked for, the ten minutes start again.
    retryUpload(first().id);
    await pass(BUSY_RETRY_MS);
    expect(first().status).toBe("waiting");
  });

  it("keeps its place: the queue behind does not go to be refused too", async () => {
    const { server, add } = setup(busy);
    add([file("a"), file("b"), file("c")]);
    await pass();
    add([file("d")]);
    await pass(BUSY_RETRY_MS - 1);
    expect(statuses()).toEqual(["waiting", "waiting", "queued", "queued"]);
    expect(server.requests).toHaveLength(2);
  });
});

describe("a failure that stays", () => {
  it.each([
    ["nginx gave up on the server", { status: 504 }, "internal_error"],
    ["the server went away", { status: 502 }, "internal_error"],
    ["the hourly limit", { status: 429, data: { error: "rate_limited" } }, "rate_limited"],
    ["no more files here", { status: 422, data: { error: "attachment_limit_reached" } }, "attachment_limit_reached"],
    ["full after all", { status: 507, data: { error: "workspace_quota_exceeded" } }, "workspace_quota_exceeded"],
  ])("is not tried again: %s", async (_why, reply, errorCode) => {
    const { server, add } = setup(reply);
    add([file("a"), file("b"), file("c")]);
    await pass(BUSY_LIMIT_MS);
    expect(uploads().map((upload) => upload.errorCode)).toEqual([errorCode, errorCode, errorCode]);
    expect(server.requests).toHaveLength(3);
  });

  it("is not tried again when no answer came: the file may be there", async () => {
    const { server, add } = setup(() => Promise.reject(new Error("socket")));
    add([file()]);
    await pass(BUSY_LIMIT_MS);
    expect(first().status).toBe("failed");
    expect(server.requests).toHaveLength(1);
  });

  it("is a minute without a byte, whose place goes to the next", async () => {
    const { calls, reply } = byHand();
    const { server, add } = setup(reply);
    add([file("a"), file("b"), file("c")]);
    await pass();
    calls[0].progress(10);
    calls[1].progress(10);
    await pass(STALL_MS - 1);
    calls[1].progress(20);
    await pass(1);
    expect(first()).toMatchObject({ status: "failed", errorCode: "transfer_stalled" });
    expect(statuses()).toEqual(["failed", "sending", "sending"]);
    expect(calls[0].signal.aborted).toBe(true);
    await pass(STALL_MS * 3);
    expect(server.requests).toHaveLength(3);
  });

  it("leaves the server the time to store a file sent whole", async () => {
    const { calls, reply } = byHand();
    setup(reply).add([file("a", 100)]);
    await pass();
    calls[0].progress(100);
    await pass(ANSWER_MS - 1);
    expect(first().status).toBe("sending");
    calls[0].answer(stored);
    await pass();
    expect(first().status).toBe("done");
  });
});

describe("what the page asks", () => {
  it("cancels one under way: the request is cut, and the next goes", async () => {
    const { calls, reply } = byHand();
    const { client, add } = setup(reply);
    client.setQueryData(challengeKeys.attachments("ws", "heap"), []);
    add([file("a"), file("b"), file("c")]);
    await pass();
    cancelUpload(first().id);
    await pass();
    expect(calls[0].signal.aborted).toBe(true);
    expect(statuses()).toEqual(["canceled", "sending", "sending"]);
    // The last byte may have gone before.
    expect(client.getQueryState(challengeKeys.attachments("ws", "heap"))?.isInvalidated).toBe(true);
  });

  it("cancels one that waits: it is not sent again", async () => {
    const { server, add } = setup(unavailable);
    add([file()]);
    await pass();
    cancelUpload(first().id);
    await pass(60_000);
    expect(statuses()).toEqual(["canceled"]);
    expect(server.requests).toHaveLength(1);
  });

  it("leaves alone what is over, for cancel, and what did not fail, for retry", async () => {
    const { server, add } = setup();
    add([file()]);
    await pass();
    cancelUpload(first().id);
    retryUpload(first().id);
    await pass();
    expect(statuses()).toEqual(["done"]);
    expect(server.requests).toHaveLength(1);
  });

  it("retries one that failed, from the start and with every try", async () => {
    let answer: FakeReply = unavailable;
    const { add } = setup(() => answer);
    add([file()]);
    await pass(7_000);
    expect(first()).toMatchObject({ status: "failed", retries: 3 });
    retryUpload(first().id);
    await pass();
    expect(first()).toMatchObject({ status: "waiting", retries: 1 });
    answer = stored;
    await pass(1_000);
    expect(first()).toMatchObject({ status: "done", errorCode: null });
  });

  it("retries one refused for want of space, once there is some", async () => {
    const { server, space, add } = setup();
    space(50);
    add([file()]);
    retryUpload(first().id);
    await pass();
    expect(first().status).toBe("failed");
    expect(server.requests).toHaveLength(0);
    space(100);
    retryUpload(first().id);
    await pass();
    expect(first().status).toBe("done");
  });

  it("dismisses one, under way or not", async () => {
    const { calls, reply } = byHand();
    setup(reply).add([file("a"), file("b"), file("c")]);
    await pass();
    dismissUpload(first().id);
    await pass();
    expect(uploads().map(({ name }) => name)).toEqual(["b", "c"]);
    expect(statuses()).toEqual(["sending", "sending"]);
    expect(calls[0].signal.aborted).toBe(true);
  });
});

it("cuts and forgets everything when the session ends", async () => {
  const { calls, reply } = byHand();
  const { server, client, add } = setup(reply, unavailable);
  client.setQueryData(challengeKeys.attachments("ws", "heap"), []);
  add([file("waits")], ROP);
  add([file("sends"), file("queued")]);
  await pass();
  expect(statuses()).toEqual(["waiting", "sending", "queued"]);
  runSessionEnd();
  await pass(BUSY_RETRY_MS);
  expect(uploads()).toEqual([]);
  expect(calls[0].signal.aborted).toBe(true);
  expect(server.requests).toHaveLength(2);
  expect(client.getQueryState(challengeKeys.attachments("ws", "heap"))?.isInvalidated).toBe(false);
});

it("asks before the tab closes, only while something is under way", async () => {
  const { calls, reply } = byHand();
  const { add } = setup(reply);
  const asked = () => !window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
  onTestFinished(() => expect(asked()).toBe(false));
  expect(asked()).toBe(false);
  add([file()]);
  await pass();
  expect(asked()).toBe(true);
  calls[0].answer(stored);
  await pass();
  expect(asked()).toBe(false);
});
