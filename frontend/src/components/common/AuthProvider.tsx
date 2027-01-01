// src/components/common/AuthProvider.tsx
import { useCallback, useEffect, useMemo, useRef } from "react";
import type { ReactNode } from "react";
import { hashKey, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useMutation } from "@/hooks/useMutation";
import { setSessionResumedHandler, setUnauthenticatedHandler } from "@/lib/api";
import { isRateLimited } from "@/lib/api-error";
import { joinSessionChannel, type SessionChannel } from "@/lib/session-channel";
import { runSessionEnd } from "@/lib/session-end";
import { AuthContext, type AuthContextValue, type AuthStatus } from "@/lib/auth";
import {
  AUTH_ME_QUERY_KEY,
  confirmEmail as confirmEmailRequest,
  fetchCurrentUser,
  forgotPassword as forgotPasswordRequest,
  login as loginRequest,
  logout as logoutRequest,
  register as registerRequest,
  resendVerification as resendVerificationRequest,
  resetPassword as resetPasswordRequest,
} from "@/api/auth";
import { SETUP_STATUS_QUERY_KEY } from "@/api/setup";
import type {
  ForgotPasswordPayload,
  EmailResendPayload,
  EmailVerifyPayload,
  LoginPayload,
  User,
} from "@/types/api";
import { toast } from "sonner";
import { useTranslation } from "react-i18next";
import { Loader2Icon } from "lucide-react";

const AUTH_ME_QUERY_HASH = hashKey(AUTH_ME_QUERY_KEY);

/**
 * What outlives an account: the session's own query, and the setup's, which is
 * the instance's. `SetupGate` stays on the page when the account changes, and
 * without its answer would take the next page down to ask for it again.
 */
const KEPT_QUERY_HASHES = new Set([AUTH_ME_QUERY_HASH, hashKey(SETUP_STATUS_QUERY_KEY)]);

const SERVER_TOAST = "server-unreachable";
const SERVER_BACK_TOAST = "server-back";

/**
 * Forgets what the account leaves in this tab: every cached answer, so that the
 * next one is not served this one's, the writes, which hold what was typed, and
 * what the rest of the app keeps (see `onSessionEnd`).
 */
function forgetAccount(queryClient: QueryClient) {
  queryClient.removeQueries({ predicate: (query) => !KEPT_QUERY_HASHES.has(query.queryHash) });
  queryClient.getMutationCache().clear();
  runSessionEnd();
}

/**
 * Drops an /auth/me already on the wire: it may have left with the cookies of
 * another session, and must not land afterwards and put its account back.
 */
function dropCurrentRead(queryClient: QueryClient) {
  void queryClient.cancelQueries({ queryKey: AUTH_ME_QUERY_KEY, exact: true });
}

/**
 * Forgets the session client-side: its account, and the session's own query is
 * set to "nobody".
 *
 * Set, not removed. The provider's observer would stay on the removed query,
 * whose fetch the removal cancels without a word, and `status` would read
 * `loading`, or the old user, until something else happened to re-render the
 * provider: a visitor with no session would wait on the spinner for good.
 */
function forgetSession(queryClient: QueryClient) {
  dropCurrentRead(queryClient);
  queryClient.setQueryData(AUTH_ME_QUERY_KEY, null);
  forgetAccount(queryClient);
}

type StatusWaiter = { wanted: AuthStatus; resolve: () => void };

/**
 * Holds the session for the whole app.
 *
 * Mounted above the router and using no router hook of its own, so a redirect
 * decision stays where it belongs — in the route guard, not here.
 */
