// src/pages/auth/ConfirmEmailPage.test.tsx
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router";
import { describe, expect, it, vi } from "vitest";

import * as authApi from "@/api/auth";
import i18n from "@/lib/i18n";
import { AuthContext, type AuthContextValue } from "@/lib/auth";
import { ConfirmEmailPage } from "@/pages/auth/ConfirmEmailPage";
import { fakeApi, type FakeRoute } from "@/test/fake-api";
import type { EmailPreview } from "@/types/api";

const PREVIEW = "POST /auth/email/preview";
const VERIFY = "POST /auth/email/verify";
const RESEND = "POST /auth/email/resend";

const named = (username: string) => ({ username, created_at: "2026-12-29T10:00:00Z" });

const preview = (changes: Partial<EmailPreview> = {}): FakeRoute => ({
  status: 200,
  data: { account: named("m0nster"), confirmed: false, usable: true, others: [], more: false, ...changes },
});

const refused = (status: number, error: string): FakeRoute => ({ status, data: { error } });

const confirmButton = (username: string) => ({
  name: i18n.t("auth:confirmEmail.prompt.confirm", { username }),
});
const resendButton = (username: string) => ({
  name: i18n.t("auth:confirmEmail.prompt.resend", { username }),
});

/** Opens the link, with the real API calls for what the page uses and nothing else. */
function openLink(routes: Record<string, FakeRoute>, hash = "#token=abc123") {
  window.history.replaceState(null, "", `/auth/email/verify${hash}`);
  const server = fakeApi(routes);
  const auth: AuthContextValue = {
    user: null,
    status: "anonymous",
    confirmEmail: authApi.confirmEmail,
    resendVerification: authApi.resendVerification,
    login: vi.fn(),
    register: vi.fn(),
    logout: vi.fn(),
    forgotPassword: vi.fn(),
    resetPassword: vi.fn(),
    reload: vi.fn(),
  };
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });

  render(
    <QueryClientProvider client={client}>
      <AuthContext value={auth}>
        <MemoryRouter>
          <ConfirmEmailPage />
        </MemoryRouter>
      </AuthContext>
    </QueryClientProvider>,
  );
  return { server, user: userEvent.setup() };
}

describe("ConfirmEmailPage", () => {
  it("names the account on load and confirms it only on a click, once", async () => {
    const { server, user } = openLink({ [PREVIEW]: preview(), [VERIFY]: { status: 204 } });

    const confirm = await screen.findByRole("button", confirmButton("m0nster"));
    expect(
      screen.getByText(i18n.t("auth:confirmEmail.prompt.description", { username: "m0nster" })),
    ).toBeInTheDocument();
    expect(screen.getByText(i18n.t("auth:confirmEmail.prompt.warning"))).toBeInTheDocument();
    // A link scanner that runs the page's script stops here.
    expect(server.requests).toEqual([
      { method: "POST", url: "/auth/email/preview", body: { token: "abc123" } },
    ]);

    await user.dblClick(confirm);

    expect(
      await screen.findByText(i18n.t("auth:confirmEmail.success.description", { username: "m0nster" })),
    ).toBeInTheDocument();
    expect(server.requests.slice(1)).toEqual([
      { method: "POST", url: "/auth/email/verify", body: { token: "abc123", username: "m0nster" } },
    ]);
  });

  it("chooses no account for the reader when several wait on the address", async () => {
    const { server, user } = openLink({
      [PREVIEW]: preview({ others: [named("mine"), named("another")] }),
      [VERIFY]: { status: 204 },
    });

    expect(await screen.findByText(i18n.t("auth:confirmEmail.prompt.several"))).toBeInTheDocument();
    expect(screen.getByText(i18n.t("auth:confirmEmail.prompt.warning"))).toBeInTheDocument();
    for (const radio of screen.getAllByRole("radio")) expect(radio).not.toBeChecked();
    expect(screen.getByRole("button", { name: i18n.t("auth:confirmEmail.prompt.choose") })).toBeDisabled();

    await user.click(screen.getByRole("radio", { name: "mine" }));
    await user.click(screen.getByRole("button", confirmButton("mine")));

    expect(
      await screen.findByText(i18n.t("auth:confirmEmail.success.description", { username: "mine" })),
    ).toBeInTheDocument();
    expect(server.requests.at(-1)?.body).toEqual({ token: "abc123", username: "mine" });
  });

  it("takes the name of an account the list has no room for", async () => {
    const { server, user } = openLink({
      [PREVIEW]: preview({ others: [named("another")], more: true }),
      [VERIFY]: { status: 204 },
    });

    await user.click(await screen.findByRole("radio", { name: i18n.t("auth:confirmEmail.prompt.unlisted") }));
    expect(screen.getByRole("button", { name: i18n.t("auth:confirmEmail.prompt.choose") })).toBeDisabled();
    await user.type(screen.getByRole("textbox"), "mine");
    await user.click(screen.getByRole("button", confirmButton("mine")));

    await screen.findByText(i18n.t("auth:confirmEmail.success.description", { username: "mine" }));
    expect(server.requests.at(-1)?.body).toEqual({ token: "abc123", username: "mine" });
  });

  it("offers a new link, for the account chosen, when this one is spent", async () => {
    const { server, user } = openLink({
      [PREVIEW]: preview({ usable: false, others: [named("mine")] }),
      [RESEND]: { status: 202 },
    });

    expect(await screen.findByText(i18n.t("auth:confirmEmail.prompt.spent"))).toBeInTheDocument();
    await user.click(screen.getByRole("radio", { name: "mine" }));
    await user.click(screen.getByRole("button", resendButton("mine")));

    expect(await screen.findByText(i18n.t("auth:confirmEmail.resent.title"))).toBeInTheDocument();
    expect(server.requests.at(-1)).toEqual({
      method: "POST",
      url: "/auth/email/resend",
      body: { token: "abc123", username: "mine" },
    });
    expect(server.count(VERIFY)).toBe(0);
  });

  it("offers a new link when this one expires while the page is open", async () => {
    const { user } = openLink({
      [PREVIEW]: preview(),
      [VERIFY]: refused(422, "token_expired"),
    });

    await user.click(await screen.findByRole("button", confirmButton("m0nster")));

    expect(await screen.findByRole("button", resendButton("m0nster"))).toBeEnabled();
  });

  it("says when another account confirmed the address first", async () => {
    const taken = refused(409, "email_already_confirmed");
    const sentence = i18n.t("errors:api.email_already_confirmed");
    const { user } = openLink({ [PREVIEW]: preview(), [VERIFY]: taken });
    await user.click(await screen.findByRole("button", confirmButton("m0nster")));
    expect(await screen.findByText(sentence)).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("asks nothing about an account already confirmed", async () => {
    openLink({ [PREVIEW]: preview({ confirmed: true, usable: false }) });
    expect(await screen.findByText(i18n.t("auth:confirmEmail.success.title"))).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("offers nothing without a token", async () => {
    const { server } = openLink({}, "");
    expect(
      await screen.findByText(i18n.t("auth:confirmEmail.error.missingToken")),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    expect(server.requests).toEqual([]);
  });

  it("offers nothing for a link nobody issued", async () => {
    openLink({ [PREVIEW]: refused(422, "token_invalid") });
    expect(await screen.findByText(i18n.t("errors:api.token_invalid"))).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });
});
