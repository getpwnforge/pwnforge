// src/hooks/useMutation.ts
import {
  // eslint-disable-next-line no-restricted-imports -- the one place that wraps it
  useMutation as useQueryMutation,
  type DefaultError,
  type MutationFunctionContext,
  type UseMutationOptions,
  type UseMutationResult,
} from "@tanstack/react-query";

import { sameSession } from "@/lib/session-end";

/** For each call, whether the session it was made in goes on. React Query gives every callback of a call one object. */
const calls = new WeakMap<MutationFunctionContext, () => boolean>();
const goesOn = (call: MutationFunctionContext) => calls.get(call)?.() ?? false;

/**
 * React Query's `useMutation`, whose `onSuccess`, `onError` and `onSettled` do
 * not run once the session the call was made in is over: they change the query
 * cache, which by then is empty, or the next account's. `mutateAsync` still
 * answers. Import this one: the lint refuses the other.
 *
 * The cache of the mutations keeps what each was called with for minutes. A
 * password or a code goes through `useSecretCall` instead.
 */
export function useMutation<TData = unknown, TError = DefaultError, TVariables = void, TContext = unknown>({
  onMutate,
  onSuccess,
  onError,
  onSettled,
  ...options
}: UseMutationOptions<TData, TError, TVariables, TContext>): UseMutationResult<TData, TError, TVariables, TContext> {
  return useQueryMutation<TData, TError, TVariables, TContext>({
    ...options,
    onMutate: (variables, call) => {
      calls.set(call, sameSession());
      return onMutate?.(variables, call) as TContext;
    },
    onSuccess: (data, variables, context, call) =>
      goesOn(call) ? onSuccess?.(data, variables, context, call) : undefined,
    onError: (error, variables, context, call) =>
      goesOn(call) ? onError?.(error, variables, context, call) : undefined,
    onSettled: (data, error, variables, context, call) =>
      goesOn(call) ? onSettled?.(data, error, variables, context, call) : undefined,
  });
}
