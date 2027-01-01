// src/hooks/useChallengeFilters.test.tsx
import { act } from "@testing-library/react";
import { Route } from "react-router";
import { beforeEach, afterEach, expect, it, vi } from "vitest";

import { useChallengeFilters, type ChallengeFiltersState } from "@/hooks/useChallengeFilters";
import { renderRoute } from "@/test/render-route";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

const wait = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

function setup(url: string) {
  const seen = { current: null as unknown as ChallengeFiltersState };
  function Page() {
    seen.current = useChallengeFilters();
    return null;
  }
  const { router } = renderRoute(url, <Route path="*" element={<Page />} />);
  const address = () => router.state.location.search + router.state.location.hash;
  return { seen, router, address };
}

it("starts from the address", () => {
  const { seen } = setup("/w/acme/challenges?status=todo&tag=nope#q=heap");
  expect(seen.current).toMatchObject({ text: "heap", activeCount: 1, isTyping: false });
  expect(seen.current.filters).toMatchObject({ text: "heap", statuses: ["todo"], tagIds: [] });
});

it("writes the text once the typing stops, and shows it meanwhile", async () => {
  const { seen, address } = setup("/w/acme/challenges?status=todo");
  for (const text of ["x", "xs", "xss"]) {
    act(() => seen.current.setText(text));
    await wait(200);
  }
  expect(seen.current).toMatchObject({ text: "xss", isTyping: true });
  expect(address()).toBe("?status=todo");
  await wait(100);
  expect(address()).toBe("?status=todo#q=xss");
  expect(seen.current).toMatchObject({ text: "xss", isTyping: false });
  expect(seen.current.filters.text).toBe("xss");
});

it("keeps both of two changes made at once, and the text being typed", async () => {
  const { seen, address } = setup("/w/acme/challenges");
  act(() => seen.current.setText("xss"));
  act(() => {
    seen.current.setFilters({ categories: ["web"] });
    seen.current.setFilters({ difficulties: ["hard"] });
  });
  await wait(300);
  expect(address()).toBe("?category=web&difficulty=hard#q=xss");
});

it("shows a text the API would refuse with its error, and keeps the last list", async () => {
  const { seen, address } = setup("/w/acme/challenges#q=xss");
  act(() => seen.current.setText("a b c d e"));
  await wait(1_000);
  expect(seen.current).toMatchObject({ text: "a b c d e", textError: "too_many_words", isTyping: false });
  expect(seen.current.filters.text).toBe("xss");
  expect(address()).toBe("#q=xss");
});

it("does not search for a refused text found in the address", () => {
  const { seen } = setup("/w/acme/challenges#q=a+b+c+d+e");
  expect(seen.current).toMatchObject({ text: "a b c d e", textError: "too_many_words" });
  expect(seen.current.filters.text).toBe("");
});

it("clears the text and the choices, not the sort", async () => {
  const { seen, address } = setup("/w/acme/challenges?view=board&status=todo&sort=points#q=xss");
  act(() => seen.current.setText("other"));
  act(() => seen.current.clear());
  await wait(1_000);
  expect(address()).toBe("?view=board&sort=points");
  expect(seen.current).toMatchObject({ text: "", activeCount: 0 });
});

it("adds nothing to the history, and keeps what the entry carries", async () => {
  const { seen, router } = setup("/teams");
  await act(() => router.navigate("/w/acme/challenges", { state: { from: "here" } }));
  act(() => seen.current.setFilters({ statuses: ["todo"] }));
  await wait(0);
  expect(router.state.location).toMatchObject({ search: "?status=todo", state: { from: "here" } });
  await act(() => router.navigate(-1));
  expect(router.state.location.pathname).toBe("/teams");
});
