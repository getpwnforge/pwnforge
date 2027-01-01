// src/lib/search-gate.ts
import { ApiError } from "@/lib/api-error";

/** Where a text is typed. Each place has its own last search. */
export type SearchOrigin = "list" | "palette";

/** A search that was never sent: a later one from the same place took its turn. */
export class SearchDropped extends Error {
  override name = "SearchDropped";
}

interface Waiting {
  start: () => void;
  drop: () => void;
}

/**
 * The turns of the searches with a text, which the API counts: 60 a minute for
 * an account and two at once, in all its tabs.
 *
 * - One at a time in the tab, and `spacingMs` between two.
 * - For each origin, only the last one waits: the others are dropped unsent.
 *   An origin does not take the turn of another one.
 * - Once sent, a search runs to its end. The server goes on with the query
 *   when a browser hangs up, so cutting it would free nothing and hide that
 *   its place is still taken. The caller stops waiting at once all the same.
 * - After `timeoutMs`, a search fails and leaves its turn.
 */
export function createSearchGate({ spacingMs = 1_100, timeoutMs = 10_000 } = {}) {
  // In the order of the turns: an origin that searches again keeps its place.
  const waiting = new Map<SearchOrigin, Waiting>();
  let sent: Waiting | null = null;
  let lastSent = -Infinity;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function next() {
    clearTimeout(timer);
    const [first] = waiting;
    if (sent || !first) return;
    const delay = lastSent + spacingMs - performance.now();
    if (delay > 0) {
      timer = setTimeout(next, delay);
      return;
    }
    const [origin, search] = first;
    waiting.delete(origin);
    sent = search;
    lastSent = performance.now();
    search.start();
  }

  function run<T>(
    origin: SearchOrigin,
    send: (signal: AbortSignal) => Promise<T>,
    signal?: AbortSignal,
  ): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const drop = () => reject(new SearchDropped());
      if (signal?.aborted) return drop();

      const leave = () => {
        if (sent !== search) return;
        sent = null;
        next();
      };
      const search: Waiting = {
        drop,
        start: () => {
          const wire = new AbortController();
          const limit = setTimeout(() => {
            wire.abort();
            reject(new ApiError("network", null));
            leave();
          }, timeoutMs);
          // `async`, for an error thrown before there is a promise to leave the turn too.
          const answer = async () => send(wire.signal);
          void answer()
            .then(resolve, reject)
            .finally(() => {
              clearTimeout(limit);
              leave();
            });
        },
      };
      signal?.addEventListener(
        "abort",
        () => {
          if (waiting.get(origin) === search) waiting.delete(origin);
          drop();
        },
        { once: true },
      );

      waiting.get(origin)?.drop();
      waiting.set(origin, search);
      next();
    });
  }

  /** Forgets every search, for the next test to start afresh. */
  function reset() {
    clearTimeout(timer);
    for (const { drop } of waiting.values()) drop();
    waiting.clear();
    sent = null;
    lastSent = -Infinity;
  }

  return { run, reset };
}

/** The turns of this tab. `useChallenges` takes them: nothing else has to. */
export const searchGate = createSearchGate();
