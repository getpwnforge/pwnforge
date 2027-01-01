// src/components/common/account-change.test.tsx
import { useQuery } from "@tanstack/react-query";
import { act, fireEvent, render, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, Link, RouterProvider } from "react-router";
import { beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";

import { SETUP_STATUS_QUERY_KEY } from "@/api/setup";
import { AuthProvider } from "@/components/common/AuthProvider";
import { RequireAuth } from "@/components/common/RequireAuth";
import { SetupGate } from "@/components/common/SetupGate";
import { useAuth } from "@/hooks/useAuth";
import { useFlagReveal } from "@/hooks/useFlagReveal";
import { useMutation } from "@/hooks/useMutation";
import { useNoteDraft } from "@/hooks/useNoteDraft";
import { api } from "@/lib/api";
import type { AuthContextValue } from "@/lib/auth";
import { resetRefreshPause } from "@/lib/refresh-pause";
import { onSessionEnd } from "@/lib/session-end";
import { addUploads, useUploadStore } from "@/stores/uploads";
import { noteResponse, userResponse } from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply, type FakeRoute } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

type Account = "alice" | "bob";
const userOf = (name: Account) =>
  userResponse({ id: `id-of-${name}`, username: name, email: `${name}@example.test` });
const ok = (data: unknown): FakeReply => ({ status: 200, data });
const note = noteResponse({ title: "Leak", body: "base" });
const SEND = "POST /workspaces/ws/challenges/heap/attachments";
const WRITE = "PATCH /thing";

beforeEach(resetRefreshPause);

/** The server as one browser sees it: its cookies, which every tab shares, name one account. */
function browser(routes: Record<string, FakeRoute> = {}) {
  const cookies: { account: Account | null } = { account: "alice" };
  const mine = (answer: (name: Account) => unknown) => (): FakeReply =>
    cookies.account ? ok(answer(cookies.account)) : { status: 401 };
  const server = fakeApi({
    "GET /setup/status": ok({ completed: true }),
    "GET /auth/me": mine(userOf),
    "POST /auth/refresh": mine(userOf),
    "POST /auth/login": () => {
      cookies.account = "bob";
      return ok(userOf("bob"));
    },
    "POST /auth/logout": () => {
      cookies.account = null;
      return { status: 204 };
    },
    "GET /list": mine((name) => `list of ${name}`),
    "POST /workspaces/ws/challenges/heap/flag/reveal": mine((name) => ({ flag: `flag of ${name}` })),
    [SEND]: () => new Promise(() => {}),
    [WRITE]: () => new Promise(() => {}),
    ...routes,
  });
  return { server, cookies };
}

/** One tab on a page that holds a list, a flag, a draft and a write. */
function openTab() {
  const client = testQueryClient();
  const seen: { auth: AuthContextValue | null; renders: string[] } = { auth: null, renders: [] };

  function Page() {
    const { user } = useAuth();
    const list = useQuery({ queryKey: ["list"], queryFn: () => api.get<string>("/list").then(({ data }) => data) });
    const { flag, reveal } = useFlagReveal("ws", "heap");
    const draft = useNoteDraft("ws", "heap", note);
    const write = useMutation({ mutationFn: (text: string) => api.patch("/thing", { text }) });
    const text = [user?.username, list.data ?? "no list", flag ?? "no flag", draft.fields.body].join(" / ");
    seen.renders.push(text);
    return (
      <>
        <p data-testid="page">{text}</p>
        <button onClick={() => void reveal()}>reveal</button>
        <button onClick={() => draft.change({ body: "typed" })}>type</button>
        <button onClick={() => write.mutate("typed")}>write</button>
        <Link to="?tab=two">second tab</Link>
      </>
    );
  }
  function Probe() {
    seen.auth = useAuth();
    return <output data-testid="status">{`${seen.auth.status} ${seen.auth.user?.username ?? "nobody"}`}</output>;
  }
  const router = createMemoryRouter(
    [
      {
        element: <SetupGate />,
        children: [
          { element: <RequireAuth />, children: [{ path: "/", element: <Page /> }] },
          { path: "/login", element: <p>sign in</p> },
        ],
      },
    ],
    { initialEntries: ["/"] },
  );
  const view = render(
    <AuthProvider>
      <Probe />
      <RouterProvider router={router} />
    </AuthProvider>,
    { wrapper: withClient(client), container: document.body.appendChild(document.createElement("div")) },
  );
  const tab = within(view.container);
  return {
    client,
    renders: seen.renders,
    unmount: view.unmount,
    auth: () => seen.auth as AuthContextValue,
    status: () => tab.getByTestId("status").textContent,
    page: () => tab.queryByTestId("page")?.textContent,
    click: (name: string) => fireEvent.click(tab.getByText(name)),
  };
}

