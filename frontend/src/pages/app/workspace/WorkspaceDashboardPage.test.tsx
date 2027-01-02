import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import i18n from "@/lib/i18n";
import { challengePage, effectiveMember } from "@/test/api-fixtures";
import { HEXAGON, renderWorkspace } from "@/test/render-workspace";

const t = (key: string, options: Record<string, unknown> = {}) => i18n.t(key, options);
const createLink = () => screen.queryByRole("link", { name: t("workspaces:dashboard.createChallenge") });
const SEARCH = `POST /workspaces/${HEXAGON.slug}/challenges/search`;
const inviteButton = () => screen.queryByRole("button", { name: t("workspaces:members.invite.open") });

describe("WorkspaceDashboardPage", () => {
  it("names the workspace and links its team", async () => {
    renderWorkspace("");
    expect(await screen.findByRole("heading", { name: "CTF Hexagon" })).toBeInTheDocument();
    expect(await screen.findByRole("link", { name: "Team Alpha" })).toHaveAttribute("href", "/teams/alpha-k2m4");
  });

  it("stacks the members, counted as one group past the first five", async () => {
    const members = Array.from({ length: 7 }, (_, i) =>
      effectiveMember({ user_id: `0000000f-0000-7000-8000-00000000001${i}`, handle: `m${i}`, first_name: `Member${i}`, last_name: "" }),
    );
    renderWorkspace("", { [`GET /workspaces/${HEXAGON.slug}/members`]: { status: 200, data: members } });

    expect(await screen.findByRole("img", { name: t("workspaces:dashboard.members", { count: 7 }) })).toBeInTheDocument();
    expect(screen.getByText("+2")).toBeInTheDocument();
  });

  it("says solo for a workspace without a team", async () => {
    renderWorkspace("", {}, { workspace: { ...HEXAGON, team_id: null, mode: "solo", my_role: "owner" } });
    expect(await screen.findByText(t("workspaces:dashboard.solo"))).toBeInTheDocument();
  });

  it("says team without a name to a guest outside the team", async () => {
    renderWorkspace("", { "GET /teams": { status: 200, data: [] } });
    await screen.findByRole("heading", { name: "CTF Hexagon" });
    expect(await screen.findByText(t("workspaces:dashboard.team"))).toBeInTheDocument();
  });

  it("shows the platform and the dates", async () => {
    renderWorkspace("", {}, {
      workspace: { ...HEXAGON, type: "platform", platform: "root_me", starts_at: "2026-11-14T09:00:00Z", ends_at: "2026-11-16T18:00:00Z" },
    });
    expect(await screen.findByText(t("nav:platforms.root_me"))).toBeInTheDocument();
    expect(screen.getByText(/→/)).toBeInTheDocument();
  });

  it("announces the challenges to come", async () => {
    renderWorkspace("");
    expect(await screen.findByText(t("workspaces:dashboard.emptyTitle"))).toBeInTheDocument();
  });

  it("links to the event page in a new tab", async () => {
    renderWorkspace("", {}, { workspace: { ...HEXAGON, event_url: "https://hexagon.ctf/" } });
    const link = await screen.findByRole("link", { name: /hexagon\.ctf/ });
    expect(link).toHaveAttribute("href", "https://hexagon.ctf/");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
  });

  it("lets a Member of the team open the invitation dialog", async () => {
    const user = userEvent.setup();
    renderWorkspace("", {}, { workspace: { ...HEXAGON, my_role: "member" } });

    await user.click(await screen.findByRole("button", { name: t("workspaces:members.invite.open") }));

    expect(await screen.findByRole("dialog", { name: t("workspaces:members.invite.title", { name: HEXAGON.name }) })).toBeInTheDocument();
  });

  it("keeps the invite button from a Viewer", async () => {
    renderWorkspace("", {}, { workspace: { ...HEXAGON, my_role: "viewer" } });
    await screen.findByRole("link", { name: "Team Alpha" });
    expect(inviteButton()).not.toBeInTheDocument();
  });

  it("keeps the invite button off a solo workspace", async () => {
    renderWorkspace("", {}, { workspace: { ...HEXAGON, team_id: null, mode: "solo", my_role: "owner" } });
    await screen.findByText(t("workspaces:dashboard.solo"));
    expect(inviteButton()).not.toBeInTheDocument();
  });

  it("keeps the invite button off an archived workspace", async () => {
    renderWorkspace("", {}, { workspace: { ...HEXAGON, archived: true, my_role: "captain" } });
    await screen.findByRole("link", { name: "Team Alpha" });
    expect(inviteButton()).not.toBeInTheDocument();
  });

  it.each([
    ["a Viewer", { my_role: "viewer" }],
    ["a Member, once the event has ended and locks", { lock_after_end: true, ends_at: "2026-01-01T00:00:00Z" }],
  ] as const)("does not offer a challenge to create to %s", async (_, workspace) => {
    renderWorkspace("", {}, { workspace: { ...HEXAGON, my_role: "member", ...workspace } });
    await screen.findByText(t("workspaces:dashboard.emptyTitle"));
    expect(createLink()).not.toBeInTheDocument();
  });

  it("offers a challenge to create to a Member", async () => {
    renderWorkspace("", {}, { workspace: { ...HEXAGON, my_role: "member" } });
    await screen.findByText(t("workspaces:dashboard.emptyTitle"));
    expect(createLink()).toBeInTheDocument();
  });

  it("says where the challenges stand, each figure leading to them", async () => {
    renderWorkspace("", {
      [SEARCH]: {
        status: 200,
        data: challengePage({
          counts: { todo: 4, in_progress: 3, blocked: 2, solved: 1 },
          category_counts: [{ category: "pwn", total: 10, solved: 1 }],
        }),
      },
    });
    const href = `/w/${HEXAGON.slug}/challenges`;
    expect(await screen.findByRole("link", { name: /^Pwn/ })).toHaveAttribute("href", `${href}?category=pwn`);
    expect(screen.getByText("1/10")).toBeInTheDocument();
    const blocked = screen.getByText(t("workspaces:dashboard.status.blocked")).closest("a");
    expect(blocked).toHaveTextContent("2");
    expect(blocked).toHaveAttribute("href", `${href}?status=blocked`);
    expect(screen.queryByText(t("workspaces:dashboard.emptyTitle"))).not.toBeInTheDocument();
  });

  it("does not call an unread list empty", async () => {
    renderWorkspace("", { [SEARCH]: { status: 429, data: { error: "rate_limited" } } });
    expect(await screen.findByText(t("errors:api.rate_limited"))).toBeInTheDocument();
    expect(screen.queryByText(t("workspaces:dashboard.emptyTitle"))).not.toBeInTheDocument();
  });
});
