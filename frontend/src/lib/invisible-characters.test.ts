// src/lib/invisible-characters.test.ts
import { describe, expect, it } from "vitest";

import { splitInvisible } from "@/lib/invisible-characters";

describe("splitInvisible", () => {
  it.each([
    ["right-to-left override", 0x202e],
    ["first strong isolate", 0x2068],
    ["arabic letter mark", 0x61c],
    ["zero width space", 0x200b],
    ["zero width joiner", 0x200d],
    ["byte order mark", 0xfeff],
    ["soft hyphen", 0xad],
    ["variation selector", 0xfe0f],
    ["variation selector of the other plane", 0xe0100],
    ["tag letter", 0xe0041],
    ["grapheme joiner", 0x34f],
    ["hangul filler", 0x3164],
    ["blank braille", 0x2800],
    ["no-break space", 0xa0],
    ["ideographic space", 0x3000],
    ["line separator", 0x2028],
    ["paragraph separator", 0x2029],
    ["interlinear annotation", 0xfff9],
    ["half of a surrogate pair", 0xd83d],
    ["tab", 0x9],
    ["null", 0],
  ])("names a %s", (_name, point) => {
    const char = String.fromCodePoint(point);
    const code = `U+${point.toString(16).toUpperCase().padStart(4, "0")}`;
    expect(splitInvisible(`a${char}b`)).toEqual([
      { text: "a", code: null },
      { text: char, code },
      { text: "b", code: null },
    ]);
  });

  it("leaves what one sees in one piece, and gives the text back", () => {
    for (const text of ["PWN{a b_c-d!}", "עברית", "é题🚩", ""]) {
      expect(splitInvisible(text).every(({ code }) => code === null)).toBe(true);
    }
    const hidden = "\u202ePWN{\u200b\u200bx}\ufeff";
    expect(splitInvisible(hidden).map(({ text }) => text).join("")).toBe(hidden);
    expect(splitInvisible(hidden).filter(({ code }) => code)).toHaveLength(4);
  });
});
