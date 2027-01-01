// src/hooks/useChallengeRights.test.tsx
import { act } from "@testing-library/react";
import { useState } from "react";
import { Route } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { useChallengeRights } from "@/hooks/useChallengeRights";
import type { WorkspaceResponse } from "@/lib/api/types";
import type { ChallengeRights } from "@/lib/challenge-rights";
import { challengeSummary, ME_ID, person, workspaceResponse } from "@/test/api-fixtures";
import { renderRoute } from "@/test/render-route";

beforeEach(() => void vi.useFakeTimers({ now: Date.parse("2027-01-01T00:00:00Z") }));
afterEach(() => void vi.useRealTimers());

function setup(overrides: Partial<WorkspaceResponse>) {
  const seen: ChallengeRights[] = [];
  let change!: (overrides: Partial<WorkspaceResponse>) => void;
  function Page() {
    const [workspace, setWorkspace] = useState(() => workspaceResponse({ my_role: "member", ...overrides }));
    change = (next) => setWorkspace({ ...workspace, ...next });
    seen.push(useChallengeRights(workspace));
    return null;
  }
  renderRoute("/", <Route path="*" element={<Page />} />);
  return Object.assign(seen, { change: (next: Partial<WorkspaceResponse>) => act(() => change(next)) });
}

it("knows the caller", () => {
  const seen = setup({});
  const { remove } = seen.at(-1)!.challenge(challengeSummary({ created_by: person({ user_id: ME_ID }) }));
  expect(remove.allowed).toBe(true);
});

it("locks the page when the event ends, without a reload", () => {
  const seen = setup({ lock_after_end: true, ends_at: "2027-01-01T01:00:00Z" });
  expect(seen.at(-1)!.create.allowed).toBe(true);
  act(() => vi.advanceTimersByTime(60 * 60_000));
  expect(seen.at(-1)!.create.reason).toBe("challenge_locked");
});

it("waits for an end six weeks away, which is more than one timer can", () => {
  const seen = setup({ lock_after_end: true, ends_at: "2027-02-15T00:00:00Z" });
  act(() => vi.advanceTimersByTime(1_000));
  expect(seen).toHaveLength(1);
  for (const days of [25, 20]) act(() => vi.advanceTimersByTime(days * 24 * 60 * 60_000));
  expect(seen.at(-1)!.create.reason).toBe("challenge_locked");
});

it("follows an end that is moved while the page is open", () => {
  const seen = setup({ lock_after_end: true, ends_at: "2027-01-02T00:00:00Z" });
  act(() => vi.advanceTimersByTime(2 * 60 * 60_000));
  seen.change({ ends_at: "2027-01-01T01:00:00Z" });
  act(() => vi.advanceTimersByTime(0));
  expect(seen.at(-1)!.create.reason).toBe("challenge_locked");
});

it("sets no timer for an end that locks nothing", () => {
  setup({ lock_after_end: false, ends_at: "2027-01-01T01:00:00Z" });
  expect(vi.getTimerCount()).toBe(0);
});
