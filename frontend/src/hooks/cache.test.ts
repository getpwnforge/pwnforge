// src/hooks/cache.test.ts
import { act, renderHook, waitFor } from "@testing-library/react";
import type { QueryClient } from "@tanstack/react-query";
import { describe, expect, it } from "vitest";

import { AUTH_ME_QUERY_KEY } from "@/api/auth";
import { challengeKeys } from "@/api/challenges";
import { invitationKeys } from "@/api/invitations";
import { tagKeys } from "@/api/tags";
import { teamKeys } from "@/api/teams";
import { workspaceKeys } from "@/api/workspaces";
import * as challenges from "@/hooks/useChallengeWrites";
import * as invitations from "@/hooks/useInvitations";
import * as optimistic from "@/hooks/useOptimisticChallenge";
import * as tags from "@/hooks/useTags";
import * as teams from "@/hooks/useTeams";
import * as workspaces from "@/hooks/useWorkspaces";
import { applyChallenge, applyNote } from "@/lib/challenge-cache";
import { NO_FILTERS } from "@/lib/challenge-filters";
import { runSessionEnd } from "@/lib/session-end";
import {
  challengePage,
  challengeResponse,
  noteResponse,
  person,
  teamResponse,
  workspaceResponse,
  workspaceSummary,
} from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply, type FakeRoute } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

const S = "red-team-ab12";
const W = "ctf-2026-cd34";
const ME = "01900000-0000-7000-8000-0000000000ee";
const OTHER = "01900000-0000-7000-8000-0000000000aa";
const INV = "01900000-0000-7000-8000-0000000000bb";
const C = "heap-101";
const NOTE = "01900000-0000-7000-8000-000000000301";
const TAG = "01900000-0000-7000-8000-000000000501";
const FILE = "01900000-0000-7000-8000-000000000401";
const IMAGE = new Blob([new Uint8Array([0x89, 0x50])], { type: "image/png" });

/** Every entry the cache is seeded with before each write. */
const KEYS = {
  teamList: teamKeys.list(),
  team: teamKeys.detail(S),
  teamMembers: teamKeys.members(S),
  teamInvitations: teamKeys.invitations(S),
  otherTeam: teamKeys.detail("other-team"),
  workspaceList: workspaceKeys.list(),
  workspace: workspaceKeys.detail(W),
  workspaceMembers: workspaceKeys.members(W),
  workspaceExclusions: workspaceKeys.exclusions(W),
  workspaceInvitations: workspaceKeys.invitations(W),
  challengeList: challengeKeys.list(W, NO_FILTERS),
  challenge: challengeKeys.detail(W, C),
  history: challengeKeys.activity(W, C),
  notes: challengeKeys.notes(W, C),
  note: challengeKeys.note(W, C, NOTE),
  files: challengeKeys.attachments(W, C),
  otherChallenge: challengeKeys.detail(W, "other"),
  tags: tagKeys.list(W),
  storage: workspaceKeys.storage(W),
  otherWorkspace: workspaceKeys.detail("other-ws"),
  pendingTeam: invitationKeys.pending("team"),
  pendingWorkspace: invitationKeys.pending("workspace"),
  previewTeam: invitationKeys.preview("team", "tok"),
  previewWorkspace: invitationKeys.preview("workspace", "tok"),
  me: AUTH_ME_QUERY_KEY,
} as const;

type Name = keyof typeof KEYS;
/** Untouched, marked stale, removed, or replaced by the write's answer. */
type State = "kept" | "stale" | "removed" | "set";

function seed(client: QueryClient, soloName = "Mine"): Map<Name, unknown> {
  const seeded = new Map<Name, unknown>();
  for (const name of Object.keys(KEYS) as Name[]) {
    let value: unknown = { seeded: name };
    if (name === "workspaceList") {
      // `W` is one of team `S`'s workspaces, `other-ws` a solo one.
      value = [
        workspaceSummary({ slug: W, team: { id: "t", slug: S, name: "Red Team", color: "rose" } }),
        workspaceSummary({ slug: "other-ws", name: soloName, mode: "solo", team: null }),
      ];
    }
    if (name === "challengeList") value = { pages: [challengePage()], pageParams: [null] };
    if (name === "challenge") value = challengeResponse({ name: "Before" });
    if (name === "note") value = noteResponse({ title: "Before" });
    if (name === "me") value = { id: ME, username: "me" };
    client.setQueryData(KEYS[name], value);
    seeded.set(name, value);
  }
  return seeded;
}

