// src/lib/transfer.test.ts
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ANSWER_MS, STALL_MS, withStallLimit, type Wire } from "@/lib/transfer";
import { runSessionEnd } from "@/lib/session-end";
import { deferred } from "@/test/fake-api";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

/** A transfer the test moves by hand, and what became of it. */
function start(options?: Parameters<typeof withStallLimit>[1]) {
  const answer = deferred<string>();
  let wire!: Wire;
  const seen: { outcome: unknown } = { outcome: "under way" };
  withStallLimit((given) => {
    wire = given;
    return answer.promise;
  }, options).then(
    (value) => (seen.outcome = value),
    (error: unknown) => (seen.outcome = error),
  );
  return { wire, answer, seen };
}
const pass = (ms: number) => vi.advanceTimersByTimeAsync(ms);
const stalled = expect.objectContaining({ code: "transfer_stalled", status: null }) as unknown;

describe("a transfer", () => {
  it("is cut after a minute without a byte, and the request with it", async () => {
    const { wire, seen } = start({ size: 100 });
    await pass(STALL_MS - 1);
    expect(seen.outcome).toBe("under way");
    await pass(1);
    expect(seen.outcome).toEqual(stalled);
    expect(wire.signal.aborted).toBe(true);
  });

  it("goes on for as long as bytes move", async () => {
    const { wire, answer, seen } = start({ size: 1_000 });
    for (let sent = 1; sent <= 20; sent++) {
      await pass(STALL_MS - 1);
      wire.onProgress(sent);
    }
    expect(seen.outcome).toBe("under way");
    answer.resolve("stored");
    await pass(0);
    expect(seen.outcome).toBe("stored");
  });

  it("does not take the same number said again for progress", async () => {
    const { wire, seen } = start({ size: 100 });
    wire.onProgress(10);
    await pass(STALL_MS / 2);
    wire.onProgress(10);
    await pass(STALL_MS / 2);
    expect(seen.outcome).toEqual(stalled);
  });

  it("leaves the server longer than nginx does once everything is sent", async () => {
    expect(ANSWER_MS).toBeGreaterThan(90_000);
    const { wire, seen } = start({ size: 100 });
    wire.onProgress(100);
    await pass(ANSWER_MS - 1);
    expect(seen.outcome).toBe("under way");
    await pass(1);
    expect(seen.outcome).toEqual(stalled);
  });

  it("has nothing to send of an empty file: only the answer is waited for", async () => {
    const { seen } = start({ size: 0 });
    await pass(ANSWER_MS - 1);
    expect(seen.outcome).toBe("under way");
  });

  it("counts a file sent again from its start as moving", async () => {
    const { wire, seen } = start({ size: 100 });
    wire.onProgress(100);
    wire.onProgress(5);
    await pass(STALL_MS);
    expect(seen.outcome).toEqual(stalled);
  });

  it("ends at once when it is given up, before or after its start", async () => {
    const giveUp = new AbortController();
    const { wire, seen } = start({ size: 100, signal: giveUp.signal });
    giveUp.abort();
    await pass(0);
    expect(seen.outcome).toMatchObject({ code: "network" });
    expect(wire.signal.aborted).toBe(true);

    const send = vi.fn();
    await expect(withStallLimit(send, { signal: giveUp.signal })).rejects.toMatchObject({ code: "network" });
    expect(send).not.toHaveBeenCalled();
  });

  it("ends with the session", async () => {
    const { wire, seen } = start({ size: 100 });
    runSessionEnd();
    await pass(0);
    expect(seen.outcome).toMatchObject({ code: "network" });
    expect(wire.signal.aborted).toBe(true);
  });

  it("says nothing more once it is over", async () => {
    const onProgress = vi.fn();
    const { wire, answer } = start({ size: 100, onProgress });
    wire.onProgress(40);
    answer.resolve("stored");
    await pass(0);
    wire.onProgress(100);
    expect(onProgress.mock.calls).toEqual([[40]]);
    expect(vi.getTimerCount()).toBe(0);
    expect(wire.signal.aborted).toBe(false);
  });
});
