// src/pages/auth/LoginPage.test.tsx
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router";
import { expect, it, vi } from "vitest";

import * as authApi from "@/api/auth";
import { AuthContext, type AuthContextValue } from "@/lib/auth";
import i18n from "@/lib/i18n";
import { LoginPage } from "@/pages/auth/LoginPage";
import { fakeApi, type FakeRoute } from "@/test/fake-api";

async function signIn(answer: FakeRoute) {
  fakeApi({
    "GET /instance/config": { status: 200, data: { hide_landing_page: false, turnstile_site_key: null } },
    "POST /auth/login": answer,
  });
  const auth: AuthContextValue = {
    user: null,
    status: "anonymous",
    register: vi.fn(),
    login: authApi.login,
    logout: vi.fn(),
    confirmEmail: vi.fn(),
    resendVerification: vi.fn(),
    forgotPassword: vi.fn(),
    resetPassword: vi.fn(),
    reload: vi.fn(),
  };
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } })}
    >
      <AuthContext value={auth}>
        <MemoryRouter>
          <LoginPage />
        </MemoryRouter>
      </AuthContext>
    </QueryClientProvider>,
  );

  const user = userEvent.setup();
  await user.type(screen.getByLabelText(i18n.t("auth:login.identifier")), "player@example.test");
  await user.type(screen.getByLabelText(i18n.t("common:fields.password")), "a-long-test-password-1!");
  const submit = screen.getByRole("button", { name: i18n.t("auth:login.submit") });
  await waitFor(() => expect(submit).toBeEnabled());
  await user.click(submit);
  return screen.findByRole("alert");
}

// The server cannot say that the address is waiting to be confirmed: that
// would say it has an account. So every refusal does.
it("says what to do about an address that is not confirmed yet, on every refusal", async () => {
  const alert = await signIn({ status: 401, data: { error: "invalid_credentials" } });
  expect(alert).toHaveTextContent(i18n.t("auth:login.errors.invalidCredentials"));
});

it("points to the reset when the attempts are used up", async () => {
  const alert = await signIn({ status: 429, data: { error: "rate_limited" } });
  expect(alert).toHaveTextContent("Forgot password?");
});
