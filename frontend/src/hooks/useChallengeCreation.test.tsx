// src/hooks/useChallengeCreation.test.tsx
import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useEffect, useRef } from "react";
import { Link, Route } from "react-router";
import { expect, it, vi } from "vitest";

import { useChallengeCreation } from "@/hooks/useChallengeCreation";
import { useChallengeFilters } from "@/hooks/useChallengeFilters";
import { useChallenges } from "@/hooks/useChallenges";
import { challengePage } from "@/test/api-fixtures";
import { fakeApi } from "@/test/fake-api";
import { renderRoute } from "@/test/render-route";

const LIST = "/w/acme/challenges";
const FILTERS = "?status=todo&view=board#q=heap+uaf";
const SEARCH = "POST /workspaces/acme/challenges/search";

/** The shape the list page will have, with the routes it will need. */
function setup(url: string) {
  const mounted = vi.fn();
  function Page() {
    const { filters } = useChallengeFilters();
    const list = useChallenges("acme", filters);
    const creation = useChallengeCreation("acme");
    const seen = useRef(false);
    useEffect(() => {
      if (!seen.current) mounted();
      seen.current = true;
    }, []);
    return (
      <>
        <p>{list.isSuccess ? "loaded" : "loading"}</p>
        <Link {...creation.link}>create</Link>
        {creation.isOpen && <button onClick={creation.close}>close</button>}
        {creation.isOpen && (
          <button
            onClick={() => {
              creation.close();
              creation.close();
            }}
          >
            close twice
          </button>
        )}
      </>
    );
  }
  const server = fakeApi({ [SEARCH]: { status: 200, data: challengePage() } });
  const view = renderRoute(
    url,
    <>
      <Route path={LIST} element={<Page />}>
        <Route path="new" element={null} />
      </Route>
      <Route path="*" element={<p>elsewhere</p>} />
    </>,
  );
  const address = () => {
    const { pathname, search, hash } = view.router.state.location;
    return pathname + search + hash;
  };
  return { ...view, server, mounted, address };
}

it("opens over the list and closes on it, with its filters and its text", async () => {
  const { address, server, mounted, router } = setup("/teams");
  await act(() => router.navigate(LIST + FILTERS));
  await screen.findByText("loaded");

  await userEvent.click(screen.getByRole("link", { name: "create" }));
  expect(address()).toBe(`${LIST}/new${FILTERS}`);
  await userEvent.click(screen.getByRole("button", { name: "close" }));
  await waitFor(() => expect(address()).toBe(LIST + FILTERS));

  // The list stayed: mounted once, loaded once, and never off the screen.
  expect(screen.getByText("loaded")).toBeVisible();
  expect(mounted).toHaveBeenCalledOnce();
  expect(server.count(SEARCH)).toBe(1);
  // The history is as it was: back leaves the list, and does not open the dialog again.
  await act(() => router.navigate(-1));
  expect(address()).toBe("/teams");
});

it("closes on the list when it was opened from a link, without going back", async () => {
  const { address, router } = setup("/teams");
  await act(() => router.navigate(`${LIST}/new${FILTERS}`));
  await userEvent.click(await screen.findByRole("button", { name: "close" }));
  await waitFor(() => expect(address()).toBe(LIST + FILTERS));
  await act(() => router.navigate(-1));
  expect(address()).toBe("/teams");
});

it("keeps filters that changed while it was open", async () => {
  const { address, router } = setup(LIST + FILTERS);
  await userEvent.click(screen.getByRole("link", { name: "create" }));
  const { state } = router.state.location;
  await act(() => router.navigate(`${LIST}/new?status=solved`, { replace: true, state }));
  await userEvent.click(screen.getByRole("button", { name: "close" }));
  await waitFor(() => expect(address()).toBe(`${LIST}?status=solved`));
});

it("goes back once, whatever the clicks", async () => {
  const { address, router } = setup("/teams");
  await act(() => router.navigate(LIST + FILTERS));
  await userEvent.click(screen.getByRole("link", { name: "create" }));
  await userEvent.click(screen.getByRole("button", { name: "close twice" }));
  await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
  expect(address()).toBe(LIST + FILTERS);
});

it("is closed everywhere else", () => {
  setup(`${LIST}?status=new`);
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
});
