// src/lib/session-channel.ts

/** Shared by every tab of this origin. */
const CHANNEL = "pwnforge-session";

/** All that is ever said: that someone signed in or out, not who nor which. */
const CHANGED = "changed";

export type SessionChannel = Readonly<{
  /** Tells the other tabs, not this one. */
  tell: () => void;
  leave: () => void;
}>;

/**
 * Tells the other tabs of a login or a logout here, and runs `onChanged` for
 * theirs. What is heard is never read: it only says when to ask the server.
 *
 * A browser without BroadcastChannel, or one that refuses it, tells nothing:
 * each tab then finds out at its next `/auth/me`.
 */
export function joinSessionChannel(onChanged: () => void): SessionChannel {
  try {
    const channel = new BroadcastChannel(CHANNEL);
    channel.onmessage = () => onChanged();
    return {
      tell: () => {
        try {
          channel.postMessage(CHANGED);
        } catch {
          // The login or the logout itself went well.
        }
      },
      leave: () => channel.close(),
    };
  } catch {
    return { tell: () => undefined, leave: () => undefined };
  }
}
