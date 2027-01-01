// src/hooks/useFlags.test.tsx
import type { QueryClient } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { challengeKeys } from "@/api/challenges";
import { useUnsolveChallenge } from "@/hooks/useChallengeWrites";
import { FLAG_SHOWN_MS, useFlagReveal } from "@/hooks/useFlagReveal";
import { useSetFlag, useSolveChallenge } from "@/hooks/useFlags";
import type { ChallengeResponse } from "@/lib/api/types";
import { flagChanged } from "@/lib/flag-change";
import i18n from "@/lib/i18n";
import { runSessionEnd } from "@/lib/session-end";
import { challengeResponse } from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply, type FakeRoute } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

/** Looked for everywhere a flag must not stay. */
const CANARY = "PWN{canary-7f3a}";
const at = { slug: "ws", challenge: "heap-101" };
const ONE = "/workspaces/ws/challenges/heap-101";
const REVEAL = `POST ${ONE}/flag/reveal`;
const DETAIL = challengeKeys.detail("ws", "heap-101");
const solved = challengeResponse({ status: "solved", has_flag: true });

afterEach(() => void vi.useRealTimers());

/** Every text reachable from `value`, an error's cause included. */
function textOf(value: unknown, seen = new Set<unknown>()): string {
  if (typeof value === "string") return value;
  if (typeof value !== "object" || value === null || seen.has(value)) return "";
  seen.add(value);
  const own = value instanceof Error ? [value.message, value.stack, value.cause] : [];
  return [...own, ...Object.entries(value).flat()].map((part) => textOf(part, seen)).join("\n");
}

/** What the caches, the consoles, the storages and the address hold. */
function watch(client: QueryClient) {
  const spies = (["log", "info", "warn", "error", "debug"] as const).map((method) =>
    vi.spyOn(console, method).mockImplementation(() => undefined),
  );
  return () =>
    textOf([
      client.getQueryCache().getAll().map(({ queryKey, state }) => [queryKey, state]),
      client.getMutationCache().getAll().map(({ state }) => state),
      spies.map(({ mock }) => mock.calls),
      { ...localStorage },
      { ...sessionStorage },
      location.href,
    ]);
}

describe.each([
  ["useSolveChallenge", useSolveChallenge, `POST ${ONE}/solve`],
  ["useSetFlag", useSetFlag, `PATCH ${ONE}/flag`],
] as const)("%s", (_name, hook, route) => {
  function setup(reply: FakeRoute) {
    const client = testQueryClient();
    client.setQueryData(DETAIL, challengeResponse({ status: "in_progress" }));
    const traces = watch(client);
    const server = fakeApi({ [route]: reply });
    const { result } = renderHook(() => hook(), { wrapper: withClient(client) });
    return { client, traces, server, result };
  }

  it("sends the flag, gives the answer and sets the detail", async () => {
    const { client, traces, server, result } = setup({ status: 200, data: solved });
    let answer: unknown;
    await act(async () => {
      answer = await result.current.send({ ...at, flag: CANARY });
    });
    expect(server.requests[0].body).toEqual({ flag: CANARY });
    expect(answer).toEqual(solved);
    expect(client.getQueryData<ChallengeResponse>(DETAIL)?.status).toBe("solved");
    expect(result.current).toMatchObject({ isPending: false, error: null });
    expect(traces()).not.toContain(CANARY);
  });

  it("sends null for no flag", async () => {
    const { server, result } = setup({ status: 200, data: solved });
    await act(() => result.current.send({ ...at, flag: null }));
    expect(server.requests[0].body).toEqual({ flag: null });
  });

  it.each([
    ["refused", { status: 422, data: { error: "invalid_flag" } }, "invalid_flag"],
    ["unanswered", { status: 502 }, "internal_error"],
  ])("leaves no trace of the flag when %s, even in an error that is logged", async (_case, reply, code) => {
    const { traces, result } = setup(reply);
    let thrown: unknown;
    await act(async () => {
      thrown = await result.current.send({ ...at, flag: CANARY }).catch((error: unknown) => error);
    });
    expect(result.current.error).toMatchObject({ code });
    expect(thrown).toBe(result.current.error);
    console.error(thrown);
    expect(textOf(thrown)).not.toContain(CANARY);
    expect(traces()).not.toContain(CANARY);
    act(() => result.current.reset());
    expect(result.current.error).toBeNull();
  });

  it("is pending until the answer, and says nothing of a call it was told to forget", async () => {
    const late = deferred<FakeReply>();
    const { result } = setup(() => late.promise);
    let sent!: Promise<unknown>;
    act(() => {
      sent = result.current.send({ ...at, flag: null }).catch(() => undefined);
    });
    expect(result.current.isPending).toBe(true);
    act(() => result.current.reset());
    expect(result.current.isPending).toBe(false);
    late.resolve({ status: 409, data: { error: "challenge_not_solved" } });
    await act(() => sent);
    expect(result.current.error).toBeNull();
  });

  it("does not fill the cache of the next account with an answer that comes late", async () => {
    const late = deferred<FakeReply>();
    const { client, result } = setup(() => late.promise);
    let sent!: Promise<unknown>;
    act(() => {
      sent = result.current.send({ ...at, flag: null });
    });
    act(() => {
      client.clear();
      runSessionEnd();
    });
    expect(result.current.isPending).toBe(false);
    late.resolve({ status: 200, data: solved });
    await act(() => sent);
    expect(client.getQueryCache().getAll()).toEqual([]);
  });
});

