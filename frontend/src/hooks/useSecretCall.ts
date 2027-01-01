// src/hooks/useSecretCall.ts
import { useCallback, useRef, useState } from "react";

import { toApiError, withoutCause, type ApiError } from "@/lib/api-error";

/** A call that carries a password, a code or a flag. */
export type SecretCall<V, T> = Readonly<{
  /** Rejects with an `ApiError`, which `error` has too. */
  send: (vars: V) => Promise<T>;
  isPending: boolean;
  error: ApiError | null;
  /** Forgets the error, and a call under way: its answer changes nothing here. */
  reset: () => void;
}>;

const IDLE: Pick<SecretCall<never, never>, "isPending" | "error"> = { isPending: false, error: null };

/**
 * Not `useMutation`, which keeps what it was called with, in a cache and for as
 * long as the form is there. Nothing here holds the secret once the answer has
 * come, and the error does not have the request it came from.
 */
export function useSecretCall<V, T>(call: (vars: V) => Promise<T>): SecretCall<V, T> {
  const [state, setState] = useState(IDLE);
  const last = useRef(0);

  const reset = useCallback(() => {
    last.current += 1;
    setState(IDLE);
  }, []);

  const send = useCallback(
    async (vars: V) => {
      const mine = ++last.current;
      const show = (next: typeof IDLE) => {
        if (mine === last.current) setState(next);
      };
      show({ isPending: true, error: null });
      try {
        const answer = await call(vars);
        show(IDLE);
        return answer;
      } catch (raw) {
        const error = withoutCause(toApiError(raw));
        show({ isPending: false, error });
        throw error;
      }
    },
    [call],
  );

  return { ...state, send, reset };
}
