// src/hooks/useChallengeSearch.test.tsx
// `useChallenges` with a text: the turns of `searchGate`, seen from a page.
import { render, screen, waitFor } from "@testing-library/react";
import { StrictMode } from "react";
import { expect, it } from "vitest";

import { useChallenges } from "@/hooks/useChallenges";
import { NO_FILTERS } from "@/lib/challenge-filters";
import { searchGate, type SearchOrigin } from "@/lib/search-gate";
import { challengePage, challengeSummary } from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

const SEARCH = "POST /workspaces/acme/challenges/search";
const answer = (name: string): FakeReply => ({
  status: 200,
  data: challengePage({ items: [challengeSummary({ id: name, name })] }),
});

function Results({ text, origin, id = origin }: Readonly<{ text: string; origin?: SearchOrigin; id?: string }>) {
  const { data, status, error } = useChallenges("acme", { ...NO_FILTERS, text }, { origin });
  const names = data?.items.map(({ name }) => name).join();
  return <output data-testid={id}>{names ?? (error ? error.name : status)}</output>;
}
const shown = (id: string) => screen.getByTestId(id).textContent;
const texts = (server: ReturnType<typeof fakeApi>) =>
  server.requests.map(({ body }) => (body as { q?: string }).q);

it("answers the list and the palette when both search at the same time", async () => {
  const first = deferred<FakeReply>();
  const replies = [first.promise, answer("from palette"), answer("from list")];
  const server = fakeApi({ [SEARCH]: () => replies.shift()! });
  const both = (text: string) => (
    <>
      <Results text={text} origin="list" />
      <Results text="xss" origin="palette" />
    </>
  );
  const view = render(both("heap"), { wrapper: withClient(testQueryClient()) });
  await waitFor(() => expect(server.requests).toHaveLength(1));
  // Typing in the list while the palette waits does not take its turn.
  view.rerender(both("heap uaf"));
  first.resolve(answer("too late"));

  await waitFor(() => expect(shown("palette")).toBe("from palette"));
  await waitFor(() => expect(shown("list")).toBe("from list"));
  expect(texts(server)).toEqual(["heap", "xss", "heap uaf"]);
});

it("answers every list in the end, even of the same origin", async () => {
  const server = fakeApi({ [SEARCH]: () => answer("found") });
  const client = testQueryClient();
  // The delays of the app between two tries: a dropped search waits its turn.
  client.setDefaultOptions({});
  render(
    <>
      <Results text="a" id="one" />
      <Results text="b" id="two" />
      <Results text="c" id="three" />
    </>,
    { wrapper: withClient(client) },
  );
  for (const id of ["one", "two", "three"]) {
    await waitFor(() => expect(shown(id)).toBe("found"), { timeout: 10_000 });
  }
  expect(new Set(texts(server))).toEqual(new Set(["a", "b", "c"]));
});

it("shows an error, and not an endless wait, when its turn never comes", async () => {
  fakeApi({ [SEARCH]: () => new Promise(() => {}) });
  render(<Results text="a" id="one" />, { wrapper: withClient(testQueryClient()) });
  const rival = setInterval(() => {
    searchGate.run("list", () => new Promise(() => {})).catch(() => {});
  }, 1);
  try {
    render(<Results text="b" id="two" />, { wrapper: withClient(testQueryClient()) });
    await waitFor(() => expect(shown("two")).toBe("SearchDropped"));
  } finally {
    clearInterval(rival);
  }
});

it("shows the last text when the filters change while it waits", async () => {
  const server = fakeApi({ [SEARCH]: () => answer("found") });
  const view = render(<Results text="a" id="one" />, { wrapper: withClient(testQueryClient()) });
  for (const text of ["ab", "abc"]) view.rerender(<Results text={text} id="one" />);
  await waitFor(() => expect(server.requests).toHaveLength(2));
  expect(texts(server)).toEqual(["a", "abc"]);
  await waitFor(() => expect(shown("one")).toBe("found"));
});

it("finishes when the page mounts twice, as in strict mode, or comes back", async () => {
  const server = fakeApi({ [SEARCH]: () => answer("found") });
  const wrapper = withClient(testQueryClient());
  const first = render(
    <StrictMode>
      <Results text="a" id="one" />
    </StrictMode>,
    { wrapper },
  );
  await waitFor(() => expect(shown("one")).toBe("found"));
  first.unmount();

  const second = render(<Results text="b" id="one" />, { wrapper });
  second.unmount();
  render(<Results text="b" id="one" />, { wrapper });
  await waitFor(() => expect(shown("one")).toBe("found"));
  expect(server.requests.length).toBeLessThanOrEqual(4);
});

it("sends a list without a text at once, whatever waits", async () => {
  const server = fakeApi({ [SEARCH]: () => new Promise(() => {}) });
  render(
    <>
      <Results text="a" id="one" />
      <Results text="" id="two" />
      <Results text="   " id="three" />
    </>,
    { wrapper: withClient(testQueryClient()) },
  );
  await waitFor(() => expect(texts(server)).toEqual(["a", undefined, undefined]));
});