/** Everything an account can leave in a tab. */
async function fill(tab: ReturnType<typeof openTab>, server: ReturnType<typeof fakeApi>) {
  await waitFor(() => expect(tab.page()).toBe("alice / list of alice / no flag / base"));
  tab.click("reveal");
  tab.click("type");
  tab.click("write");
  const files = ["a", "b", "c"].map((name) => new File(["x"], name));
  act(() => addUploads({ slug: "ws", challenge: "heap" }, files, tab.client));
  await waitFor(() => expect(tab.page()).toBe("alice / list of alice / flag of alice / typed"));
  await waitFor(() => expect([server.count(SEND), server.count(WRITE)]).toEqual([2, 1]));
}

const credentials = { username_or_email: "bob", password: "x", turnstile_token: "" };
const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 30)));

/** What another tab of this browser hears and says. */
function otherTab() {
  const channel = new BroadcastChannel("pwnforge-session");
  const heard: unknown[] = [];
  channel.onmessage = ({ data }) => heard.push(data);
  onTestFinished(() => channel.close());
  return { heard, tell: () => channel.postMessage("changed") };
}

describe("another account in /auth/me", () => {
  it("ends the session of the one before, whole, then starts that of the new one", async () => {
    const { server, cookies } = browser();
    const tab = openTab();
    await fill(tab, server);
    const cleanup = vi.fn();
    onTestFinished(onSessionEnd(cleanup));

    cookies.account = "bob";
    await act(() => tab.auth().reload());
    await waitFor(() => expect(tab.page()).toBe("bob / list of bob / no flag / base"));
    await settle();

    expect(tab.client.getMutationCache().getAll()).toEqual([]);
    expect(useUploadStore.getState().uploads).toEqual([]);
    // The third file, which waited for its turn, never leaves.
    expect(server.count(SEND)).toBe(2);
    expect(cleanup).toHaveBeenCalledOnce();
    expect(tab.status()).toBe("authenticated bob");
  });

  it("shows nothing of one under the name of the other, not even for one render", async () => {
    const { server, cookies } = browser();
    const tab = openTab();
    await fill(tab, server);
    cookies.account = "bob";
    await act(() => tab.auth().reload());
    await waitFor(() => expect(tab.page()).toBe("bob / list of bob / no flag / base"));

    const first = tab.renders.findIndex((text) => text.startsWith("bob"));
    for (const text of tab.renders.slice(first)) expect(text).not.toMatch(/alice|typed/);
    for (const text of tab.renders.slice(0, first)) expect(text).not.toContain("bob");
  });

  it("does not take the page of the new account down at its next navigation", async () => {
    const { cookies, server } = browser();
    const tab = openTab();
    await fill(tab, server);
    cookies.account = "bob";
    await act(() => tab.auth().reload());
    await waitFor(() => expect(tab.page()).toBe("bob / list of bob / no flag / base"));
    expect(tab.client.getQueryData(SETUP_STATUS_QUERY_KEY)).toEqual({ completed: true });

    tab.click("type");
    tab.click("second tab");
    await settle();
    expect(tab.page()).toBe("bob / list of bob / no flag / typed");
  });

  it("still signs out when the account changed while the logout was under way", async () => {
    const answer = deferred<FakeReply>();
    const { cookies, server } = browser({ "POST /auth/logout": () => answer.promise });
    const tab = openTab();
    await waitFor(() => expect(tab.status()).toBe("authenticated alice"));
    let out!: Promise<void>;
    act(() => {
      out = tab.auth().logout();
    });
    await waitFor(() => expect(server.count("POST /auth/logout")).toBe(1));
    cookies.account = "bob";
    await act(() => tab.auth().reload());
    await waitFor(() => expect(tab.status()).toBe("authenticated bob"));

    // The answer clears the cookies, whoever they name.
    cookies.account = null;
    answer.resolve({ status: 204 });
    await act(() => out);
    expect(tab.status()).toBe("anonymous nobody");
  });
});

it("forgets nothing when an account arrives where there was none: first read, then login", async () => {
  const { cookies } = browser();
  cookies.account = null;
  const tab = openTab();
  const cleanup = vi.fn();
  onTestFinished(onSessionEnd(cleanup));
  await waitFor(() => expect(tab.status()).toBe("anonymous nobody"));
  // The refused refresh ended what there was. From here on, nothing ends.
  cleanup.mockClear();
  tab.client.setQueryData(["instance"], "public");
  await act(() => tab.auth().login(credentials));
  expect(tab.status()).toBe("authenticated bob");
  expect(tab.client.getQueryData(["instance"])).toBe("public");
  expect(cleanup).not.toHaveBeenCalled();
  tab.unmount();

  const next = openTab();
  next.client.setQueryData(["instance"], "public");
  await waitFor(() => expect(next.status()).toBe("authenticated bob"));
  expect(next.client.getQueryData(["instance"])).toBe("public");
  expect(cleanup).not.toHaveBeenCalled();
});

