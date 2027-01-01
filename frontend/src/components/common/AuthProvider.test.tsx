// src/components/common/AuthProvider.test.tsx
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, renderHook, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { AUTH_ME_QUERY_KEY } from "@/api/auth";
import { AuthProvider } from "@/components/common/AuthProvider";
import { useAuth } from "@/hooks/useAuth";
import { useSetChallengeStatus } from "@/hooks/useOptimisticChallenge";
import { api } from "@/lib/api";
import type { AuthContextValue } from "@/lib/auth";
import { onSessionEnd } from "@/lib/session-end";
import { deferred, fakeApi, type FakeReply } from "@/test/fake-api";
import { withClient } from "@/test/query";

describe("AuthProvider", () => {
  it("empties the whole query cache when the session is lost", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    fakeApi({
      "GET /auth/me": { status: 200, data: { id: "u1", username: "alice" } },
      "GET /workspaces": { status: 401 },
      // The refresh is refused: the session is gone for good.
      "POST /auth/refresh": { status: 401 },
    });
    client.setQueryData(["workspaces"], [{ slug: "ctf-2026" }]);
    client.setQueryData(["legal", "status"], { state: "ok" });

    render(
      <QueryClientProvider client={client}>
        <AuthProvider>
          <div />
        </AuthProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(client.getQueryData(AUTH_ME_QUERY_KEY)).toMatchObject({ username: "alice" }));

    await api.get("/workspaces").catch(() => undefined);

    // Only the answer "nobody is signed in" is left for the next account.
    await waitFor(() =>
      expect(client.getQueryCache().getAll().map((query) => query.queryKey)).toEqual([
        AUTH_ME_QUERY_KEY,
      ]),
    );
    expect(client.getQueryData(AUTH_ME_QUERY_KEY)).toBeNull();
  });

  /** Renders the provider and hands back whatever it last exposed. */
  function mount() {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const seen: { current: AuthContextValue | null } = { current: null };
    function Probe() {
      seen.current = useAuth();
      return <output data-testid="status">{seen.current.status}</output>;
    }
    render(
      <QueryClientProvider client={client}>
        <AuthProvider>
          <Probe />
        </AuthProvider>
      </QueryClientProvider>,
    );
    const status = () => screen.getByTestId("status").textContent;
    return { client, status, auth: () => seen.current as AuthContextValue };
  }

  it("reads a visitor with no session as anonymous, not as loading for good", async () => {
    fakeApi({
      "GET /auth/me": { status: 401 },
      "POST /auth/refresh": { status: 401 },
    });
    const { status } = mount();

    await waitFor(() => expect(status()).toBe("anonymous"));
  });

  it("turns anonymous when the session is lost under a signed-in user", async () => {
    fakeApi({
      "GET /auth/me": { status: 200, data: { id: "u1", username: "alice" } },
      "GET /workspaces": { status: 401 },
      "POST /auth/refresh": { status: 401 },
    });
    const { status } = mount();
    await waitFor(() => expect(status()).toBe("authenticated"));

    await api.get("/workspaces").catch(() => undefined);

    await waitFor(() => expect(status()).toBe("anonymous"));
  });

  it("signs in even if what was left of the session before it ends meanwhile", async () => {
    const answer = deferred<FakeReply>();
    const server = fakeApi({
      "GET /auth/me": { status: 401 },
      "POST /auth/refresh": { status: 401 },
      "GET /workspaces": { status: 401 },
      "POST /auth/login": () => answer.promise,
    });
    const { status, auth } = mount();
    await waitFor(() => expect(status()).toBe("anonymous"));
    const payload = { username_or_email: "alice", password: "x", turnstile_token: "" };
    let signedIn!: Promise<unknown>;
    act(() => {
      signedIn = auth().login(payload);
    });
    await waitFor(() => expect(server.count("POST /auth/login")).toBe(1));
    await act(() => api.get("/workspaces").catch(() => undefined));
    answer.resolve({ status: 200, data: { id: "u1", username: "alice" } });
    await act(() => signedIn);
    expect(status()).toBe("authenticated");
  });

  it("lets no /auth/me answering after the logout sign the account back in", async () => {
    let answerLate: ((reply: FakeReply) => void) | undefined;
    let calls = 0;
    fakeApi({
      "GET /auth/me": () => {
        calls += 1;
        if (calls === 1) return { status: 200, data: { id: "u1", username: "alice" } };
        return new Promise<FakeReply>((resolve) => {
          answerLate = resolve;
        });
      },
      "POST /auth/logout": { status: 204 },
    });
    const { client, status, auth } = mount();
    await waitFor(() => expect(status()).toBe("authenticated"));

    // A refetch on the wire, then the logout, then its answer.
    void auth().reload();
    await waitFor(() => expect(calls).toBe(2));
    await act(() => auth().logout());
    answerLate?.({ status: 200, data: { id: "u1", username: "alice" } });
    await new Promise((resolve) => setTimeout(resolve, 50));

    expect(status()).toBe("anonymous");
    expect(client.getQueryData(AUTH_ME_QUERY_KEY)).toBeNull();
  });

  it.each(["logout", "refusal"])("forgets what was typed and runs the cleanups, and sends nothing more: %s", async (end) => {
    const route = "PATCH /workspaces/ws/challenges/one/status";
    const server = fakeApi({
      "GET /auth/me": { status: 200, data: { id: "u1", username: "alice" } },
      "POST /auth/logout": { status: 204 },
      "POST /auth/refresh": { status: 401 },
      "GET /workspaces": { status: 401 },
      [route]: () => new Promise(() => {}),
    });
    const { client, status, auth } = mount();
    await waitFor(() => expect(status()).toBe("authenticated"));
    const cleanup = vi.fn();
    const off = onSessionEnd(cleanup);

    // Two clicks: the first has left, the second waits for it.
    const { result } = renderHook(() => useSetChallengeStatus(), { wrapper: withClient(client) });
    act(() => result.current.mutate({ slug: "ws", challenge: "one", status: "blocked" }));
    act(() => result.current.mutate({ slug: "ws", challenge: "one", status: "todo" }));
    await waitFor(() => expect(server.count(route)).toBe(1));

    await act(async () => {
      if (end === "logout") await auth().logout();
      else await api.get("/workspaces").catch(() => undefined);
    });
    await waitFor(() => expect(status()).toBe("anonymous"));
    off();
    expect(cleanup).toHaveBeenCalledOnce();
    expect(client.getMutationCache().getAll()).toEqual([]);
    expect(server.count(route)).toBe(1);
  });

  it("still signs in when an older session is refused meanwhile", async () => {
    let answer!: (reply: FakeReply) => void;
    fakeApi({
      "GET /auth/me": { status: 401 },
      "POST /auth/refresh": { status: 401 },
      "GET /workspaces": { status: 401 },
      "POST /auth/login": () => new Promise<FakeReply>((resolve) => (answer = resolve)),
    });
    const { status, auth } = mount();
    await waitFor(() => expect(status()).toBe("anonymous"));
    let signedIn!: Promise<unknown>;
    act(() => {
      signedIn = auth().login({ username_or_email: "alice", password: "x", turnstile_token: "" });
    });
    await act(() => api.get("/workspaces").catch(() => undefined));
    await waitFor(() => expect(answer).toBeDefined());
    answer({ status: 200, data: { id: "u1", username: "alice" } });
    await act(() => signedIn);
    expect(status()).toBe("authenticated");
  });

  it("reads a server that does not answer as unavailable, not as signed out", async () => {
    let up = false;
    fakeApi({
      "GET /auth/me": () => (up ? { status: 200, data: { id: "u1", username: "alice" } } : { status: 503 }),
    });
    const { status, auth } = mount();

    // Past the quick retries: unknown, so no guard sends anyone to /login.
    await waitFor(() => expect(status()).toBe("unavailable"), { timeout: 3000 });

    up = true;
    await act(() => auth().reload());

    await waitFor(() => expect(status()).toBe("authenticated"));
  });
});
