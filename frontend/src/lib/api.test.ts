// src/lib/api.test.ts
import { beforeEach, describe, expect, it, vi } from "vitest";

import { api, endSession, setSessionResumedHandler, setUnauthenticatedHandler } from "@/lib/api";
import { noteRefreshed, resetRefreshPause } from "@/lib/refresh-pause";
import { runSessionEnd } from "@/lib/session-end";
import { deferred, fakeApi, type FakeReply } from "@/test/fake-api";

beforeEach(resetRefreshPause);

const logout = () => api.post("/auth/logout", null, { skipAuthRefresh: true });

/** Refused once with a 401, as an expired access token is, then answered. */
function expiredOnce(): () => FakeReply {
  let calls = 0;
  return () => (calls++ === 0 ? { status: 401 } : { status: 200, data: {} });
}

describe("endSession", () => {
  it("waits for the refresh in flight before sending the logout", async () => {
    const refresh = deferred<FakeReply>();
    const order: string[] = [];
    const server = fakeApi({
      "GET /workspaces": { status: 401 },
      "POST /auth/refresh": async () => {
        const reply = await refresh.promise;
        order.push("refresh answered");
        return reply;
      },
      "POST /auth/logout": () => {
        order.push("logout sent");
        return { status: 204 };
      },
    });

    const waiting = api.get("/workspaces").catch((error: unknown) => error);
    await vi.waitFor(() => expect(server.count("POST /auth/refresh")).toBe(1));

    const ending = endSession(logout);
    refresh.resolve({ status: 204 });
    await ending;
    await waiting;

    // Logging out first would let the refresh put its cookies back after.
    expect(order).toEqual(["refresh answered", "logout sent"]);
  });

  it("starts no refresh while the logout is under way", async () => {
    const logoutReply = deferred<FakeReply>();
    const server = fakeApi({
      "GET /teams": { status: 401 },
      "POST /auth/refresh": { status: 204 },
      "POST /auth/logout": () => logoutReply.promise,
    });

    const ending = endSession(logout);
    await vi.waitFor(() => expect(server.count("POST /auth/logout")).toBe(1));

    const refused = await api.get("/teams").catch((error: unknown) => error);

    expect(server.count("POST /auth/refresh")).toBe(0);
    expect(refused).toMatchObject({ status: 401 });

    logoutReply.resolve({ status: 204 });
    await ending;
  });

  it("does not replay a request once the session it waited for is ended", async () => {
    const refresh = deferred<FakeReply>();
    const server = fakeApi({
      "GET /challenges": { status: 401 },
      "POST /auth/refresh": () => refresh.promise,
      "POST /auth/logout": { status: 204 },
    });

    const waiting = api.get("/challenges").catch((error: unknown) => error);
    await vi.waitFor(() => expect(server.count("POST /auth/refresh")).toBe(1));

    const ending = endSession(logout);
    refresh.resolve({ status: 204 });
    await ending;

    // The refresh did succeed, but for the session that just ended.
    expect(await waiting).toMatchObject({ status: 401 });
    expect(server.count("GET /challenges")).toBe(1);
  });

  it("does not replay a write once another account has taken the place of its own", async () => {
    const refresh = deferred<FakeReply>();
    const server = fakeApi({
      "PATCH /notes": expiredOnce(),
      "POST /auth/refresh": () => refresh.promise,
    });
    const waiting = api.patch("/notes").catch((error: unknown) => error);
    await vi.waitFor(() => expect(server.count("POST /auth/refresh")).toBe(1));
    runSessionEnd();
    refresh.resolve({ status: 204 });
    expect(await waiting).toMatchObject({ status: 401 });
    expect(server.count("PATCH /notes")).toBe(1);
  });
});

describe("the refresh lock", () => {
  it("rotates inside the cross-tab lock when the browser has one", async () => {
    const order: string[] = [];
    const request = vi.fn(async (_name: string, callback: () => Promise<unknown>) => {
      order.push("lock taken");
      const result = await callback();
      order.push("lock released");
      return result;
    });
    vi.stubGlobal("navigator", Object.create(navigator, { locks: { value: { request } } }));
    fakeApi({
      "GET /notes": expiredOnce(),
      "POST /auth/refresh": () => {
        order.push("refresh sent");
        return { status: 204 };
      },
    });

    await expect(api.get("/notes")).resolves.toMatchObject({ status: 200 });

    expect(request).toHaveBeenCalledWith("pwnforge-auth-refresh", expect.any(Function));
    expect(order).toEqual(["lock taken", "refresh sent", "lock released"]);
  });

  it("falls back to one rotation per tab without it", async () => {
    expect("locks" in navigator).toBe(false);
    const refresh = deferred<FakeReply>();
    const server = fakeApi({
      "GET /notes": expiredOnce(),
      "GET /teams": expiredOnce(),
      "POST /auth/refresh": () => refresh.promise,
    });

    const both = Promise.all([api.get("/notes"), api.get("/teams")]);
    await vi.waitFor(() => expect(server.count("GET /teams")).toBe(1));
    await vi.waitFor(() => expect(server.count("GET /notes")).toBe(1));
    refresh.resolve({ status: 204 });

    await expect(both).resolves.toHaveLength(2);
    // Two 401s at once share one rotation instead of spending the token twice.
    expect(server.count("POST /auth/refresh")).toBe(1);
  });
});

