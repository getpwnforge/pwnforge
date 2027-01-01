import { act, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, useLocation } from "react-router";
import { beforeEach, expect, it, vi } from "vitest";

import { AppShell } from "@/components/layout/AppShell";
import { TooltipProvider } from "@/components/ui/tooltip";
import i18n from "@/lib/i18n";
import { fakeApi } from "@/test/fake-api";
import { renderRoute } from "@/test/render-route";

const t = (key: string) => i18n.t(key);
let broken = true;
// A page reads its address: it is drawn again when its filters change.
function Page() {
  useLocation();
  if (broken) throw new Error("broken");
  return <p>the page</p>;
}

beforeEach(() => {
  broken = true;
  vi.spyOn(console, "error").mockImplementation(() => {});
});

function setup() {
  const list = { status: 200, data: [] };
  fakeApi({
    "GET /teams": list,
    "GET /workspaces": list,
    "GET /teams/invitations/pending": list,
    "GET /workspaces/invitations/pending": list,
  });
  return renderRoute(
    "/broken",
    <Route
      element={
        <TooltipProvider>
          <AppShell />
        </TooltipProvider>
      }
    >
      <Route path="/broken" element={<Page />} />
      <Route path="*" element={<p>another page</p>} />
    </Route>,
  );
}

it("keeps the sidebar when a page fails, and leaves the error with the page", async () => {
  setup();
  expect(await screen.findByRole("alert")).toHaveTextContent(t("common:pageFailed.title"));
  await userEvent.click(screen.getByRole("link", { name: t("nav:sidebar.teams") }));
  expect(screen.getByText("another page")).toBeVisible();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("shows the page again on demand, and when its filters change", async () => {
  const { router } = setup();
  broken = false;
  await userEvent.click(await screen.findByRole("button", { name: t("common:pageFailed.retry") }));
  expect(screen.getByText("the page")).toBeVisible();

  broken = true;
  await act(() => router.navigate("/broken?status=a"));
  expect(screen.getByRole("alert")).toBeVisible();
  broken = false;
  await act(() => router.navigate("/broken?status=b"));
  expect(screen.getByText("the page")).toBeVisible();
});
