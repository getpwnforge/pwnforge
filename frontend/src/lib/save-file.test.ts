// src/lib/save-file.test.ts
import { afterEach, describe, expect, it, vi } from "vitest";

import { offeredName, saveFile } from "@/lib/save-file";

afterEach(() => void vi.useRealTimers());

describe("the name offered", () => {
  const bytes = (name: string) => new TextEncoder().encode(name).length;

  it("is the file's own, unless Chromium would cancel the download for it", () => {
    expect(offeredName("chall.zip")).toBe("chall.zip");
    const long = offeredName(`${"題".repeat(251)}.zip`);
    expect(long).toBe(`${"題".repeat(65)}.zip`);
    expect(bytes(long)).toBeLessThanOrEqual(200);
  });

  it("keeps no extension that is none", () => {
    expect(offeredName("a".repeat(255))).toBe("a".repeat(200));
    expect(offeredName(`a.${"b".repeat(250)}`)).toBe(`a.${"b".repeat(198)}`);
  });
});

it("has the file saved, never opened, and lets it go afterwards", () => {
  vi.useFakeTimers();
  const given: Blob[] = [];
  const revoke = vi.fn();
  vi.stubGlobal(
    "URL",
    Object.assign(URL, {
      createObjectURL: (blob: Blob) => {
        given.push(blob);
        return "blob:one";
      },
      revokeObjectURL: revoke,
    }),
  );
  const clicked: HTMLAnchorElement[] = [];
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
    clicked.push(this);
  });

  saveFile(new Blob(["<script>1</script>"], { type: "text/html" }), `${"a".repeat(250)}.html`);

  expect(given[0].type).toBe("application/octet-stream");
  expect(given[0].size).toBe(18);
  expect(clicked.map(({ href, download }) => ({ href, download }))).toEqual([
    { href: "blob:one", download: `${"a".repeat(195)}.html` },
  ]);
  expect(revoke).not.toHaveBeenCalled();
  vi.advanceTimersByTime(60_000);
  expect(revoke).toHaveBeenCalledWith("blob:one");
});