function states(client: QueryClient, seeded: Map<Name, unknown>): Record<Name, State> {
  const out = {} as Record<Name, State>;
  for (const name of Object.keys(KEYS) as Name[]) {
    const query = client.getQueryCache().find({ queryKey: KEYS[name], exact: true });
    if (!query) out[name] = "removed";
    else if (query.state.isInvalidated) out[name] = "stale";
    else if (query.state.data !== seeded.get(name)) out[name] = "set";
    else out[name] = "kept";
  }
  return out;
}

type Case = {
  name: string;
  run: (client: QueryClient) => Promise<unknown>;
  routes: Record<string, FakeRoute>;
  expected: Partial<Record<Name, State>>;
};

/** One write, the variables it is called with, and what it must do to the cache. */
function write<V>(
  name: string,
  hook: () => { mutateAsync: (variables: V) => Promise<unknown> },
  variables: V,
  routes: Record<string, FakeRoute>,
  expected: Partial<Record<Name, State>>,
): Case {
  return {
    name,
    routes,
    expected,
    run: async (client) => {
      const { result } = renderHook(hook, { wrapper: withClient(client) });
      await act(() => result.current.mutateAsync(variables));
    },
  };
}

const ok = { status: 204 };
const ONE_W = `/workspaces/${W}/challenges`;
const ONE = `${ONE_W}/${C}`;
/** The challenges of `W`, which go wherever it goes. */
const allChallengesOfW = (state: State) =>
  ({
    challengeList: state,
    challenge: state,
    history: state,
    notes: state,
    note: state,
    files: state,
    otherChallenge: state,
    tags: state,
  }) as const;
const allWorkspaceQueries = {
  ...allChallengesOfW("stale"),
  storage: "stale",
  workspaceList: "stale",
  workspace: "stale",
  workspaceMembers: "stale",
  workspaceExclusions: "stale",
  workspaceInvitations: "stale",
  otherWorkspace: "stale",
} as const;
const workspaceWWithAllUnder = {
  ...allChallengesOfW("removed"),
  storage: "removed",
  workspace: "removed",
  workspaceMembers: "removed",
  workspaceExclusions: "removed",
  workspaceInvitations: "removed",
} as const;

