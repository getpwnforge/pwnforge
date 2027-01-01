// src/lib/challenge-filters.test.ts
import { describe, expect, it } from "vitest";

import {
  checkText,
  countFilters,
  NO_FILTERS,
  readFilters,
  toSearchInput,
  writeFilters,
  type ChallengeFilters,
} from "@/lib/challenge-filters";

const TAG = "01900000-0000-7000-8000-0000000000aa";
const OTHER_TAG = "01900000-0000-7000-8000-0000000000bb";
const EVERY: ChallengeFilters = {
  text: "sql injection",
  categories: ["pwn", "web"],
  statuses: ["todo", "blocked"],
  difficulties: ["hard", "none"],
  assignee: "me",
  tagIds: [TAG, OTHER_TAG],
  sort: "points",
  order: "asc",
};
const EMPTY = { search: "", hash: "" };

describe("the address", () => {
  it("gives back the filters written in it", () => {
    const { search, hash } = writeFilters(EVERY, EMPTY);
    expect(readFilters(search, hash)).toEqual(EVERY);
  });

  it("is empty without filters", () => {
    expect(writeFilters(NO_FILTERS, writeFilters(EVERY, EMPTY))).toEqual(EMPTY);
    expect(readFilters("", "")).toEqual(NO_FILTERS);
  });

  it("holds the text after the #, and nowhere else", () => {
    const { search, hash } = writeFilters(EVERY, EMPTY);
    expect(hash).toBe("#q=sql+injection");
    expect(search).not.toMatch(/sql|injection/);
  });

  it("keeps what is not a filter", () => {
    expect(writeFilters({ ...NO_FILTERS, statuses: ["todo"] }, { search: "?view=board&status=solved", hash: "#a=b" }))
      .toEqual({ search: "?view=board&status=todo", hash: "#a=b" });
  });

  it("is the same whatever the order of the choices", () => {
    expect(readFilters("?status=solved&status=todo&category=web&category=PWN&category=web", "")).toEqual(
      readFilters("?category=pwn&category=web&status=todo&status=solved", ""),
    );
  });

  it.each([
    "?status=done",
    "?category=%00",
    "?category=a%20b",
    `?category=${"a".repeat(33)}`,
    "?difficulty=impossible",
    "?tag=1",
    "?assignee=bob",
    "?sort=flag",
    "?order=up",
  ])("leaves out what the API would refuse: %s", (search) => {
    expect(readFilters(search, "")).toEqual(NO_FILTERS);
  });

  it("holds no more than the API takes", () => {
    const many = (name: string, value: (at: number) => string) =>
      "?" + Array.from({ length: 60 }, (_, at) => `${name}=${value(at)}`).join("&");
    expect(readFilters(many("category", (at) => `c${at}`), "").categories).toHaveLength(50);
    const uuid = (at: number) => TAG.slice(0, -2) + at.toString(16).padStart(2, "0");
    expect(readFilters(many("tag", uuid), "").tagIds).toHaveLength(10);
  });
});

describe("the text", () => {
  it.each([
    ["a b c d", null],
    ["a b c d e", "too_many_words"],
    ["x".repeat(64), null],
    ["x".repeat(65), "length"],
    ["😀".repeat(64), null],
    [`  ${"x".repeat(64)}  `, null],
    ["a\0", "nul_character"],
  ])("is checked as the API does: %j", (text, error) => {
    expect(checkText(text)).toBe(error);
  });

  it("is not sent when it holds no word: the API then lists without searching", () => {
    expect(toSearchInput({ ...NO_FILTERS, text: "   " }, null)).not.toHaveProperty("q");
  });
});

it("counts the choices, without the text or the sort", () => {
  expect(countFilters(EVERY)).toBe(9);
  expect(countFilters({ ...NO_FILTERS, text: "a", sort: "name" })).toBe(0);
});
