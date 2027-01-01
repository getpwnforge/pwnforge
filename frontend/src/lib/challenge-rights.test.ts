// src/lib/challenge-rights.test.ts
import { describe, expect, it } from "vitest";

import type { Membership, Person } from "@/lib/api/types";
import { challengeRights, type DenialReason, type RightsContext, type Verdict } from "@/lib/challenge-rights";
import i18n from "@/lib/i18n";
import { challengeSummary, person } from "@/test/api-fixtures";

const ME = "me";
const me = person({ user_id: ME });
const other = person({ user_id: "other" });
const END = "2027-01-01T12:00:00Z";

type Situation = Partial<RightsContext["workspace"]> & { role?: Membership; now?: number; me?: string };

const rights = ({ role = "member", now = 0, me: caller = ME, ...workspace }: Situation = {}) =>
  challengeRights({
    workspace: { my_role: role, archived: false, lock_after_end: false, ends_at: null, ...workspace },
    me: caller,
    now,
  });
const LOCKED = { lock_after_end: true, ends_at: END, now: Date.parse(END) } as const;
const ARCHIVED = { archived: true } as const;

/** `yes`, `uncertain`, or the reason of the refusal. */
function say(verdict: Verdict): string {
  if (!verdict.allowed) return verdict.reason;
  return verdict.uncertain ? "uncertain" : "yes";
}
const sayAll = <K extends string>(verdicts: Record<K, Verdict>) =>
  Object.fromEntries(Object.entries<Verdict>(verdicts).map(([name, verdict]) => [name, say(verdict)]));

const open = challengeSummary({ created_by: other, status: "todo" });
const solvedByMe = challengeSummary({ created_by: other, status: "solved", solved_by: me, has_flag: true });
const solvedByOther = challengeSummary({ created_by: other, status: "solved", solved_by: other, has_flag: true });

/** Every action on a challenge, one role and one situation at a time. */
const every = (answer: string) => ({
  edit: answer,
  remove: answer,
  setStatus: answer,
  solve: answer,
  unsolve: answer,
  setFlag: answer,
  revealFlag: answer,
  assign: answer,
  setTags: answer,
  addNote: answer,
  addFile: answer,
});

describe("on a challenge", () => {
  it.each([
    ["a viewer", "viewer", {}, open, every("insufficient_role")],
    ["a viewer, archived: the role first", "viewer", ARCHIVED, solvedByMe, every("insufficient_role")],
    [
      "a member, on one of another member",
      "member",
      {},
      open,
      {
        ...every("yes"),
        remove: "insufficient_role",
        unsolve: "challenge_not_solved",
        setFlag: "challenge_not_solved",
        revealFlag: "flag_not_set",
      },
    ],
    [
      "a member who solved it",
      "member",
      {},
      solvedByMe,
      {
        ...every("yes"),
        remove: "insufficient_role",
        setStatus: "solved_status_locked",
        solve: "challenge_already_solved",
      },
    ],
    [
      "a member, solved by another",
      "member",
      {},
      solvedByOther,
      {
        ...every("yes"),
        remove: "insufficient_role",
        setStatus: "solved_status_locked",
        solve: "challenge_already_solved",
        unsolve: "insufficient_role",
        setFlag: "insufficient_role",
      },
    ],
    [
      "an admin, solved by another",
      "admin",
      {},
      solvedByOther,
      { ...every("yes"), setStatus: "solved_status_locked", solve: "challenge_already_solved" },
    ],
    [
      "the owner of a solo workspace, once it has ended and locks",
      "owner",
      LOCKED,
      solvedByMe,
      {
        ...every("yes"),
        edit: "challenge_locked",
        remove: "challenge_locked",
        setStatus: "solved_status_locked",
        solve: "challenge_already_solved",
      },
    ],
    [
      "a captain, archived: a flag can still be read",
      "captain",
      { ...ARCHIVED, ...LOCKED },
      solvedByMe,
      { ...every("workspace_archived"), revealFlag: "yes" },
    ],
  ] as const)("%s", (_, role, situation, challenge, expected) => {
    expect(sayAll(rights({ role, ...situation }).challenge(challenge))).toEqual(expected);
  });

  it("locks from the end itself, when the workspace asks for it and has an end", () => {
    const edit = (situation: Situation) => say(rights(situation).challenge(open).edit);
    const end = Date.parse(END);
    expect(edit({ ...LOCKED, now: end - 1 })).toBe("yes");
    expect(edit({ ...LOCKED, now: end })).toBe("challenge_locked");
    expect(edit({ ...LOCKED, lock_after_end: false })).toBe("yes");
    expect(edit({ ...LOCKED, ends_at: null })).toBe("yes");
  });

  it("is deleted by who created it, unless another solved it or may have work in it", () => {
    const mine = challengeSummary({ created_by: me });
    const remove = (over: Partial<typeof mine>, role: Membership = "member") =>
      say(rights({ role }).challenge({ ...mine, ...over }).remove);
    expect(remove({})).toBe("yes");
    expect(remove({ status: "solved", solved_by: me })).toBe("yes");
    expect(remove({ status: "solved", solved_by: other })).toBe("challenge_solved_by_other");
    expect(remove({ status: "solved", solved_by: null })).toBe("challenge_solved_by_other");
    expect(remove({ note_count: 1 })).toBe("uncertain");
    expect(remove({ attachment_count: 1 })).toBe("uncertain");
    expect(remove({ attachment_count: 1, status: "solved", solved_by: other }, "admin")).toBe("yes");
  });

  it.each([undefined, ""])("recognises nobody before the caller is known: %j", (caller) => {
    const nobody: (Person | null)[] = [null, person({ user_id: "" })];
    for (const created_by of nobody) {
      const answer = challengeRights({
        workspace: { my_role: "member", archived: false, lock_after_end: false },
        me: caller,
        now: 0,
      }).challenge({ ...open, created_by });
      expect(say(answer.remove)).toBe("insufficient_role");
    }
  });
});

