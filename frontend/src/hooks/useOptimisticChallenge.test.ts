// src/hooks/useOptimisticChallenge.test.ts
import type { InfiniteData } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { challengeKeys } from "@/api/challenges";
import { useUnsolveChallenge, useUpdateChallenge } from "@/hooks/useChallengeWrites";
import { useChallenge, useChallenges } from "@/hooks/useChallenges";
import { useAssign, useSetChallengeStatus, useUnassign } from "@/hooks/useOptimisticChallenge";
import type { ChallengeAssignee, ChallengePage, ChallengeResponse } from "@/lib/api/types";
import { applyChallenge } from "@/lib/challenge-cache";
import { NO_FILTERS } from "@/lib/challenge-filters";
import { challengePage, challengeResponse, challengeSummary, person } from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

const W = "ctf-2026-cd34";
const C = "heap-101";
const ONE = `/workspaces/${W}/challenges/${C}`;
const at = { slug: W, challenge: C };
const LIST = challengeKeys.list(W, NO_FILTERS);
const DETAIL = challengeKeys.detail(W, C);

const assignee = (n: number): ChallengeAssignee => ({
  ...person({ user_id: `u${n}`, handle: `h${n}` }),
  assigned_at: `2026-10-02T10:00:0${n}Z`,
});

/** A cache holding the challenge in its detail and in a list, and the hooks over it. */
function setup<T>(hook: () => T, routes: Parameters<typeof fakeApi>[0], over: Partial<ChallengeResponse> = {}, count?: number) {
  const client = testQueryClient();
  const { assignees = [], status = "todo" } = over;
  const counts = { todo: 3, in_progress: 2, blocked: 1, solved: 4 };
  client.setQueryData(DETAIL, challengeResponse({ ...over }));
  client.setQueryData(LIST, {
    pages: [
      challengePage({
        counts,
        items: [
          challengeSummary({ status, assignees: assignees.slice(0, 5), assignee_count: count ?? assignees.length }),
          challengeSummary({ id: "c2", slug: "two" }),
        ],
      }),
      challengePage({ counts: null, category_counts: null, items: [] }),
    ],
    pageParams: [null, "b"],
  });
  const server = fakeApi(routes);
  const { result } = renderHook(hook, { wrapper: withClient(client) });
  const list = () => client.getQueryData<InfiniteData<ChallengePage>>(LIST)!.pages[0];
  const line = () => list().items[0];
  const detail = () => client.getQueryData<ChallengeResponse>(DETAIL)!;
  const names = (people: { handle: string }[]) => people.map(({ handle }) => handle).join(" ");
  return {
    client,
    server,
    result,
    list,
    detail,
    status: () => `${detail().status} ${line().status}`,
    people: () => `${names(detail().assignees)} | ${names(line().assignees)} +${line().assignee_count}`,
  };
}

/** Requests the test answers one by one, in the order they came. */
function held() {
  const waiting: ReturnType<typeof deferred<FakeReply>>[] = [];
  const route = () => {
    const answer = deferred<FakeReply>();
    waiting.push(answer);
    return answer.promise;
  };
  const answer = async (reply: FakeReply) => {
    await waitFor(() => expect(waiting.length).toBeGreaterThan(0));
    await act(async () => {
      waiting.shift()!.resolve(reply);
      // React Query tells its hooks one timer after each step. A single longer
      // delay could end before those on a busy machine; a chain of them cannot.
      for (let step = 0; step < 5; step++) await new Promise((done) => setTimeout(done, 0));
    });
  };
  return { route, answer, waiting };
}
const refusal = { status: 409, data: { error: "workspace_archived" } };
const accepted = (over: Partial<ChallengeResponse> = {}) => ({ status: 200, data: challengeResponse(over) });

