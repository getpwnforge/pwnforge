import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ChallengeStatusBadge } from "@/components/challenges/ChallengeStatusBadge";
import { Difficulty } from "@/components/data/Difficulty";
import { CategoryBadge } from "@/components/ui/category-badge";
import { UserAvatarGroup } from "@/components/ui/user-avatar";

describe("ChallengeStatusBadge", () => {
  it.each([
    ["todo", "To do", "border-border-strong"],
    ["in_progress", "In progress", "border-info/45"],
    ["solved", "Solved", "border-success/45"],
    ["blocked", "Blocked", "border-danger/45"],
  ] as const)("%s has a name and a colour of its own", (status, label, border) => {
    render(<ChallengeStatusBadge status={status} />);
    expect(screen.getByText(label)).toHaveClass(border);
  });
});

describe("CategoryBadge", () => {
  it.each([
    ["web", "Web"],
    ["pwn", "Pwn"],
    ["crypto", "Crypto"],
    ["rev", "Reverse"],
    ["forensic", "Forensics"],
    ["misc", "Misc"],
  ])("names %s, a category of the database", (category, label) => {
    render(<CategoryBadge category={category} color="teal" />);
    expect(screen.getByText(label).querySelector("[aria-hidden]")?.getAttribute("style")).toContain("var(--color-ws-teal)");
  });

  it("shows the slug of a category added by an operator, without a dot when its colour is unknown", () => {
    render(<CategoryBadge category="hardware" />);
    expect(screen.getByText("hardware").children).toHaveLength(0);
  });
});

describe("Difficulty", () => {
  it.each([["easy", "Easy", 1], ["insane", "Insane", 4], [null, "Not set", 0], [undefined, "Not set", 0]] as const)(
    "says %s in words too",
    (level, label, filled) => {
      render(<Difficulty level={level} />);
      expect(screen.getByRole("img", { name: label }).querySelectorAll("[class*=bg-diff]")).toHaveLength(filled);
    },
  );
});

describe("UserAvatarGroup", () => {
  const people = [
    { id: "1", name: "Alex Martin" },
    { id: "2", name: "Alex Martin" },
  ];

  it("shows two people of the same name", () => {
    render(<UserAvatarGroup people={people} />);
    expect(screen.getAllByTitle("Alex Martin")).toHaveLength(2);
    expect(screen.queryByText(/^\+/)).toBeNull();
  });

  it("counts those it was not given", () => {
    render(<UserAvatarGroup people={people} total={9} />);
    expect(screen.getByText("+7")).toBeInTheDocument();
  });
});