describe("a blank flag", () => {
  // The spaces the API trims, and not only those of `trim()`.
  const blanks = ["", " ", "\n\t", "\u00a0", "\u2003", "\u3000", "\u0085"];

  it("is refused by useSetFlag, and nothing is sent", async () => {
    const server = fakeApi({});
    const { result } = renderHook(() => useSetFlag(), { wrapper: withClient(testQueryClient()) });
    for (const flag of blanks) {
      const refused = expect.objectContaining({ code: "flag_blank" }) as unknown;
      await act(() => expect(result.current.send({ ...at, flag })).rejects.toEqual(refused));
      expect(result.current).toMatchObject({ isPending: false, error: { code: "flag_blank" } });
      act(() => result.current.reset());
    }
    expect(server.requests).toEqual([]);
  });

  it("has its message in both languages", () => {
    for (const lng of ["en", "fr"]) expect(i18n.exists("errors:api.flag_blank", { lng })).toBe(true);
  });

  it("is sent when one character of it stays, and solves without a flag in useSolveChallenge", async () => {
    const server = fakeApi({
      [`PATCH ${ONE}/flag`]: { status: 200, data: solved },
      [`POST ${ONE}/solve`]: { status: 200, data: solved },
    });
    const { result } = renderHook(() => ({ set: useSetFlag(), solve: useSolveChallenge() }), {
      wrapper: withClient(testQueryClient()),
    });
    // The API keeps a byte order mark, which `trim()` takes for a space.
    await act(() => result.current.set.send({ ...at, flag: "\ufeff" }));
    await act(() => result.current.solve.send({ ...at, flag: "" }));
    expect(server.requests.map(({ body }) => body)).toEqual([{ flag: "\ufeff" }, { flag: "" }]);
  });
});

describe("a flag on screen, once this tab changes it", () => {
  const found = { status: 200, data: { flag: CANARY } };
  const SET = `PATCH ${ONE}/flag`;
  const UNSOLVE = `DELETE ${ONE}/solve`;

  function setup(reveal: FakeRoute, change: FakeReply) {
    fakeApi({ [REVEAL]: reveal, [SET]: change, [UNSOLVE]: change });
    const wrapper = withClient(testQueryClient());
    // The dialog that changes the flag is not where it is shown.
    const shown = renderHook(() => useFlagReveal("ws", "heap-101"), { wrapper }).result;
    const writes = renderHook(() => ({ set: useSetFlag(), unsolve: useUnsolveChallenge() }), { wrapper }).result;
    const writers = {
      replaced: () => writes.current.set.send({ ...at, flag: "PWN{new}" }),
      erased: () => writes.current.set.send({ ...at, flag: null }),
      unsolved: () => writes.current.unsolve.mutateAsync(at),
    };
    const write = (how: keyof typeof writers) => act(() => writers[how]().catch(() => undefined));
    return { shown, write };
  }
  const ways = ["replaced", "erased", "unsolved"] as const;

  it.each(ways)("is hidden: %s", async (how) => {
    const { shown, write } = setup(found, { status: 200, data: solved });
    await act(() => shown.current.reveal());
    expect(shown.current.flag).toBe(CANARY);
    await write(how);
    expect(shown.current.flag).toBeNull();
    // Asked for again, it is shown again.
    await act(() => shown.current.reveal());
    expect(shown.current.flag).toBe(CANARY);
  });

  it.each(ways)("is not shown by a reveal still under way: %s", async (how) => {
    const late = deferred<FakeReply>();
    const { shown, write } = setup(() => late.promise, { status: 200, data: solved });
    let asked!: Promise<void>;
    act(() => {
      asked = shown.current.reveal();
    });
    await write(how);
    expect(shown.current.isPending).toBe(false);
    late.resolve(found);
    await act(() => asked);
    expect(shown.current.flag).toBeNull();
  });

  it.each(ways)("stays when the server refuses: %s", async (how) => {
    const { shown, write } = setup(found, { status: 403, data: { error: "insufficient_role" } });
    await act(() => shown.current.reveal());
    await write(how);
    expect(shown.current.flag).toBe(CANARY);
  });

  it("stays when it is another challenge's that changes, even of the same name", async () => {
    fakeApi({ [REVEAL]: found });
    const { result } = renderHook(() => useFlagReveal("ws", "heap-101"));
    await act(() => result.current.reveal());
    act(() => {
      flagChanged({ slug: "ws", challenge: "other" });
      flagChanged({ slug: "other", challenge: "heap-101" });
    });
    expect(result.current.flag).toBe(CANARY);
  });
});

