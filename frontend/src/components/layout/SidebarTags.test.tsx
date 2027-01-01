import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route } from "react-router";
import { expect, it, vi } from "vitest";

import { SidebarTags } from "@/components/layout/SidebarTags";
import { SidebarProvider } from "@/components/ui/sidebar";
import type { TagResponse } from "@/lib/api/types";
import { readFilters } from "@/lib/challenge-filters";
import { fakeApi } from "@/test/fake-api";
import { renderRoute } from "@/test/render-route";

const tag = (slug: string, at: number, is_system = false): TagResponse => ({
  id: `01900000-0000-7000-8000-0000000000${String(at).padStart(2, "0")}`,
  slug,
  is_system,
});

function setup(tags: TagResponse[]) {
  const onNavigate = vi.fn();
  const server = fakeApi({ "GET /workspaces/acme/tags": { status: 200, data: tags } });
  const view = renderRoute(
    "/",
    <Route
      path="*"
      element={
        <SidebarProvider>
          <SidebarTags slug="acme" onNavigate={onNavigate} />
        </SidebarProvider>
      }
    />,
  );
  return { ...view, server, onNavigate };
}

it("shows the first eight tags of the workspace, by name, without those of the instance", async () => {
  const names = ["uaf", "rop", "heap", "aes", "jwt", "lfi", "ssti", "xxe", "zip"];
  setup([tag("buffer-overflow", 90, true), ...names.map((name, at) => tag(name, at + 10))]);
  const links = await screen.findAllByRole("link");
  expect(links.map((link) => link.textContent)).toEqual([
    "aes", "heap", "jwt", "lfi", "rop", "ssti", "uaf", "xxe",
  ]);
});

it("leads to the challenges that carry the tag", async () => {
  const heap = tag("heap", 1);
  const { router, onNavigate } = setup([heap]);
  await userEvent.click(await screen.findByRole("link", { name: "heap" }));
  expect(router.state.location.pathname).toBe("/w/acme/challenges");
  expect(readFilters(router.state.location.search, "").tagIds).toEqual([heap.id]);
  expect(onNavigate).toHaveBeenCalledOnce();
});

it("shows nothing, not even its title, without a tag of the workspace", async () => {
  const { server } = setup([tag("buffer-overflow", 90, true)]);
  await waitFor(() => expect(server.requests).toHaveLength(1));
  expect(screen.queryByText("Tags")).not.toBeInTheDocument();
});
