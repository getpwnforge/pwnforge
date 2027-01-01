// src/lib/transfer.ts
import { ApiError } from "@/lib/api-error";
import { onSessionEnd } from "@/lib/session-end";

/** How long a file may go without a byte moving. */
export const STALL_MS = 60_000;

/**
 * How long the answer may take once the last byte has left: the server then
 * stores the file. Over the 90 seconds nginx waits for it
 * (`proxy_read_timeout` of the attachments), so that nginx speaks first.
 */
export const ANSWER_MS = 120_000;

/** What a request that carries a file is given. */
export type Wire = Readonly<{
  signal: AbortSignal;
  /** The bytes moved so far. Back to fewer when the session is renewed and the file sent again. */
  onProgress: (bytes: number) => void;
}>;

type Options = Readonly<{
  /** The bytes to send. Not for a download, which is over with its last byte. */
  size?: number;
  /** Gives the transfer up, which then fails as `network`. */
  signal?: AbortSignal;
  onProgress?: (bytes: number) => void;
}>;

/**
 * Runs a transfer, and cuts it once nothing moves any more: it fails as
 * `transfer_stalled`. There is no limit on the whole, a large file on a slow
 * line takes many minutes. It does not outlive the session either.
 */
export function withStallLimit<T>(
  send: (wire: Wire) => Promise<T>,
  { size = Infinity, signal, onProgress }: Options = {},
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const wire = new AbortController();
    let moved = 0;
    let over = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const finish = () => {
      over = true;
      clearTimeout(timer);
      signal?.removeEventListener("abort", giveUp);
      stayIn();
    };
    const cut = (code: "network" | "transfer_stalled") => {
      finish();
      reject(new ApiError(code, null));
      wire.abort();
    };
    const giveUp = () => cut("network");
    const watch = () => {
      clearTimeout(timer);
      timer = setTimeout(() => cut("transfer_stalled"), moved >= size ? ANSWER_MS : STALL_MS);
    };

    const stayIn = onSessionEnd(giveUp);
    if (signal?.aborted) return giveUp();
    signal?.addEventListener("abort", giveUp);
    watch();
    send({
      signal: wire.signal,
      onProgress: (bytes) => {
        // The browser may say the same number again: that is no progress.
        if (over || bytes === moved) return;
        moved = bytes;
        watch();
        onProgress?.(bytes);
      },
    })
      .then(resolve, reject)
      .finally(finish);
  });
}
