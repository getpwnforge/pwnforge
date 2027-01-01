// src/lib/search-gate.test.ts
import { beforeEach, afterEach, expect, it, vi } from "vitest";

import { createSearchGate, SearchDropped, type SearchOrigin } from "@/lib/search-gate";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

const wait = (ms: number) => vi.advanceTimersByTimeAsync(ms);

/** A gate whose searches the test answers itself. */
function setup() {
  const gate = createSearchGate({ spacingMs: 1_100, timeoutMs: 10_000 });
  const start = performance.now();
  const sent: { text: string; at: number; wire: AbortSignal; answer: () => void; fail: () => void }[] = [];
  const ask = (text: string, origin: SearchOrigin = "list", signal?: AbortSignal) =>
    gate
      .run(
        origin,
        (wire) =>
          new Promise<string>((resolve, reject) => {
            const at = performance.now() - start;
            sent.push({ text, at, wire, answer: () => resolve(text), fail: () => reject(new Error("refused")) });
          }),
        signal,
      )
      .catch((error: unknown) => (error instanceof SearchDropped ? "dropped" : String(error)));
  return { ask, sent, texts: () => sent.map(({ text }) => text) };
}

it("sends the first search at once", () => {
  const { ask, texts } = setup();
  void ask("a");
  expect(texts()).toEqual(["a"]);
});

it("sends one search at a time, and keeps the last one that waits", async () => {
  const { ask, sent, texts } = setup();
  const first = ask("a");
  const second = ask("ab");
  const third = ask("abc");
  await wait(5_000);
  expect(texts()).toEqual(["a"]);

  sent[0].answer();
  await wait(0);
  expect(texts()).toEqual(["a", "abc"]);
  sent[1].answer();
  expect(await Promise.all([first, second, third])).toEqual(["a", "dropped", "abc"]);
});

it("leaves 1.1 s between two searches", async () => {
  const { ask, sent, texts } = setup();
  void ask("a");
  sent[0].answer();
  await wait(0);
  void ask("ab");
  await wait(1_099);
  expect(texts()).toEqual(["a"]);
  await wait(1);
  expect(texts()).toEqual(["a", "ab"]);
});

it("keeps the last search of each origin, in turn", async () => {
  const { ask, sent, texts } = setup();
  void ask("a", "list");
  const list = ask("ab", "list");
  const palette = ask("x", "palette");
  const later = ask("abc", "list");

  for (let at = 0; at < 3; at++) {
    sent[at].answer();
    await wait(1_100);
  }
  // Typing in the list did not take the turn of the palette, nor lose its own.
  expect(texts()).toEqual(["a", "abc", "x"]);
  expect(await Promise.all([list, palette, later])).toEqual(["dropped", "x", "abc"]);
});

it("does not let an origin that never stops starve the other", async () => {
  const { ask, sent, texts } = setup();
  void ask("a", "list");
  void ask("x", "palette");
  for (let at = 0; at < 3; at++) {
    void ask(`a${at}`, "list");
    sent[at]?.answer();
    await wait(1_100);
  }
  expect(texts().slice(0, 2)).toEqual(["a", "x"]);
});

it("frees the caller at once, but not the turn, when a sent search is given up", async () => {
  const { ask, sent, texts } = setup();
  const control = new AbortController();
  const first = ask("a", "list", control.signal);
  control.abort();
  expect(await first).toBe("dropped");
  expect(sent[0].wire.aborted).toBe(false);

  void ask("b");
  await wait(5_000);
  expect(texts()).toEqual(["a"]);
  sent[0].answer();
  await wait(0);
  expect(texts()).toEqual(["a", "b"]);
});

it("never sends a search given up while it waits", async () => {
  const { ask, sent, texts } = setup();
  void ask("a");
  const control = new AbortController();
  const second = ask("b", "list", control.signal);
  control.abort();
  sent[0].answer();
  await wait(5_000);
  expect(await second).toBe("dropped");
  expect(texts()).toEqual(["a"]);

  expect(await ask("c", "list", control.signal)).toBe("dropped");
});

it("goes on after a refusal, and after an answer that never comes", async () => {
  const { ask, sent, texts } = setup();
  const refused = ask("a");
  sent[0].fail();
  expect(await refused).toContain("refused");

  const silent = ask("b");
  await wait(1_100);
  const next = ask("c");
  await wait(10_000);
  expect(await silent).toContain("network");
  expect(sent[1].wire.aborted).toBe(true);
  expect(texts()).toEqual(["a", "b", "c"]);

  // The late answer of a search given up does not free the turn of the next.
  sent[1].answer();
  void ask("d");
  await wait(5_000);
  expect(texts()).toEqual(["a", "b", "c"]);
  sent[2].answer();
  expect(await next).toBe("c");
});

it("leaves the turn when a search fails before it is sent", async () => {
  const gate = createSearchGate({ spacingMs: 0 });
  const broken = gate.run("list", () => {
    throw new Error("broken");
  });
  await expect(broken).rejects.toThrow("broken");
  await expect(gate.run("list", () => Promise.resolve("next"))).resolves.toBe("next");
});