it.each([
  ["viewer", {}, "insufficient_role", "insufficient_role", "insufficient_role"],
  ["member", {}, "yes", "yes", "insufficient_role"],
  ["member", ARCHIVED, "workspace_archived", "workspace_archived", "insufficient_role"],
  ["member", LOCKED, "challenge_locked", "yes", "insufficient_role"],
  ["admin", ARCHIVED, "workspace_archived", "workspace_archived", "yes"],
  ["owner", {}, "yes", "yes", "yes"],
] as const)("a %s in %j creates a challenge, creates a tag, reads who saw the flags", (role, situation, ...expected) => {
  const { create, createTag, flagReveals } = rights({ role, ...situation });
  expect([create, createTag, flagReveals].map(say)).toEqual(expected);
});

it.each([
  ["member", ARCHIVED, false, "insufficient_role"],
  ["admin", ARCHIVED, true, "workspace_archived"],
  ["admin", LOCKED, false, "yes"],
  ["captain", {}, true, "system_tag"],
] as const)("a %s in %j renames a tag, of the instance: %s", (role, situation, is_system, expected) => {
  expect(say(rights({ role, ...situation }).tag({ is_system }))).toBe(expected);
});

it.each([
  ["member", {}, me, { edit: "yes", setTags: "yes", remove: "yes" }, "yes"],
  [
    "member",
    {},
    other,
    { edit: "not_note_author", setTags: "not_note_author", remove: "insufficient_role" },
    "insufficient_role",
  ],
  ["captain", {}, other, { edit: "not_note_author", setTags: "not_note_author", remove: "yes" }, "yes"],
  ["admin", {}, null, { edit: "not_note_author", setTags: "not_note_author", remove: "yes" }, "yes"],
  ["member", LOCKED, me, { edit: "yes", setTags: "yes", remove: "yes" }, "yes"],
  [
    "captain",
    ARCHIVED,
    me,
    { edit: "workspace_archived", setTags: "workspace_archived", remove: "workspace_archived" },
    "workspace_archived",
  ],
  [
    "viewer",
    {},
    me,
    { edit: "insufficient_role", setTags: "insufficient_role", remove: "insufficient_role" },
    "insufficient_role",
  ],
] as const)("a %s in %j, on a note and a file of %o", (role, situation, owner, note, file) => {
  const answer = rights({ role, ...situation });
  expect(sayAll(answer.note({ author: owner }))).toEqual(note);
  expect(sayAll(answer.file({ uploader: owner }))).toEqual({ remove: file });
});

it("gives reasons the interface can say", () => {
  const reasons: Record<DenialReason, true> = {
    insufficient_role: true,
    workspace_archived: true,
    challenge_locked: true,
    solved_status_locked: true,
    challenge_already_solved: true,
    challenge_not_solved: true,
    challenge_solved_by_other: true,
    flag_not_set: true,
    not_note_author: true,
    system_tag: true,
  };
  for (const reason of Object.keys(reasons)) expect(i18n.exists(`errors:api.${reason}`), reason).toBe(true);
});
