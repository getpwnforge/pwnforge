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

it("shows eight tags by name, those of the workspace first, and the others on demand", async () => {
  const names = ["uaf", "rop", "heap", "aes", "jwt", "lfi", "ssti", "xxe", "zip"];
  setup([tag("buffer-overflow", 90, true), ...names.map((name, at) => tag(name, at + 10))]);
  const first = ["aes", "heap", "jwt", "lfi", "rop", "ssti", "uaf", "xxe"];
  const shown = () => screen.getAllByRole("link").map((link) => link.textContent);
  const toggle = await screen.findByRole("button");

  expect(toggle).toHaveTextContent("+2");
  expect(shown()).toEqual(first);
  await userEvent.click(toggle);
  expect(shown()).toEqual([...first, "zip", "buffer-overflow"]);
  await userEvent.click(toggle);
  expect(shown()).toEqual(first);
});

it("tells a tag of the instance from one of the workspace", async () => {
  setup([tag("buffer-overflow", 90, true), tag("heap", 1)]);
  const [mine, shared, ...rest] = await screen.findAllByRole("link");
  expect(rest).toEqual([]);
  expect([mine.textContent, shared.textContent]).toEqual(["heap", "buffer-overflow"]);
  expect(shared.className).not.toBe(mine.className);
});

it("leads to the challenges that carry the tag", async () => {
  const heap = tag("heap", 1);
  const { router, onNavigate } = setup([heap]);
  await userEvent.click(await screen.findByRole("link", { name: "heap" }));
  expect(router.state.location.pathname).toBe("/w/acme/challenges");
  expect(readFilters(router.state.location.search, "").tagIds).toEqual([heap.id]);
  expect(onNavigate).toHaveBeenCalledOnce();
});

it("shows nothing, not even its title, without a tag", async () => {
  const { server } = setup([]);
  await waitFor(() => expect(server.requests).toHaveLength(1));
  expect(screen.queryByText("Tags")).not.toBeInTheDocument();
});
