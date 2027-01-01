// src/hooks/useChallenges.test.ts
import { focusManager } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { challengeKeys } from "@/api/challenges";
import { tagKeys } from "@/api/tags";
import { workspaceKeys } from "@/api/workspaces";
import { useChallengeActivity, useChallenges, useNotes } from "@/hooks/useChallenges";
import { useLeaveWorkspace } from "@/hooks/useWorkspaces";
import type { ChallengeSearchInput } from "@/lib/api/types";
import { NO_FILTERS, type ChallengeFilters } from "@/lib/challenge-filters";
import { challengePage, challengeSummary } from "@/test/api-fixtures";
import { deferred, fakeApi, lastBody, type FakeReply } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

const W = "ctf-2026-cd34";
const SEARCH = `POST /workspaces/${W}/challenges/search`;
const first = challengeSummary({ id: "c1", slug: "one" });
const second = challengeSummary({ id: "c2", slug: "two" });

/** Answers each search in turn. */
function pages(...replies: FakeReply["data"][]) {
  let at = 0;
  return () => ({ status: 200, data: replies[Math.min(at++, replies.length - 1)] });
}

afterEach(() => focusManager.setFocused(undefined));

describe("useChallenges", () => {
  it("joins the pages, a challenge on two of them once, and keeps the counts of the first", async () => {
    const counts = { todo: 2, in_progress: 0, blocked: 0, solved: 0 };
    const server = fakeApi({
      [SEARCH]: pages(
        challengePage({ items: [first], next_cursor: "next", counts }),
        challengePage({ items: [first, second], counts: null, category_counts: null }),
      ),
    });
    const { result } = renderHook(() => useChallenges(W, NO_FILTERS), {
      wrapper: withClient(testQueryClient()),
    });

    await waitFor(() => expect(result.current.hasNextPage).toBe(true));
    await act(() => result.current.fetchNextPage());

    await waitFor(() => expect(result.current.data?.items).toEqual([first, second]));
    expect(result.current.data?.counts).toEqual(counts);
    expect(result.current.data?.categoryCounts).toEqual([{ category: "pwn", total: 1, solved: 0 }]);
    expect(result.current.hasNextPage).toBe(false);
    expect((lastBody(server, SEARCH) as ChallengeSearchInput).cursor).toBe("next");
  });

  it("sends every filter, and the words of the text only", async () => {
    const filters: ChallengeFilters = {
      text: "  heap   uaf ",
      categories: ["pwn"],
      statuses: ["todo"],
      difficulties: ["none"],
      assignee: "me",
      tagIds: ["t1"],
      sort: "points",
      order: "asc",
    };
    const server = fakeApi({ [SEARCH]: { status: 200, data: challengePage() } });
    const { result } = renderHook(() => useChallenges(W, filters), {
      wrapper: withClient(testQueryClient()),
    });
    await waitFor(() => expect(result.current.isSuccess).toBe(true), { timeout: 3_000 });
    expect(lastBody(server, SEARCH)).toEqual({
      q: "heap uaf",
      categories: ["pwn"],
      statuses: ["todo"],
      difficulties: ["none"],
      tag_ids: ["t1"],
      assignee: "me",
      sort: "points",
      order: "asc",
      limit: 100,
      cursor: null,
    });
  });

  it("keeps the list while other filters load, but not in another workspace", async () => {
    const later = deferred<FakeReply>();
    const replies = [{ status: 200, data: challengePage({ items: [first] }) }, later.promise];
    fakeApi({
      [SEARCH]: () => replies.shift()!,
      "POST /workspaces/other/challenges/search": () => new Promise(() => {}),
    });
    const { result, rerender } = renderHook(({ slug, filters }) => useChallenges(slug, filters), {
      wrapper: withClient(testQueryClient()),
      initialProps: { slug: W, filters: NO_FILTERS },
    });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));

    const solved: ChallengeFilters = { ...NO_FILTERS, statuses: ["solved"] };
    rerender({ slug: W, filters: solved });
    expect(result.current.isPlaceholderData).toBe(true);
    expect(result.current.data?.items).toEqual([first]);

    rerender({ slug: "other", filters: solved });
    expect(result.current.data).toBeUndefined();
  });

  it("does not search again when the tab comes back, but refreshes a list without text", async () => {
    const server = fakeApi({ [SEARCH]: { status: 200, data: challengePage() } });
    const client = testQueryClient();
    const { result, rerender } = renderHook(({ filters }) => useChallenges(W, filters), {
      wrapper: withClient(client),
      initialProps: { filters: { ...NO_FILTERS, text: "heap" } },
    });
    const comeBack = () =>
      act(() => {
        focusManager.setFocused(false);
        focusManager.setFocused(true);
      });
    await waitFor(() => expect(result.current.isSuccess).toBe(true), { timeout: 3_000 });
    comeBack();
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    // Not even one that would wait for its turn.
    expect(client.isFetching()).toBe(0);
    expect(server.count(SEARCH)).toBe(1);

    rerender({ filters: NO_FILTERS });
    await waitFor(() => expect(result.current.isPlaceholderData).toBe(false));
    comeBack();
    await waitFor(() => expect(server.count(SEARCH)).toBe(3));
  });
});

it("reads the notes and the history page by page", async () => {
  const root = `/workspaces/${W}/challenges/one`;
  fakeApi({
    [`GET ${root}/notes`]: { status: 200, data: { notes: [{ id: "n1" }], next_cursor: "b" } },
    [`GET ${root}/notes?cursor=b`]: { status: 200, data: { notes: [{ id: "n1" }, { id: "n2" }] } },
    [`GET ${root}/activity`]: { status: 200, data: { items: [{ id: "e1" }], next_cursor: "b" } },
    [`GET ${root}/activity?cursor=b`]: { status: 200, data: { items: [{ id: "e2" }] } },
  });
  const { result } = renderHook(
    () => ({ notes: useNotes(W, "one"), events: useChallengeActivity(W, "one") }),
    { wrapper: withClient(testQueryClient()) },
  );
  await waitFor(() => expect(result.current.notes.hasNextPage).toBe(true));
  await waitFor(() => expect(result.current.events.hasNextPage).toBe(true));
  await act(() => result.current.notes.fetchNextPage());
  await act(() => result.current.events.fetchNextPage());
  await waitFor(() => expect(result.current.notes.data?.map(({ id }) => id)).toEqual(["n1", "n2"]));
  await waitFor(() => expect(result.current.events.data?.map(({ id }) => id)).toEqual(["e1", "e2"]));
});

it("forgets the challenges, the tags and the rest with the workspace", async () => {
  fakeApi({ [`POST /workspaces/${W}/leave`]: { status: 204 }, "GET /workspaces": { status: 200, data: [] } });
  const client = testQueryClient();
  const under = [
    challengeKeys.list(W, NO_FILTERS),
    challengeKeys.detail(W, "one"),
    challengeKeys.note(W, "one", "n1"),
    challengeKeys.attachments(W, "one"),
    tagKeys.list(W),
    workspaceKeys.storage(W),
    workspaceKeys.flagReveals(W),
  ];
  for (const key of under) client.setQueryData(key, {});
  const { result } = renderHook(() => useLeaveWorkspace(), { wrapper: withClient(client) });
  await act(() => result.current.mutateAsync(W));
  for (const key of under) expect(client.getQueryData(key)).toBeUndefined();
});
