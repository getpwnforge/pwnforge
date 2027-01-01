// src/hooks/useSecretCall.test.ts
import { act, renderHook } from "@testing-library/react";
import { expect, it } from "vitest";

import { useSecretCall } from "@/hooks/useSecretCall";
import { api } from "@/lib/api";
import { runSessionEnd } from "@/lib/session-end";
import { deferred, fakeApi, type FakeReply } from "@/test/fake-api";
import { textOf } from "@/test/secrets";

const CANARY = "canary-password-7f3a";
const send = (password: string) => api.post<string>("/secret", { password }).then(({ data }) => data);

it("gives the answer, and keeps nothing of what it was called with", async () => {
  fakeApi({ "POST /secret": { status: 200, data: "done" } });
  const { result } = renderHook(() => useSecretCall(send));
  await act(async () => expect(await result.current.send(CANARY)).toBe("done"));
  expect(result.current).toMatchObject({ isPending: false, error: null });
  expect(textOf(result.current)).not.toContain(CANARY);
});

it("says why it failed, all but the request", async () => {
  const data = {
    error: "email_not_verified",
    fields: { password: ["length"] },
    retry_after_secs: 9,
    detail: "why",
    resend_token: "handle",
  };
  fakeApi({ "POST /secret": { status: 403, data } });
  const { result } = renderHook(() => useSecretCall(send));
  let thrown: unknown;
  await act(async () => {
    thrown = await result.current.send(CANARY).catch((error: unknown) => error);
  });
  expect(result.current.error).toBe(thrown);
  expect(thrown).toMatchObject({
    code: "email_not_verified",
    status: 403,
    fields: { password: ["length"] },
    retryAfterSecs: 9,
    detail: "why",
    resendToken: "handle",
  });
  expect(textOf(thrown)).not.toContain(CANARY);
});

it("stays pending when a session ends, which a visitor signing in does not have", async () => {
  const answer = deferred<FakeReply>();
  fakeApi({ "POST /secret": () => answer.promise });
  const { result } = renderHook(() => useSecretCall(send));
  let sent!: Promise<unknown>;
  act(() => {
    sent = result.current.send(CANARY).catch(() => undefined);
  });
  act(() => runSessionEnd());
  expect(result.current.isPending).toBe(true);
  answer.resolve({ status: 422, data: { error: "password_compromised" } });
  await act(() => sent);
  expect(result.current.error).toMatchObject({ code: "password_compromised" });
});
