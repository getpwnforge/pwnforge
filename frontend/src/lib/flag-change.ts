// src/lib/flag-change.ts
import type { ChallengeTarget } from "@/lib/challenge-cache";

const listeners = new Set<(changed: ChallengeTarget) => void>();

/** Runs `listener` when the flag of this challenge is replaced, erased or taken away from this tab. */
export function onFlagChange({ slug, challenge }: ChallengeTarget, listener: () => void): () => void {
  const heard = (changed: ChallengeTarget) => {
    if (changed.slug === slug && changed.challenge === challenge) listener();
  };
  listeners.add(heard);
  return () => void listeners.delete(heard);
}

/** For the writes that change a flag, once the server has accepted them. */
export function flagChanged(target: ChallengeTarget): void {
  for (const heard of [...listeners]) heard(target);
}