describe("useSetChallengeStatus", () => {
  it("shows the status and the counts before the answer, and nothing else changes", async () => {
    const api = held();
    const { result, status, list } = setup(useSetChallengeStatus, { [`PATCH ${ONE}/status`]: api.route });
    act(() => result.current.mutate({ ...at, status: "blocked" }));
    await waitFor(() => expect(status()).toBe("blocked blocked"));
    expect(list().counts).toEqual({ todo: 2, in_progress: 2, blocked: 2, solved: 4 });
    expect(list().items[1].status).toBe("todo");
  });

  it("goes back on a refusal, counts included", async () => {
    const api = held();
    const { result, status, list } = setup(useSetChallengeStatus, { [`PATCH ${ONE}/status`]: api.route });
    act(() => result.current.mutate({ ...at, status: "blocked" }));
    await waitFor(() => expect(status()).toBe("blocked blocked"));
    await api.answer(refusal);
    expect(result.current.error).toMatchObject({ code: "workspace_archived" });
    expect(status()).toBe("todo todo");
    expect(list().counts).toEqual({ todo: 3, in_progress: 2, blocked: 1, solved: 4 });
  });

  it("sends the clicks one at a time, and the refusal of the first leaves the second", async () => {
    const api = held();
    const { result, status, server } = setup(useSetChallengeStatus, { [`PATCH ${ONE}/status`]: api.route });
    act(() => result.current.mutate({ ...at, status: "blocked" }));
    await waitFor(() => expect(status()).toBe("blocked blocked"));
    act(() => result.current.mutate({ ...at, status: "in_progress" }));
    await waitFor(() => expect(status()).toBe("in_progress in_progress"));
    expect(server.requests).toHaveLength(1);

    await api.answer(refusal);
    expect(status()).toBe("in_progress in_progress");
    // The second one refused as well: back to what the server has, not to the first click.
    await api.answer(refusal);
    expect(status()).toBe("todo todo");
  });

  it("keeps a later click on the same status when the first is refused", async () => {
    const api = held();
    const { result, status } = setup(useSetChallengeStatus, { [`PATCH ${ONE}/status`]: api.route });
    for (const next of ["blocked", "in_progress", "blocked"] as const) {
      act(() => result.current.mutate({ ...at, status: next }));
      await waitFor(() => expect(status()).toBe(`${next} ${next}`));
    }
    await api.answer(refusal);
    expect(status()).toBe("blocked blocked");
    await api.answer(accepted({ status: "in_progress" }));
    await api.answer(refusal);
    expect(status()).toBe("in_progress in_progress");
  });

  it("reads the server again after the last click only", async () => {
    const api = held();
    let status = "todo" as ChallengeResponse["status"];
    const { result, server, client } = setup(
      () => ({ set: useSetChallengeStatus(), shown: useChallenge(W, C).data?.status }),
      { [`PATCH ${ONE}/status`]: api.route, [`GET ${ONE}`]: () => accepted({ status }) },
    );
    await waitFor(() => expect(client.isFetching()).toBe(0));
    const reads = server.count(`GET ${ONE}`);
    act(() => result.current.set.mutate({ ...at, status: "blocked" }));
    act(() => result.current.set.mutate({ ...at, status: "in_progress" }));
    await waitFor(() => expect(result.current.shown).toBe("in_progress"));

    status = "blocked";
    await api.answer(accepted({ status }));
    expect(result.current.shown).toBe("in_progress");
    expect(server.count(`GET ${ONE}`)).toBe(reads);

    status = "in_progress";
    await api.answer(accepted({ status }));
    await waitFor(() => expect(server.count(`GET ${ONE}`)).toBe(reads + 1));
    expect(result.current.shown).toBe("in_progress");
  });

  it("reads a challenge again even while another one still changes", async () => {
    const api = held();
    const { result, client } = setup(useSetChallengeStatus, {
      [`PATCH ${ONE}/status`]: api.route,
      [`PATCH /workspaces/${W}/challenges/two/status`]: api.route,
      [`GET ${ONE}`]: accepted({ status: "blocked", points: 999 }),
    });
    const { result: shown } = renderHook(() => useChallenge(W, C), { wrapper: withClient(client) });
    await waitFor(() => expect(client.isFetching()).toBe(0));
    client.setQueryData(DETAIL, challengeResponse({ points: 1 }));
    act(() => result.current.mutate({ ...at, status: "blocked" }));
    act(() => result.current.mutate({ slug: W, challenge: "two", status: "blocked" }));
    await api.answer(accepted());
    await waitFor(() => expect(shown.current.data?.points).toBe(999));
  });

  it("drops a read that left before the click", async () => {
    const api = held();
    const read = held();
    const { result, client, detail } = setup(useSetChallengeStatus, {
      [`PATCH ${ONE}/status`]: api.route,
      [`GET ${ONE}`]: read.route,
    });
    renderHook(() => useChallenge(W, C), { wrapper: withClient(client) });
    await waitFor(() => expect(read.waiting).toHaveLength(1));
    act(() => result.current.mutate({ ...at, status: "blocked" }));
    await waitFor(() => expect(detail().status).toBe("blocked"));
    await read.answer(accepted({ status: "todo" }));
    expect(detail().status).toBe("blocked");
  });

  it("drops a read of the lists too, and has none sent by another write meanwhile", async () => {
    const api = held();
    const read = held();
    const search = `POST /workspaces/${W}/challenges/search`;
    const { result, client, server, list } = setup(useSetChallengeStatus, {
      [`PATCH ${ONE}/status`]: api.route,
      [search]: read.route,
    });
    renderHook(() => useChallenges(W, NO_FILTERS), { wrapper: withClient(client) });
    await waitFor(() => expect(read.waiting).toHaveLength(1));
    act(() => result.current.mutate({ ...at, status: "blocked" }));
    await waitFor(() => expect(list().items[0].status).toBe("blocked"));
    await read.answer({ status: 200, data: challengePage({ items: [challengeSummary({ status: "todo" })] }) });
    expect(list().items[0].status).toBe("blocked");

    await act(() => applyChallenge(client, W, challengeResponse({ slug: "two" })));
    expect(server.count(search)).toBe(1);
    await api.answer(accepted({ status: "blocked" }));
    await waitFor(() => expect(server.count(search)).toBe(2));
  });

  it("counts nothing for the status it already has", async () => {
    const api = held();
    const { result, list } = setup(useSetChallengeStatus, { [`PATCH ${ONE}/status`]: api.route });
    act(() => result.current.mutate({ ...at, status: "todo" }));
    await api.answer(accepted());
    expect(list().counts).toEqual({ todo: 3, in_progress: 2, blocked: 1, solved: 4 });
  });

  it("sends a change of a challenge the cache does not have", async () => {
    const { result, server } = setup(useSetChallengeStatus, {
      [`PATCH /workspaces/${W}/challenges/unknown/status`]: refusal,
    });
    await act(() => result.current.mutateAsync({ slug: W, challenge: "unknown", status: "blocked" }).catch(() => null));
    expect(server.requests).toHaveLength(1);
  });
});

