// src/lib/challenge-display.test.ts
import { describe, expect, it } from "vitest";

import { categoryColor, toAvatar } from "@/lib/challenge-display";

const person = { user_id: "u1", handle: "nora", first_name: "", last_name: "", avatar_version: null };

describe("toAvatar", () => {
  it("names a person without a name by their handle, with no picture", () => {
    expect(toAvatar(person)).toEqual({ id: "u1", name: "nora", src: null });
  });

  it("builds the address of the picture from its version", () => {
    expect(toAvatar({ ...person, avatar_version: "v2" }).src).toBe("/api/v1/avatars/users/u1/v2/64.webp");
  });
});

describe("categoryColor", () => {
  const categories = [
    { slug: "pwn", color: "rose" },
    { slug: "odd", color: "red; background: url(//evil.example)" },
  ];

  it("is the one the API names", () => {
    expect(categoryColor(categories, "pwn")).toBe("rose");
  });

  it("is nothing for an unknown category, or for what is not a colour of the palette", () => {
    expect(categoryColor(categories, "osint")).toBeUndefined();
    expect(categoryColor(categories, "odd")).toBeUndefined();
  });
});