const cases: Case[] = [
  // Teams
  write("create a team", teams.useCreateTeam, { name: "Red", color: "rose" },
    { "POST /teams": { status: 201, data: teamResponse({ slug: S }) } },
    { team: "set", teamList: "stale" }),
  write("update a team", teams.useUpdateTeam, { slug: S, patch: { name: "Blue" } },
    { [`PATCH /teams/${S}`]: { status: 200, data: teamResponse({ slug: S }) } },
    { team: "set", teamList: "stale", workspaceList: "stale" }),
  write("delete a team", teams.useDeleteTeam, S,
    { [`DELETE /teams/${S}`]: ok },
    { team: "removed", teamMembers: "removed", teamInvitations: "removed", teamList: "stale",
      ...workspaceWWithAllUnder, workspaceList: "stale" }),
  write("change a member's role", teams.useChangeTeamMemberRole, { slug: S, userId: OTHER, role: "viewer" },
    { [`PATCH /teams/${S}/members/${OTHER}`]: { status: 200, data: {} } },
    { team: "stale", teamMembers: "stale", teamList: "stale", ...allWorkspaceQueries }),
  write("remove another member", teams.useRemoveTeamMember, { slug: S, userId: OTHER },
    { [`DELETE /teams/${S}/members/${OTHER}`]: ok },
    { team: "stale", teamMembers: "stale", teamList: "stale", ...allWorkspaceQueries }),
  write("leave a team", teams.useRemoveTeamMember, { slug: S, userId: ME },
    { [`DELETE /teams/${S}/members/${ME}`]: ok },
    { team: "removed", teamMembers: "removed", teamInvitations: "removed", teamList: "stale",
      ...workspaceWWithAllUnder, workspaceList: "stale" }),
  write("transfer the Captain role", teams.useTransferCaptaincy, { slug: S, userId: OTHER },
    { [`POST /teams/${S}/transfer`]: ok },
    { team: "stale", teamMembers: "stale", teamList: "stale", ...allWorkspaceQueries }),
  write("upload a team avatar", teams.useUploadTeamAvatar, { teamId: "t", slug: S, image: IMAGE },
    { "POST /avatars/teams/t": { status: 200, data: {} } },
    { team: "stale", teamList: "stale", workspaceList: "stale" }),
  write("delete a team avatar", teams.useDeleteTeamAvatar, { teamId: "t", slug: S },
    { "DELETE /avatars/teams/t": ok },
    { team: "stale", teamList: "stale", workspaceList: "stale" }),

  // Workspaces
  write("create a workspace", workspaces.useCreateWorkspace,
    { name: "CTF", color: "blue", type: "event", mode: "solo" },
    { "POST /workspaces": { status: 201, data: workspaceResponse({ slug: W }) } },
    { workspace: "set", workspaceList: "stale" }),
  write("update a workspace", workspaces.useUpdateWorkspace, { slug: W, patch: { name: "CTF 2" } },
    { [`PATCH /workspaces/${W}`]: { status: 200, data: workspaceResponse({ slug: W }) } },
    { workspace: "set", workspaceList: "stale" }),
  write("delete a workspace", workspaces.useDeleteWorkspace, W,
    { [`DELETE /workspaces/${W}`]: ok },
    { ...workspaceWWithAllUnder, workspaceList: "stale" }),
  write("archive a workspace", workspaces.useArchiveWorkspace, W,
    { [`POST /workspaces/${W}/archive`]: { status: 200, data: workspaceResponse({ slug: W, archived: true }) } },
    { workspace: "set", workspaceList: "stale", workspaceInvitations: "stale" }),
  write("unarchive a workspace", workspaces.useUnarchiveWorkspace, W,
    { [`POST /workspaces/${W}/unarchive`]: { status: 200, data: workspaceResponse({ slug: W }) } },
    { workspace: "set", workspaceList: "stale" }),
  write("favourite a workspace", workspaces.useSetFavorite, { slug: W, favorite: true },
    { [`POST /workspaces/${W}/favorite`]: ok },
    { workspaceList: "stale" }),
  write("set a member's role", workspaces.useSetWorkspaceMemberRole, { slug: W, userId: OTHER, role: "viewer" },
    { [`PATCH /workspaces/${W}/members/${OTHER}`]: ok },
    { workspaceMembers: "stale" }),
  write("clear a role override", workspaces.useClearWorkspaceRoleOverride, { slug: W, userId: OTHER },
    { [`DELETE /workspaces/${W}/members/${OTHER}/role-override`]: ok },
    { workspaceMembers: "stale" }),
  write("exclude a member", workspaces.useExcludeWorkspaceMember, { slug: W, userId: OTHER },
    { [`POST /workspaces/${W}/members/${OTHER}/exclusion`]: ok },
    { workspaceMembers: "stale", workspaceExclusions: "stale" }),
  write("lift an exclusion", workspaces.useLiftWorkspaceExclusion, { slug: W, userId: OTHER },
    { [`DELETE /workspaces/${W}/members/${OTHER}/exclusion`]: ok },
    { workspaceMembers: "stale", workspaceExclusions: "stale" }),
  write("remove a guest", workspaces.useRemoveWorkspaceGuest, { slug: W, userId: OTHER },
    { [`DELETE /workspaces/${W}/guests/${OTHER}`]: ok },
    { workspaceMembers: "stale" }),
  write("leave a workspace", workspaces.useLeaveWorkspace, W,
    { [`POST /workspaces/${W}/leave`]: ok },
    { ...workspaceWWithAllUnder, workspaceList: "stale" }),
  write("upload a workspace avatar", workspaces.useUploadWorkspaceAvatar, { workspaceId: "w", slug: W, image: IMAGE },
    { "POST /avatars/workspaces/w": { status: 200, data: {} } },
    { workspace: "stale", workspaceList: "stale" }),
  write("delete a workspace avatar", workspaces.useDeleteWorkspaceAvatar, { workspaceId: "w", slug: W },
    { "DELETE /avatars/workspaces/w": ok },
    { workspace: "stale", workspaceList: "stale" }),

  // Challenges
  write("create a challenge", challenges.useCreateChallenge, { slug: W, body: { name: "Heap", category: "pwn" } },
    { [`POST ${ONE_W}`]: { status: 201, data: challengeResponse() } },
    { challenge: "set", challengeList: "stale", history: "stale" }),
  write("update a challenge", challenges.useUpdateChallenge, { slug: W, challenge: C, patch: { points: 1 } },
    { [`PATCH ${ONE}`]: { status: 200, data: challengeResponse() } },
    { challenge: "set", challengeList: "stale", history: "stale" }),
  write("delete a challenge", challenges.useDeleteChallenge, { slug: W, challenge: C },
    { [`DELETE ${ONE}`]: ok },
    { challenge: "removed", history: "removed", notes: "removed", note: "removed", files: "removed",
      challengeList: "stale", storage: "stale" }),
  write("take a solve back", challenges.useUnsolveChallenge, { slug: W, challenge: C },
    { [`DELETE ${ONE}/solve`]: { status: 200, data: challengeResponse() } },
    { challenge: "set", challengeList: "stale", history: "stale" }),
  write("set the tags of a challenge", challenges.useSetChallengeTags, { slug: W, challenge: C, tagIds: [TAG] },
    { [`PATCH ${ONE}/tags`]: { status: 200, data: challengeResponse() } },
    { challenge: "set", challengeList: "stale", history: "stale" }),
  write("set the status", optimistic.useSetChallengeStatus, { slug: W, challenge: C, status: "blocked" },
    { [`PATCH ${ONE}/status`]: { status: 200, data: challengeResponse({ status: "blocked" }) } },
    { challenge: "stale", challengeList: "stale", history: "stale" }),
  write("assign someone", optimistic.useAssign, { slug: W, challenge: C, person: person({ user_id: OTHER }) },
    { [`POST ${ONE}/assignees/${OTHER}`]: { status: 200, data: challengeResponse() } },
    { challenge: "stale", challengeList: "stale", history: "stale" }),
  write("unassign someone", optimistic.useUnassign, { slug: W, challenge: C, userId: OTHER },
    { [`DELETE ${ONE}/assignees/${OTHER}`]: { status: 200, data: challengeResponse() } },
    { challenge: "stale", challengeList: "stale", history: "stale" }),
  write("write a note", challenges.useCreateNote, { slug: W, challenge: C, body: { title: "Leak" } },
    { [`POST ${ONE}/notes`]: { status: 201, data: noteResponse() } },
    { note: "set", notes: "stale", challenge: "stale", challengeList: "stale", history: "stale" }),
  write("delete a note", challenges.useDeleteNote, { slug: W, challenge: C, id: NOTE },
    { [`DELETE ${ONE}/notes/${NOTE}`]: ok },
    { note: "removed", notes: "stale", challenge: "stale", challengeList: "stale", history: "stale" }),
  write("set the tags of a note", challenges.useSetNoteTags, { slug: W, challenge: C, id: NOTE, tagIds: [] },
    { [`PATCH ${ONE}/notes/${NOTE}/tags`]: { status: 200, data: noteResponse() } },
    { note: "set", notes: "stale" }),
  write("delete a file", challenges.useDeleteAttachment, { slug: W, challenge: C, id: FILE },
    { [`DELETE ${ONE}/attachments/${FILE}`]: ok },
    { files: "stale", storage: "stale", challenge: "stale", challengeList: "stale", history: "stale" }),

  // Tags
  write("create a tag", tags.useCreateTag, { slug: W, name: "heap" },
    { [`POST /workspaces/${W}/tags`]: { status: 201, data: {} } },
    { tags: "stale" }),
  write("rename a tag", tags.useRenameTag, { slug: W, id: TAG, name: "uaf" },
    { [`PATCH /workspaces/${W}/tags/${TAG}`]: { status: 200, data: {} } },
    allChallengesOfW("stale")),
  write("delete a tag", tags.useDeleteTag, { slug: W, id: TAG },
    { [`DELETE /workspaces/${W}/tags/${TAG}`]: ok },
    allChallengesOfW("stale")),

  // Team invitations
  write("invite to a team", invitations.useCreateTeamInvitation, { slug: S, body: { default_role: "member" } },
    { [`POST /teams/${S}/invitations`]: { status: 201, data: {} } },
    { teamInvitations: "stale" }),
  write("revoke a team invitation", invitations.useRevokeTeamInvitation, { slug: S, invitationId: INV },
    { [`DELETE /teams/${S}/invitations/${INV}`]: ok },
    { teamInvitations: "stale" }),
  write("accept a team invitation", invitations.useAcceptTeamInvitation, INV,
    { [`POST /teams/invitations/${INV}/accept`]: { status: 200, data: teamResponse({ slug: S }) } },
    { team: "set", teamList: "stale", pendingTeam: "stale", ...allWorkspaceQueries }),
  write("reject a team invitation", invitations.useRejectTeamInvitation, INV,
    { [`POST /teams/invitations/${INV}/reject`]: ok },
    { pendingTeam: "stale" }),
  write("join a team by link", invitations.useJoinTeam, "tok",
    { "POST /teams/join": { status: 200, data: teamResponse({ slug: S }) } },
    { team: "set", teamList: "stale", pendingTeam: "stale", previewTeam: "removed", ...allWorkspaceQueries }),

  // Workspace invitations
  write("invite to a workspace", invitations.useCreateWorkspaceInvitation,
    { slug: W, body: { role: "viewer", username: "alice" } },
    { [`POST /workspaces/${W}/invitations`]: { status: 201, data: {} } },
    { workspaceInvitations: "stale" }),
  write("cancel a workspace invitation", invitations.useCancelWorkspaceInvitation, { slug: W, invitationId: INV },
    { [`DELETE /workspaces/${W}/invitations/${INV}`]: ok },
    { workspaceInvitations: "stale" }),
  write("accept a workspace invitation", invitations.useAcceptWorkspaceInvitation, INV,
    { [`POST /workspaces/invitations/${INV}/accept`]: { status: 200, data: workspaceResponse({ slug: W }) } },
    { workspace: "set", workspaceList: "stale", pendingWorkspace: "stale" }),
  write("reject a workspace invitation", invitations.useRejectWorkspaceInvitation, INV,
    { [`POST /workspaces/invitations/${INV}/reject`]: ok },
    { pendingWorkspace: "stale" }),
  write("join a workspace by link", invitations.useJoinWorkspace, "tok",
    { "POST /workspaces/join": { status: 200, data: workspaceResponse({ slug: W }) } },
    { workspace: "set", workspaceList: "stale", pendingWorkspace: "stale", previewWorkspace: "removed" }),
];

