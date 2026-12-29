// src/lib/refresh-pause.ts

/**
 * What the tabs of this origin tell each other about refreshing the session:
 * until when the server asked everyone to wait, and when one of them last
 * succeeded. Timestamps only, nothing about the session itself.
 *
 * Kept in memory as well: storage can be blocked, and one tab then still
 * waits on its own.
 */

const PAUSED_UNTIL_KEY = "pwnforge-refresh-paused-until";
const REFRESHED_AT_KEY = "pwnforge-refreshed-at";

/** When a refusal carries no delay: a proxy's own 429 has none. */
const DEFAULT_PAUSE_SECS = 30;
const MIN_PAUSE_SECS = 5;
/** The server's longest window. A longer value is not one of ours. */
const MAX_PAUSE_SECS = 15 * 60;

const memory = new Map<string, number>();

function read(key: string): number {
  let stored = 0;
  try {
    stored = Number(localStorage.getItem(key)) || 0;
  } catch {
    // Blocked storage: this tab's own value is all there is.
  }
  return Math.max(stored, memory.get(key) ?? 0);
}

function write(key: string, value: number): void {
  memory.set(key, value);
  try {
    localStorage.setItem(key, String(value));
  } catch {
    // As above.
  }
}

/** Milliseconds left to wait before asking the server again, 0 when free. */
export function pauseLeftMs(): number {
  const left = read(PAUSED_UNTIL_KEY) - Date.now();
  // A value further away was written before the clock was set back.
  return left > MAX_PAUSE_SECS * 1000 ? 0 : Math.max(left, 0);
}

/** Holds every tab back for the delay the server gave. */
export function pauseRefresh(retryAfterSecs: number | null): void {
  const secs = Math.min(Math.max(retryAfterSecs ?? DEFAULT_PAUSE_SECS, MIN_PAUSE_SECS), MAX_PAUSE_SECS);
  write(PAUSED_UNTIL_KEY, Date.now() + secs * 1000);
}

export function noteRefreshed(): void {
  write(REFRESHED_AT_KEY, Date.now());
}

/** Whether some tab refreshed the shared cookies after `moment`. */
export function refreshedSince(moment: number): boolean {
  const at = read(REFRESHED_AT_KEY);
  return at > moment && at <= Date.now();
}

/** Forgets what this tab remembers. For the tests, which share one module. */
export function resetRefreshPause(): void {
  memory.clear();
  try {
    localStorage.removeItem(PAUSED_UNTIL_KEY);
    localStorage.removeItem(REFRESHED_AT_KEY);
  } catch {
    // As above.
  }
}
