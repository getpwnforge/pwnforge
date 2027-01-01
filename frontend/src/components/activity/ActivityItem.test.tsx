import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ActivityItem } from "@/components/activity/ActivityItem";
import type { ChallengeActivity, Person } from "@/lib/api/types";
import i18n from "@/lib/i18n";

const nora: Person = { user_id: "u1", handle: "nora", first_name: "Nora", last_name: "K", avatar_version: null };
const malo: Person = { user_id: "u2", handle: "malo", first_name: "", last_name: "", avatar_version: null };

type Event = ChallengeActivity extends infer A ? (A extends unknown ? Omit<A, "id" | "at" | "actor"> : never) : never;

function text(event: Event, actor: Person | null = nora): string {
  const activity = { id: "e1", at: "2027-01-01T00:00:00Z", actor, ...event } as ChallengeActivity;
  return render(<ActivityItem activity={activity} />).container.textContent;
}

const events: [Event, string][] = [
  [{ type: "challenge.created", name: "Heap", category: "pwn" }, "created the challenge"],
  [{ type: "challenge.updated", fields: ["name", "points"] }, "changed: name and points"],
  [{ type: "challenge.status_changed", from: "in_progress", to: "blocked" }, "changed the status from In progress to Blocked"],
  [{ type: "challenge.solved", points: 300 }, "solved the challengeSolved+300 pts"],
  [{ type: "challenge.unsolved", solved_by: malo }, "took back the solve of malo"],
  [{ type: "challenge.assigned", user: malo }, "assigned malo"],
  [{ type: "challenge.unassigned", user: null }, "unassigned a deleted account"],
  [{ type: "challenge.deleted" }, "deleted the challenge"],
  [{ type: "note.added", note_id: "n1", title: "Leak" }, "added the note Leak"],
  [{ type: "note.deleted", note_id: "n1", author: malo }, "deleted a note by malo"],
  [{ type: "attachment.added", attachment_id: "a1", filename: "chall.zip" }, "added the file chall.zip"],
  [{ type: "attachment.deleted", attachment_id: "a1", uploader: malo }, "deleted a file sent by malo"],
];

describe("ActivityItem", () => {
  it.each(events)("says who did what: $type", (event, expected) => {
    expect(text(event)).toContain(`Nora K${expected}`);
  });

  it("names nobody once the account is deleted, and no note once it is gone", () => {
    expect(text({ type: "note.added", note_id: "n1", title: null }, null)).toContain("a deleted accountadded the note (deleted)");
  });

  it("shows a title as it is, whatever it looks like", () => {
    const title = "$t(common:notFound.title) {{person}} <b>x</b>";
    expect(text({ type: "note.added", note_id: "n1", title })).toContain(title);
  });

  it("speaks French", async () => {
    await i18n.changeLanguage("fr");
    expect(text({ type: "challenge.updated", fields: ["name", "description"] })).toContain("a modifié : nom et énoncé");
    await i18n.changeLanguage("en");
  });
});
