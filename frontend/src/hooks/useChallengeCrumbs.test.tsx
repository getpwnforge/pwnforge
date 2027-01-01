// src/hooks/useChallengeCrumbs.test.tsx
import { Outlet, Route } from "react-router";
import { expect, it } from "vitest";

import { useChallengeCrumbs } from "@/hooks/useChallengeCrumbs";
import { workspaceResponse } from "@/test/api-fixtures";
import { renderRoute } from "@/test/render-route";

it("leads from the workspace to the list, then to the challenge", () => {
  const seen: unknown[] = [];
  function Page() {
    seen.push(useChallengeCrumbs(), useChallengeCrumbs({ name: "Heap 101" }));
    return null;
  }
  renderRoute(
    "/",
    <Route element={<Outlet context={workspaceResponse({ name: "Acme", slug: "acme" })} />}>
      <Route path="*" element={<Page />} />
    </Route>,
  );
  const acme = { label: "Acme", to: "/w/acme" };
  expect(seen.slice(0, 2)).toEqual([
    [acme, { label: "Challenges" }],
    [acme, { label: "Challenges", to: "/w/acme/challenges" }, { label: "Heap 101" }],
  ]);
});