export function AuthProvider({ children }: Readonly<{ children: ReactNode }>) {
  const queryClient = useQueryClient();
  const { t } = useTranslation("auth");

  const {
    data: user,
    isPending,
    refetch,
    isError,
    error,
  } = useQuery({
    queryKey: AUTH_ME_QUERY_KEY,
    queryFn: fetchCurrentUser,
    // A 401 never reaches here, fetchCurrentUser turns it into null: what
    // fails is the server itself (no answer, 5xx). Two quick retries cover a
    // restart; past that the status reads `unavailable` and the query keeps
    // asking every few seconds until the server is back. Except when told to
    // wait: the resumed handler below asks again once the delay has passed.
    retry: (failures, failure) => !isRateLimited(failure) && failures < 2,
    retryDelay: (attempt) => 250 * 2 ** attempt,
    refetchInterval: ({ state }) =>
      state.status === "error" && state.data === undefined && !isRateLimited(state.error) ? 5000 : false,
    staleTime: 5 * 60 * 1000,
    refetchOnWindowFocus: true,
  });

  // Another account than the one shown: another tab signed out, then in, and
  // the cookies are shared. That is the end of this tab's session. Heard from
  // the cache and not from a render, which would come too late: the account
  // before is forgotten in the same step as the new one is set.
  useEffect(() => {
    const read = () => queryClient.getQueryData<User | null>(AUTH_ME_QUERY_KEY)?.id;
    let shown = read();
    return queryClient.getQueryCache().subscribe(({ query }) => {
      if (query.queryHash !== AUTH_ME_QUERY_HASH) return;
      const before = shown;
      shown = read();
      if (before && shown && before !== shown) forgetAccount(queryClient);
    });
  }, [queryClient]);

  // A login or a logout in another tab: ask again who is signed in, rather than
  // at the next focus. The answer decides, the message says nothing more.
  const otherTabs = useRef<SessionChannel | null>(null);
  useEffect(() => {
    const channel = joinSessionChannel(() => {
      dropCurrentRead(queryClient);
      void refetch();
    });
    otherTabs.current = channel;
    return () => channel.leave();
  }, [queryClient, refetch]);

  // Session lost outside of any component — an expired refresh token surfacing
  // on a background query, for instance.
  useEffect(
    () =>
      setUnauthenticatedHandler(() => {
        const hadSession = queryClient.getQueryData(AUTH_ME_QUERY_KEY) != null;

        forgetSession(queryClient);

        if (hadSession) {
          // Same sentence the inline error uses for this code — kept as one
          // string so the two cannot drift apart. Stable id: several requests
          // waiting on the same refused refresh each land here, one toast must
          // come out.
          toast.warning(t("errors:api.invalid_refresh_token"), { id: "session-expired" });
        }
      }),
    [queryClient, t],
  );

  // The session refreshed after a wait the server asked for: ask again for
  // what is on screen and failed meanwhile, and for nothing else.
  useEffect(
    () =>
      setSessionResumedHandler(() => {
        void queryClient.refetchQueries({
          type: "active",
          predicate: (query) => query.state.status === "error",
        });
      }),
    [queryClient],
  );

  // `mutateAsync` is the only stable reference a mutation result exposes; the
  // result object itself is rebuilt on every render and would invalidate the
  // memo below at each pass.
  //
  // `login`, `register` and `resetPassword` are not mutations, which keep what
  // they are called with: the password, for as long as this provider is there.

  // No cache write: verifying an address does not open a session.
  const { mutateAsync: confirmEmailAsync } = useMutation({ mutationFn: confirmEmailRequest });

  const { mutateAsync: forgotPasswordAsync } = useMutation({ mutationFn: forgotPasswordRequest });

  const { mutateAsync: resendVerificationAsync } = useMutation({
    mutationFn: resendVerificationRequest,
  });

  const { mutateAsync: logoutAsync } = useMutation({ mutationFn: logoutRequest });

  let status: AuthStatus;
  if (isPending) {
    status = "loading";
  } else if (user) {
    status = "authenticated";
  } else if (isError) {
    // No answer is not "signed out": sending this visitor to the sign-in
    // page would lose where they were for a server that is only restarting.
    status = "unavailable";
  } else {
    status = "anonymous";
  }

  // Says why the page waits while the server is away, and when it is back.
  // The "back" toast is a new one: updating by id merges the options, and it
  // would keep the endless duration, the spinner and the colors.
  const limited = isRateLimited(error);
  const wasUnavailable = useRef(false);
  useEffect(() => {
    if (status === "unavailable") {
      wasUnavailable.current = true;
      toast.warning(t(limited ? "errors:api.rate_limited" : "errors:generic.server_unreachable"), {
        id: SERVER_TOAST,
        duration: Infinity,
        richColors: true,
        icon: <Loader2Icon aria-hidden className="size-4 animate-spin" />,
      });
    } else if (wasUnavailable.current && status !== "loading") {
      wasUnavailable.current = false;
      toast.dismiss(SERVER_TOAST);
      toast.success(t("errors:generic.server_back"), { id: SERVER_BACK_TOAST, richColors: true });
    }
  }, [status, limited, t]);

  // The cache changes as soon as login or logout answers, but this provider
  // only hears of it on React Query's next batched notification. A caller
  // navigating right away would reach route guards still reading the old
  // status, and be bounced: back to the sign-in form after signing in, back
  // into the app after signing out. Both calls therefore resolve once the
  // new status has been rendered, which is when every guard has it too.
  const renderedStatus = useRef(status);
  const statusWaiters = useRef(new Set<StatusWaiter>());

  useEffect(() => {
    renderedStatus.current = status;
    for (const waiter of statusWaiters.current) {
      if (waiter.wanted === status) {
        statusWaiters.current.delete(waiter);
        waiter.resolve();
      }
    }
  }, [status]);

  const untilRendered = useCallback(
    (wanted: AuthStatus): Promise<void> =>
      renderedStatus.current === wanted
        ? Promise.resolve()
        : new Promise((resolve) => statusWaiters.current.add({ wanted, resolve })),
    [],
  );

  const login = useCallback(
    async (payload: LoginPayload): Promise<User> => {
      const loggedIn = await loginRequest(payload);
      // Whatever became of the session before it: this answer opens one.
      dropCurrentRead(queryClient);
      queryClient.setQueryData(AUTH_ME_QUERY_KEY, loggedIn);
      otherTabs.current?.tell();
      await untilRendered("authenticated");
      return loggedIn;
    },
    [queryClient, untilRendered],
  );

  // No cache write on purpose: registering does not open a session.
  const register = registerRequest;

  // On failure as well: the session is forgotten locally either way, keeping
  // the cache would only show stale data to the next user of this browser, and
  // the caller still sends the user to the sign-in form. Here and not in the
  // mutation's `onSettled`, which does not run if another account came
  // meanwhile: the answer cleared its cookies all the same.
  const logout = useCallback(async (): Promise<void> => {
    try {
      await logoutAsync();
    } finally {
      forgetSession(queryClient);
      otherTabs.current?.tell();
      await untilRendered("anonymous");
    }
  }, [logoutAsync, queryClient, untilRendered]);

  const confirmEmail = useCallback(
    (payload: EmailVerifyPayload): Promise<void> => confirmEmailAsync(payload),
    [confirmEmailAsync],
  );

  const forgotPassword = useCallback(
    (payload: ForgotPasswordPayload): Promise<void> => forgotPasswordAsync(payload),
    [forgotPasswordAsync],
  );

  const resendVerification = useCallback(
    (payload: EmailResendPayload): Promise<void> => resendVerificationAsync(payload),
    [resendVerificationAsync],
  );

  const resetPassword = resetPasswordRequest;

  const reload = useCallback(async (): Promise<void> => {
    await refetch();
  }, [refetch]);

  const value = useMemo<AuthContextValue>(
    () => ({
      user: user ?? null,
      status,
      login,
      register,
      logout,
      reload,
      confirmEmail,
      resendVerification,
      forgotPassword,
      resetPassword,
    }),
    [user, status, login, register, logout, reload, confirmEmail, resendVerification, forgotPassword, resetPassword],
  );

  return <AuthContext value={value}>{children}</AuthContext>;
}