describe("a refresh that fails", () => {
  it("keeps the session when the server does not answer", async () => {
    const lost = vi.fn();
    const stop = setUnauthenticatedHandler(lost);
    fakeApi({
      "GET /teams": { status: 401 },
      // A restart: the proxy answers, the backend does not.
      "POST /auth/refresh": { status: 503 },
    });

    const error = await api.get("/teams").catch((caught: unknown) => caught);

    // Not the 401 of the first request, which reads as "nobody is signed in".
    expect(error).toMatchObject({ status: 503 });
    expect(lost).not.toHaveBeenCalled();
    stop();
  });

  it("ends it when the server refuses", async () => {
    const lost = vi.fn();
    const stop = setUnauthenticatedHandler(lost);
    fakeApi({
      "GET /teams": { status: 401 },
      "POST /auth/refresh": { status: 401 },
    });

    await api.get("/teams").catch(() => undefined);

    expect(lost).toHaveBeenCalledOnce();
    stop();
  });
});

describe("a refresh the server asks to delay", () => {
  const limited = { status: 429, data: { error: "rate_limited", retry_after_secs: 60 } };

  beforeEach(() => {
    vi.useFakeTimers();
    return () => vi.useRealTimers();
  });

  it("keeps the session, and asks nothing more until the delay has passed", async () => {
    const lost = vi.fn();
    const stop = setUnauthenticatedHandler(lost);
    const server = fakeApi({ "GET /teams": { status: 401 }, "POST /auth/refresh": limited });

    for (let request = 0; request < 5; request += 1) {
      const error = await api.get("/teams").catch((caught: unknown) => caught);
      expect(error).toMatchObject({ status: 429, code: "rate_limited" });
    }
    await vi.advanceTimersByTimeAsync(59_000);

    expect(server.count("POST /auth/refresh")).toBe(1);
    expect(lost).not.toHaveBeenCalled();
    stop();
    await endSession(() => Promise.resolve());
  });

  it("refreshes once the delay has passed, then says so", async () => {
    const resumed = vi.fn();
    const stop = setSessionResumedHandler(resumed);
    const replies: FakeReply[] = [limited, limited, { status: 200 }];
    const server = fakeApi({
      "GET /teams": { status: 401 },
      "GET /notes": { status: 401 },
      "POST /auth/refresh": () => replies.shift() ?? { status: 599 },
    });

    await Promise.allSettled([api.get("/teams"), api.get("/notes")]);
    await vi.advanceTimersByTimeAsync(66_000);
    // Limited again: another wait, not a loop.
    expect(server.count("POST /auth/refresh")).toBe(2);
    expect(resumed).not.toHaveBeenCalled();

    await vi.advanceTimersByTimeAsync(66_000);
    expect(server.count("POST /auth/refresh")).toBe(3);
    expect(resumed).toHaveBeenCalledOnce();

    await vi.advanceTimersByTimeAsync(3_600_000);
    expect(server.count("POST /auth/refresh")).toBe(3);
    stop();
  });

  it("waits for a proxy that gives no delay", async () => {
    const server = fakeApi({ "GET /teams": { status: 401 }, "POST /auth/refresh": { status: 429 } });

    await api.get("/teams").catch(() => undefined);
    await vi.advanceTimersByTimeAsync(29_000);
    expect(server.count("POST /auth/refresh")).toBe(1);
    await vi.advanceTimersByTimeAsync(7_000);
    expect(server.count("POST /auth/refresh")).toBe(2);
    await endSession(() => Promise.resolve());
  });

  it("holds back when another tab was told to wait", async () => {
    localStorage.setItem("pwnforge-refresh-paused-until", String(Date.now() + 60_000));
    const server = fakeApi({ "GET /teams": { status: 401 }, "POST /auth/refresh": { status: 200 } });

    const error = await api.get("/teams").catch((caught: unknown) => caught);

    expect(error).toMatchObject({ status: 429 });
    expect(server.count("POST /auth/refresh")).toBe(0);
    await endSession(() => Promise.resolve());
  });

  it("does not wait on a delay longer than any the server gives", async () => {
    localStorage.setItem("pwnforge-refresh-paused-until", String(Date.now() + 86_400_000));
    const server = fakeApi({ "GET /teams": expiredOnce(), "POST /auth/refresh": { status: 200 } });

    await expect(api.get("/teams")).resolves.toMatchObject({ status: 200 });
    expect(server.count("POST /auth/refresh")).toBe(1);
  });

  it("drops the retry when the session ends", async () => {
    const server = fakeApi({ "GET /teams": { status: 401 }, "POST /auth/refresh": limited });

    await api.get("/teams").catch(() => undefined);
    await endSession(() => Promise.resolve());
    await vi.advanceTimersByTimeAsync(3_600_000);

    expect(server.count("POST /auth/refresh")).toBe(1);
  });
});

describe("another tab refreshing first", () => {
  it("is not followed by a second rotation", async () => {
    // The other tab holds the lock, and refreshes while this one waits.
    const request = async (_name: string, callback: () => Promise<unknown>) => {
      await new Promise((resolve) => setTimeout(resolve, 5));
      noteRefreshed();
      return callback();
    };
    vi.stubGlobal("navigator", Object.create(navigator, { locks: { value: { request } } }));
    const server = fakeApi({ "GET /notes": expiredOnce(), "POST /auth/refresh": { status: 200 } });

    await expect(api.get("/notes")).resolves.toMatchObject({ status: 200 });

    expect(server.count("POST /auth/refresh")).toBe(0);
  });
});