describe("the answer of a status change that comes after a solve", () => {
  const solved = challengeResponse({ status: "solved", updated_at: "2026-10-02T10:00:02Z" });

  it.each([
    ["accepted", accepted({ status: "blocked", updated_at: "2026-10-02T10:00:01Z" })],
    ["refused", { status: 409, data: { error: "solved_status_locked" } }],
  ])("leaves the challenge solved: %s", async (_name, late) => {
    const api = held();
    const { result, client, detail } = setup(useSetChallengeStatus, { [`PATCH ${ONE}/status`]: api.route });
    act(() => result.current.mutate({ ...at, status: "blocked" }));
    await waitFor(() => expect(detail().status).toBe("blocked"));
    await act(() => applyChallenge(client, W, solved));
    await api.answer(late);
    await waitFor(() => expect(result.current.isPending).toBe(false));
    expect(detail().status).toBe("solved");
  });

  it("nor does the late answer of any other write open it again", async () => {
    const api = held();
    const { result, client, detail } = setup(useUpdateChallenge, { [`PATCH ${ONE}`]: api.route });
    act(() => result.current.mutate({ ...at, patch: { points: 5 } }));
    await act(() => applyChallenge(client, W, solved));
    await api.answer(accepted({ status: "blocked", points: 5, updated_at: "2026-10-02T10:00:01Z" }));
    expect(detail().status).toBe("solved");
    // Its change is not lost: the detail is read again.
    expect(client.getQueryState(DETAIL)?.isInvalidated).toBe(true);
  });

  it("nor a read that left before the write", async () => {
    const read = held();
    const { result, client, detail } = setup(useUnsolveChallenge, {
      [`GET ${ONE}`]: read.route,
      [`DELETE ${ONE}/solve`]: accepted({ status: "in_progress" }),
    });
    renderHook(() => useChallenge(W, C), { wrapper: withClient(client) });
    await waitFor(() => expect(read.waiting).toHaveLength(1));
    await act(() => result.current.mutateAsync(at));
    await read.answer(accepted({ status: "solved" }));
    expect(detail().status).toBe("in_progress");
  });
});