describe("the same account in /auth/me", () => {
  it.each(["read again", "read again at the word of another tab"])("keeps everything: %s", async (how) => {
    const { server, cookies } = browser();
    const tab = openTab();
    await fill(tab, server);
    const cleanup = vi.fn();
    onTestFinished(onSessionEnd(cleanup));
    const lists = server.count("GET /list");

    if (how === "read again") await act(() => tab.auth().reload());
    else otherTab().tell();
    await waitFor(() => expect(server.count("GET /auth/me")).toBe(2));
    await settle();

    expect(cookies.account).toBe("alice");
    expect(tab.page()).toBe("alice / list of alice / flag of alice / typed");
    expect(useUploadStore.getState().uploads.map(({ status }) => status)).toEqual(["sending", "sending", "queued"]);
    expect(tab.client.getMutationCache().getAll()).toHaveLength(1);
    expect(server.count("GET /list")).toBe(lists);
    expect(cleanup).not.toHaveBeenCalled();
  });
});

describe("the other tabs", () => {
  it("hear of a logout and of a login at once, and of nothing else", async () => {
    const { server } = browser();
    const here = openTab();
    const there = openTab();
    await waitFor(() => expect([here.status(), there.status()]).toEqual(["authenticated alice", "authenticated alice"]));
    const { heard } = otherTab();

    await act(() => here.auth().logout());
    await waitFor(() => expect(there.status()).toBe("anonymous nobody"));
    const reads = server.count("GET /auth/me");
    await act(() => here.auth().login(credentials));
    await waitFor(() => expect(there.status()).toBe("authenticated bob"));
    await settle();

    // One read, by the other tab: this one knows already, and no one repeats what was said.
    expect(server.count("GET /auth/me")).toBe(reads + 1);
    expect(heard).toEqual(["changed", "changed"]);
  });

  it("hear of a logout the server did not confirm", async () => {
    browser({ "POST /auth/logout": { status: 503 } });
    const tab = openTab();
    await waitFor(() => expect(tab.status()).toBe("authenticated alice"));
    const { heard } = otherTab();
    await act(() => tab.auth().logout().catch(() => undefined));
    await waitFor(() => expect(heard).toEqual(["changed"]));
  });

  it("do not hear of a login that is refused", async () => {
    browser({ "POST /auth/login": { status: 401 } });
    const tab = openTab();
    await waitFor(() => expect(tab.status()).toBe("authenticated alice"));
    const { heard } = otherTab();
    await act(() => tab.auth().login(credentials).catch(() => undefined));
    await settle();
    expect(heard).toEqual([]);
  });

  it("make this one ask again, even while its first read is on its way", async () => {
    const replies = [deferred<FakeReply>(), deferred<FakeReply>()];
    let asked = 0;
    const { cookies } = browser({ "GET /auth/me": () => replies[asked++]!.promise });
    const tab = openTab();
    await waitFor(() => expect(asked).toBe(1));
    cookies.account = "bob";
    otherTab().tell();
    await waitFor(() => expect(asked).toBe(2));
    replies[1]!.resolve(ok(userOf("bob")));
    await waitFor(() => expect(tab.status()).toBe("authenticated bob"));
    // Left before the cookies changed.
    replies[0]!.resolve(ok(userOf("alice")));
    await settle();
    expect(tab.status()).toBe("authenticated bob");
  });

  it("are left alone once this one is closed", async () => {
    const { server } = browser();
    const tab = openTab();
    await waitFor(() => expect(tab.status()).toBe("authenticated alice"));
    tab.unmount();
    otherTab().tell();
    await settle();
    expect(server.count("GET /auth/me")).toBe(1);
  });

  it.each([
    ["has none", undefined],
    ["refuses it", class { constructor() { throw new Error("SecurityError"); } }],
    ["fails to send", class { postMessage() { throw new Error("InvalidStateError"); } close() { /* nothing open */ } }],
  ])("are not needed: a browser that %s", async (_how, channel) => {
    vi.stubGlobal("BroadcastChannel", channel);
    const { cookies } = browser();
    const tab = openTab();
    await waitFor(() => expect(tab.status()).toBe("authenticated alice"));
    cookies.account = "bob";
    await act(() => tab.auth().reload());
    await waitFor(() => expect(tab.status()).toBe("authenticated bob"));
    await act(() => tab.auth().logout());
    expect(tab.status()).toBe("anonymous nobody");
    await act(() => tab.auth().login(credentials));
    expect(tab.status()).toBe("authenticated bob");
  });
});

it("lets no /auth/me sent before a login put the account before it back", async () => {
  const late = deferred<FakeReply>();
  let asked = 0;
  browser({ "GET /auth/me": () => (asked++ === 0 ? { status: 401 } : late.promise), "POST /auth/refresh": { status: 401 } });
  const tab = openTab();
  await waitFor(() => expect(tab.status()).toBe("anonymous nobody"));
  act(() => void tab.auth().reload());
  await waitFor(() => expect(asked).toBe(2));
  await act(() => tab.auth().login(credentials));
  late.resolve(ok(userOf("alice")));
  await settle();
  expect(tab.status()).toBe("authenticated bob");
});