describe("useFlagReveal", () => {
  const found = { status: 200, data: { flag: CANARY } };

  it("asks for nothing by itself, then shows the flag and leaves no trace of it", async () => {
    const client = testQueryClient();
    const traces = watch(client);
    const server = fakeApi({ [REVEAL]: found });
    const { result } = renderHook(() => useFlagReveal("ws", "heap-101"), { wrapper: withClient(client) });
    expect(server.requests).toEqual([]);
    await act(() => result.current.reveal());
    expect(result.current).toMatchObject({ flag: CANARY, isPending: false, error: null });
    expect(traces()).not.toContain(CANARY);
  });

  it("says why it was refused, and does not reject", async () => {
    fakeApi({ [REVEAL]: { status: 429, data: { error: "rate_limited", retry_after_secs: 9 } } });
    const { result } = renderHook(() => useFlagReveal("ws", "heap-101"));
    await act(() => result.current.reveal());
    expect(result.current.flag).toBeNull();
    expect(result.current.error).toMatchObject({ code: "rate_limited", retryAfterSecs: 9 });
    expect(result.current.error?.cause).toBeUndefined();
  });

  it("hides the flag after a minute, counted from the last time it was shown", async () => {
    vi.useFakeTimers();
    fakeApi({ [REVEAL]: found });
    const { result } = renderHook(() => useFlagReveal("ws", "heap-101"));
    await act(() => result.current.reveal());
    act(() => void vi.advanceTimersByTime(FLAG_SHOWN_MS / 2));
    await act(() => result.current.reveal());
    act(() => void vi.advanceTimersByTime(FLAG_SHOWN_MS - 1));
    expect(result.current.flag).toBe(CANARY);
    act(() => void vi.advanceTimersByTime(1));
    expect(result.current.flag).toBeNull();
  });

  it("hides it with the session", async () => {
    fakeApi({ [REVEAL]: found });
    const { result } = renderHook(() => useFlagReveal("ws", "heap-101"));
    await act(() => result.current.reveal());
    act(() => runSessionEnd());
    expect(result.current.flag).toBeNull();
  });

  it("never shows it under another challenge, and has forgotten it when one comes back", async () => {
    fakeApi({ [REVEAL]: found });
    const seen: (string | null)[] = [];
    const { result, rerender } = renderHook(
      ({ challenge }) => {
        const reveal = useFlagReveal("ws", challenge);
        if (challenge !== "heap-101") seen.push(reveal.flag);
        return reveal;
      },
      { initialProps: { challenge: "heap-101" } },
    );
    await act(() => result.current.reveal());
    rerender({ challenge: "other" });
    expect(new Set(seen)).toEqual(new Set([null]));
    rerender({ challenge: "heap-101" });
    expect(result.current.flag).toBeNull();
  });

  it.each(["hide", "another challenge"])("drops an answer that comes after: %s", async (what) => {
    const late = deferred<FakeReply>();
    fakeApi({ [REVEAL]: () => late.promise });
    const { result, rerender } = renderHook(({ challenge }) => useFlagReveal("ws", challenge), {
      initialProps: { challenge: "heap-101" },
    });
    let asked!: Promise<void>;
    act(() => {
      asked = result.current.reveal();
    });
    expect(result.current.isPending).toBe(true);
    if (what === "hide") act(() => result.current.hide());
    else rerender({ challenge: "other" });
    expect(result.current.isPending).toBe(false);
    late.resolve(found);
    await act(() => asked);
    rerender({ challenge: "heap-101" });
    await waitFor(() => expect(result.current.flag).toBeNull());
  });
});

// Anything else, a query above all, would keep the flag in a cache.
it("no other file imports the calls that carry a flag", () => {
  const sources = import.meta.glob<string>("/src/**/*.{ts,tsx}", { query: "?raw", import: "default", eager: true });
  const risky = /import (?:\* as \w+|\{[^}]*\b(?:solveChallenge|setFlag|revealFlag)\b[^}]*\}) from "@\/api\/challenges"/;
  const callers = Object.entries(sources)
    .filter(([path, source]) => !path.includes(".test.") && risky.test(source))
    .map(([path]) => path);
  expect(callers).toEqual(["/src/hooks/useFlagReveal.ts", "/src/hooks/useFlags.ts"]);
});
