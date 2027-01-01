// src/hooks/useTabParam.test.tsx
import { act } from "@testing-library/react";
import { Route } from "react-router";
import { expect, it } from "vitest";

import { useTabParam } from "@/hooks/useTabParam";
import { renderRoute } from "@/test/render-route";

const TABS = ["notes", "files", "history"] as const;

function setup(url: string, name?: string) {
  const seen = { current: null as unknown as ReturnType<typeof useTabParam<(typeof TABS)[number]>> };
  function Page() {
    seen.current = useTabParam(TABS, "notes", name);
    return null;
  }
  const { router } = renderRoute(url, <Route path="*" element={<Page />} />);
  const address = () => router.state.location.search + router.state.location.hash;
  return { seen, router, address };
}

it("reads the tab, and falls back on an unknown one", () => {
  expect(setup("/x?tab=files").seen.current[0]).toBe("files");
  expect(setup("/x?tab=admin").seen.current[0]).toBe("notes");
  expect(setup("/x").seen.current[0]).toBe("notes");
  expect(setup("/x?tab=files&view=history", "view").seen.current[0]).toBe("history");
});

it("changes the tab alone: the rest of the address and the history stay", async () => {
  const { seen, router, address } = setup("/before");
  await act(() => router.navigate("/x?status=todo#q=heap", { state: { from: "here" } }));
  act(() => seen.current[1]("files"));
  expect(seen.current[0]).toBe("files");
  expect(address()).toBe("?status=todo&tab=files#q=heap");
  expect(router.state.location.state).toEqual({ from: "here" });

  act(() => seen.current[1]("notes"));
  expect(address()).toBe("?status=todo#q=heap");
  await act(() => router.navigate(-1));
  expect(router.state.location.pathname).toBe("/before");
});
