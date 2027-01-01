// src/lib/session-end.test.ts
import { expect, it, vi } from "vitest";

import { onSessionEnd, runSessionEnd, sameSession } from "@/lib/session-end";

it("runs every cleanup still asked for, even after one that fails", () => {
  const reported = vi.fn();
  vi.stubGlobal("reportError", reported);
  const [gone, last] = [vi.fn(), vi.fn()];
  const undo = [
    onSessionEnd(() => {
      throw new Error("broken");
    }),
    onSessionEnd(gone),
    onSessionEnd(last),
  ];
  undo[1]();
  runSessionEnd();
  for (const off of undo) off();
  expect(gone).not.toHaveBeenCalled();
  expect(last).toHaveBeenCalledOnce();
  expect(reported).toHaveBeenCalledOnce();
});

it("tells a session from the next one", () => {
  const same = sameSession();
  expect(same()).toBe(true);
  runSessionEnd();
  expect(same()).toBe(false);
  expect(sameSession()()).toBe(true);
});
