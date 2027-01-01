// src/lib/session-end.ts

const cleanups = new Set<() => void>();
let session = 0;

/**
 * Runs `cleanup` when the session ends: signed out, refused by the server, or
 * replaced by that of another account, signed in from another tab.
 * For what an account leaves outside the query cache, which the next one to
 * sign in from this tab must not find. Returns what takes it back.
 */
export function onSessionEnd(cleanup: () => void): () => void {
  cleanups.add(cleanup);
  return () => void cleanups.delete(cleanup);
}

/** Tells, once a call has answered, whether the session it left in is still there. */
export function sameSession(): () => boolean {
  const started = session;
  return () => session === started;
}

/** For `AuthProvider` alone. One cleanup that fails does not keep the others from running. */
export function runSessionEnd(): void {
  session += 1;
  for (const cleanup of [...cleanups]) {
    try {
      cleanup();
    } catch (error) {
      reportError(error);
    }
  }
}