describe("a write answered once its session is over", () => {
  it.each(cases)("leaves the cache of the next account alone: $name", async ({ run, routes }) => {
    const [route] = Object.keys(routes);
    for (const reply of [routes[route] as FakeReply, { status: 500 }]) {
      const answer = deferred<FakeReply>();
      const server = fakeApi({ [route]: () => answer.promise });
      const client = testQueryClient();
      seed(client);
      const written = run(client).catch(() => undefined);
      await waitFor(() => expect(server.requests).toHaveLength(1));

      // Signed out, then someone else in, who has seen the same pages.
      client.clear();
      runSessionEnd();
      const seeded = seed(client, "Theirs");
      answer.resolve(reply);
      await written;

      expect(new Set(Object.values(states(client, seeded)))).toEqual(new Set(["kept"]));
      expect(client.getQueryCache().getAll()).toHaveLength(Object.keys(KEYS).length);
    }
  });

  it("ends while what it answered is being set", async () => {
    const client = testQueryClient();
    const setting = [
      applyChallenge(client, W, challengeResponse()),
      applyNote(client, { slug: W, challenge: C }, noteResponse()),
    ];
    runSessionEnd();
    await Promise.all(setting);
    expect(client.getQueryCache().getAll()).toEqual([]);
  });
});

describe("what each write does to the cache", () => {
  it.each(cases)("$name", async ({ run, routes, expected }) => {
    fakeApi(routes);
    const client = testQueryClient();
    const seeded = seed(client);

    await run(client);

    const kept = Object.fromEntries(Object.keys(KEYS).map((name) => [name, "kept"]));
    expect(states(client, seeded)).toEqual({ ...kept, ...expected });
  });
});