describe("useAssign and useUnassign", () => {
  const useBoth = () => ({ assign: useAssign(), unassign: useUnassign() });
  const member = { ...assignee(9), role: "admin", joined_at: "2026-01-01T00:00:00Z" };
  const ADD = `POST ${ONE}/assignees/u9`;

  it("shows the person at once, with nothing else of the member, and goes back on a refusal", async () => {
    const api = held();
    const { result, people, detail } = setup(useBoth, { [ADD]: api.route }, { assignees: [assignee(1)] });
    act(() => result.current.assign.mutate({ ...at, person: member }));
    await waitFor(() => expect(people()).toBe("h1 h9 | h1 h9 +2"));
    expect(Object.keys(detail().assignees[1]).sort()).toEqual(Object.keys(assignee(1)).sort());
    await api.answer({ status: 422, data: { error: "assignee_read_only" } });
    expect(people()).toBe("h1 | h1 +1");
  });

  it("counts a sixth one in the list, which names five", async () => {
    const api = held();
    const five = [1, 2, 3, 4, 5].map(assignee);
    const { result, people } = setup(useBoth, { [ADD]: api.route }, { assignees: five });
    act(() => result.current.assign.mutate({ ...at, person: member }));
    await waitFor(() => expect(people()).toBe("h1 h2 h3 h4 h5 h9 | h1 h2 h3 h4 h5 +6"));
    await api.answer(refusal);
    expect(people()).toBe("h1 h2 h3 h4 h5 | h1 h2 h3 h4 h5 +5");
  });

  it("does not count twice someone already assigned", async () => {
    const api = held();
    const { result, people } = setup(useBoth, { [`POST ${ONE}/assignees/u1`]: api.route }, { assignees: [assignee(1)] });
    act(() => result.current.assign.mutate({ ...at, person: assignee(1) }));
    await waitFor(() => expect(api.waiting).toHaveLength(1));
    expect(people()).toBe("h1 | h1 +1");
    await api.answer(refusal);
    expect(people()).toBe("h1 | h1 +1");
  });

  it("takes someone out at once, and puts them back in their place", async () => {
    const api = held();
    const { result, people } = setup(useBoth, { [`DELETE ${ONE}/assignees/u1`]: api.route }, { assignees: [1, 2].map(assignee) });
    act(() => result.current.unassign.mutate({ ...at, userId: "u1" }));
    await waitFor(() => expect(people()).toBe("h2 | h2 +1"));
    await api.answer(refusal);
    expect(people()).toBe("h1 h2 | h1 h2 +2");
  });

  it("goes back to nobody when adding then removing are both refused", async () => {
    const api = held();
    const { result, people } = setup(useBoth, { [ADD]: api.route, [`DELETE ${ONE}/assignees/u9`]: api.route });
    act(() => result.current.assign.mutate({ ...at, person: member }));
    await waitFor(() => expect(people()).toBe("h9 | h9 +1"));
    act(() => result.current.unassign.mutate({ ...at, userId: "u9" }));
    await waitFor(() => expect(people()).toBe(" |  +0"));
    await api.answer(refusal);
    await api.answer(refusal);
    expect(people()).toBe(" |  +0");
  });

  it("keeps the change of one person when another's is refused", async () => {
    const api = held();
    const { result, people } = setup(useBoth, { [ADD]: api.route, [`DELETE ${ONE}/assignees/u1`]: api.route }, { assignees: [assignee(1)] });
    act(() => result.current.assign.mutate({ ...at, person: member }));
    await waitFor(() => expect(people()).toBe("h1 h9 | h1 h9 +2"));
    act(() => result.current.unassign.mutate({ ...at, userId: "u1" }));
    await waitFor(() => expect(people()).toBe("h9 | h9 +1"));
    await api.answer(refusal);
    expect(people()).toBe(" |  +0");
  });

  it.each([
    ["taken out", "unassign", `DELETE ${ONE}/assignees/u9`, 6],
    ["added", "assign", ADD, 8],
  ] as const)("without the detail, trusts the count of a list that does not name everyone: %s", async (_name, write, route, count) => {
    const api = held();
    const five = [1, 2, 3, 4, 5].map(assignee);
    const { result, client, list } = setup(useBoth, { [route]: api.route }, { assignees: five }, 7);
    client.removeQueries({ queryKey: DETAIL, exact: true });
    act(() => {
      if (write === "assign") result.current.assign.mutate({ ...at, person: member });
      else result.current.unassign.mutate({ ...at, userId: "u9" });
    });
    await waitFor(() => expect(list().items[0].assignee_count).toBe(count));
    expect(list().items[0].assignees).toHaveLength(5);
    await api.answer(refusal);
    expect(list().items[0].assignee_count).toBe(7);
  });
});
