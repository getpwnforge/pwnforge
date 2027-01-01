// src/lib/challenge-rights.ts
import type {
  AttachmentResponse,
  ChallengeSummary,
  NoteSummary,
  Person,
  TagResponse,
  TeamRole,
  WorkspaceResponse,
} from "@/lib/api/types";
import { satisfies } from "@/lib/permissions";

// What a member may do with the challenges, mirrored from the backend as in
// `lib/permissions`: to grey out an action and say why, nothing else. Each
// rule names the Rust function it copies; change both together.

/** Why an action is refused: the code the API would answer. */
export type DenialReason =
  | "insufficient_role"
  | "workspace_archived"
  | "challenge_locked"
  | "solved_status_locked"
  | "challenge_already_solved"
  | "challenge_not_solved"
  | "challenge_solved_by_other"
  | "flag_not_set"
  | "not_note_author"
  | "system_tag";

/** With a `reason` when refused: `` t(`errors:api.${reason}`) `` says it. */
export type Verdict =
  | Readonly<{
      allowed: true;
      reason: null;
      /** The API may still refuse, for something the page cannot know. */
      uncertain?: true;
    }>
  | Readonly<{ allowed: false; reason: DenialReason }>;

const YES: Verdict = { allowed: true, reason: null };

/** The first refusal, in the order the backend checks. */
function verdict(...checks: readonly (DenialReason | false)[]): Verdict {
  const reason = checks.find((check) => check !== false);
  return reason ? { allowed: false, reason } : YES;
}

export type RightsContext = Readonly<{
  workspace: Pick<WorkspaceResponse, "my_role" | "archived" | "lock_after_end" | "ends_at">;
  /** The account of the caller. */
  me: string | undefined;
  /** In milliseconds, as `Date.now()`. */
  now: number;
}>;

/** What a rule reads of a challenge: the list and the detail both have it. */
type Challenge = Pick<
  ChallengeSummary,
  "status" | "has_flag" | "created_by" | "solved_by" | "note_count" | "attachment_count"
>;

/** `challenge_service::is_locked`: from `ends_at` itself. */
function isLocked({ workspace, now }: RightsContext): boolean {
  return workspace.lock_after_end && !!workspace.ends_at && now >= Date.parse(workspace.ends_at);
}

/** Everything the caller may do in a workspace. `useChallengeRights` gives it to a page. */
export function challengeRights(context: RightsContext) {
  const { workspace, me } = context;
  const below = (min: TeamRole) => !satisfies(workspace.my_role, min) && "insufficient_role";
  // Nobody when the account is gone, and nobody before the caller is known.
  const isMine = (person: Person | null | undefined) => !!me && person?.user_id === me;
  const archived = workspace.archived && "workspace_archived";

  /** `challenge_service::open_write`, what every write checks first. */
  const write = [below("member"), archived] as const;
  /** The same for `Scope::Metadata`. */
  const metadata = [...write, isLocked(context) && "challenge_locked"] as const;

  /** `challenge_service::delete_challenge`. */
  function remove(challenge: Challenge): Verdict {
    const isAdmin = !below("admin");
    const { status, created_by, solved_by, note_count, attachment_count } = challenge;
    const answer = verdict(
      ...metadata,
      !isAdmin && !isMine(created_by) && "insufficient_role",
      !isAdmin && status === "solved" && !isMine(solved_by) && "challenge_solved_by_other",
    );
    // Notes or files of others would refuse it too. Only their number is known.
    const mayBeOthers = !isAdmin && note_count + attachment_count > 0;
    return answer.allowed && mayBeOthers ? { ...answer, uncertain: true } : answer;
  }

  return {
    /** `challenge_service::create_challenge`. */
    create: verdict(...metadata),
    /** `flag_service::list_reveals`. */
    flagReveals: verdict(below("admin")),
    /** `tag_service::create_tag`. */
    createTag: verdict(...write),
    /** `tag_service::{rename_tag, delete_tag}`. */
    tag: ({ is_system }: Pick<TagResponse, "is_system">) =>
      verdict(below("admin"), archived, is_system && "system_tag"),

    challenge(challenge: Challenge) {
      const solved = challenge.status === "solved";
      // `challenge_service::{unsolve_challenge, set_flag}`: the state first.
      const undo = verdict(
        ...write,
        !solved && "challenge_not_solved",
        !isMine(challenge.solved_by) && below("admin"),
      );
      return {
        /** `challenge_service::update_challenge`: everything but what is below. */
        edit: verdict(...metadata),
        remove: remove(challenge),
        /** `challenge_service::set_status`. */
        setStatus: verdict(...write, solved && "solved_status_locked"),
        /** `challenge_service::solve_challenge`. */
        solve: verdict(...write, solved && "challenge_already_solved"),
        unsolve: undo,
        setFlag: undo,
        /** `flag_service::reveal`. On an archived workspace too. */
        revealFlag: verdict(below("member"), !challenge.has_flag && "flag_not_set"),
        /** `challenge_service::{assign, unassign}`. */
        assign: verdict(...write),
        /** `challenge_service::set_tags`. */
        setTags: verdict(...write),
        /** `note_service::create_note`. */
        addNote: verdict(...write),
        /** `attachment_service::begin_upload`. */
        addFile: verdict(...write),
      };
    },

    /** `note_service::{update_note, set_note_tags, delete_note}`. Only the author edits, whatever the role. */
    note({ author }: Pick<NoteSummary, "author">) {
      const edit = verdict(...write, !isMine(author) && "not_note_author");
      return {
        edit,
        setTags: edit,
        remove: verdict(...write, !isMine(author) && below("admin")),
      };
    },

    /** `attachment_service::delete_attachment`. */
    file: ({ uploader }: Pick<AttachmentResponse, "uploader">) => ({
      remove: verdict(...write, !isMine(uploader) && below("admin")),
    }),
  };
}

export type ChallengeRights = ReturnType<typeof challengeRights>;
