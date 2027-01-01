// src/pages/passwords.test.tsx
import { QueryClientProvider, type QueryClient } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import type { ReactElement } from "react";
import { MemoryRouter } from "react-router";
import { describe, expect, it, vi } from "vitest";

import { AuthProvider } from "@/components/common/AuthProvider";
import i18n from "@/lib/i18n";
import { LoginPage } from "@/pages/auth/LoginPage";
import { RegisterPage } from "@/pages/auth/RegisterPage";
import { ResetPasswordPage } from "@/pages/auth/ResetPasswordPage";
import { SetupPage } from "@/pages/public/SetupPage";
import { fakeApi, type FakeReply } from "@/test/fake-api";
import { testQueryClient } from "@/test/query";
import { textOf } from "@/test/secrets";

// Every form that sends a password. A new one goes in this list.

const PASSWORD = "Canary-pass-7f3a!x";
const type = (user: UserEvent, label: string, text: string) =>
  user.type(screen.getByLabelText(i18n.t(label)), text);
const press = async (user: UserEvent, name: string) => {
  const button = screen.getByRole("button", { name: i18n.t(name) });
  await waitFor(() => expect(button).toBeEnabled());
  await user.click(button);
};

type Form = {
  page: ReactElement;
  hash?: string;
  /** The requests that carry the password. */
  routes: string[];
  accepted: FakeReply;
  fill: (user: UserEvent) => Promise<void>;
};

const nobody = { status: 401 };
const admin = async (user: UserEvent) => {
  await type(user, "setup:token.label", "a-setup-token");
  await press(user, "common:actions.next");
  await screen.findByLabelText(i18n.t("common:fields.password"));
  await type(user, "common:fields.handle", "operator");
  await type(user, "common:fields.email", "operator@example.test");
  await type(user, "common:fields.password", PASSWORD);
  await press(user, "common:actions.next");
};

const forms: Record<string, Form> = {
  "sign in": {
    page: <LoginPage />,
    routes: ["POST /auth/login"],
    accepted: { status: 200, data: { id: "u1", username: "alice" } },
    fill: async (user) => {
      await type(user, "auth:login.identifier", "alice");
      await type(user, "common:fields.password", PASSWORD);
      await press(user, "auth:login.submit");
    },
  },
  "sign up": {
    page: <RegisterPage />,
    routes: ["POST /auth/register"],
    accepted: { status: 202 },
    fill: async (user) => {
      await type(user, "common:fields.handle", "alice");
      await type(user, "common:fields.email", "alice@example.test");
      await type(user, "common:fields.password", PASSWORD);
      await user.click(screen.getByRole("checkbox"));
      await press(user, "auth:register.submit");
    },
  },
  "reset a password": {
    page: <ResetPasswordPage />,
    hash: "#token=a-link-token",
    routes: ["POST /auth/password/reset"],
    accepted: { status: 204 },
    fill: async (user) => {
      await type(user, "auth:resetPassword.newPassword", PASSWORD);
      await type(user, "auth:resetPassword.confirmPassword", PASSWORD);
      await press(user, "auth:resetPassword.submit");
    },
  },
  "check the administrator": {
    page: <SetupPage />,
    routes: ["POST /setup/validate-admin"],
    accepted: { status: 204 },
    fill: admin,
  },
  "create the administrator": {
    page: <SetupPage />,
    routes: ["POST /setup"],
    accepted: { status: 201, data: { id: "u1" } },
    fill: async (user) => {
      await admin(user);
      await screen.findByLabelText(i18n.t("setup:settings.locale"));
      await press(user, "common:actions.next");
      await screen.findByRole("button", { name: i18n.t("setup:actions.finish") });
      await press(user, "setup:actions.finish");
    },
  },
};

/** What is kept once the answer has come, and what the consoles were told. */
function traces(client: QueryClient, spies: { mock: { calls: unknown[] } }[]) {
  return textOf([
    client.getMutationCache().getAll().map(({ state }) => state),
    client.getQueryCache().getAll().map(({ queryKey, state }) => [queryKey, state]),
    spies.map(({ mock }) => mock.calls),
    { ...localStorage },
    { ...sessionStorage },
  ]);
}

describe.each(Object.entries(forms))("%s", (_name, { page, hash = "", routes, accepted, fill }) => {
  it.each([
    ["accepted", accepted],
    ["refused", { status: 422, data: { error: "password_compromised" } }],
  ])("keeps the password nowhere once %s", async (_how, reply) => {
    window.history.replaceState(null, "", `/${hash}`);
    const spies = (["log", "warn", "error"] as const).map((method) => vi.spyOn(console, method));
    const server = fakeApi({
      "GET /auth/me": nobody,
      "POST /auth/refresh": nobody,
      "GET /instance/config": { status: 200, data: { hide_landing_page: false, turnstile_site_key: null } },
      "GET /legal/versions": { status: 200, data: { terms_version: "1.0", privacy_version: "1.0" } },
      "GET /setup/email-config": { status: 200, data: { backend: "console", from: "a@b.test", public_url: "x" } },
      "POST /setup/validate-admin": { status: 204 },
      ...Object.fromEntries(routes.map((route) => [route, reply])),
    });
    const client = testQueryClient();
    render(
      <QueryClientProvider client={client}>
        <AuthProvider>
          <MemoryRouter>{page}</MemoryRouter>
        </AuthProvider>
      </QueryClientProvider>,
    );
    const user = userEvent.setup();
    await fill(user);

    await waitFor(() => expect(server.count(routes[0])).toBe(1));
    expect(textOf(server.requests)).toContain(PASSWORD);
    if (reply !== accepted) {
      // The form says so: the answer has been dealt with.
      await screen.findByText(i18n.t("errors:api.password_compromised"));
    }
    await waitFor(() => expect(client.isMutating()).toBe(0));
    expect(traces(client, spies)).not.toContain(PASSWORD);
  });
});
