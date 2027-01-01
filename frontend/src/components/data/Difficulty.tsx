import { useTranslation } from "react-i18next";

import type { ChallengeDifficulty } from "@/lib/api/types";

const BARS = [1, 2, 3, 4] as const;

const FILLED: Record<ChallengeDifficulty, number> = { easy: 1, medium: 2, hard: 3, insane: 4 };

const COLORS: Record<ChallengeDifficulty, string> = {
  easy: "bg-diff-easy",
  medium: "bg-diff-medium",
  hard: "bg-diff-hard",
  insane: "bg-diff-insane",
};

/** Four bars, all empty when nobody said how hard the challenge is. */
export function Difficulty({ level }: Readonly<{ level: ChallengeDifficulty | null | undefined }>) {
  const { t } = useTranslation("challenges");
  const label = t(`difficulty.${level ?? "none"}`);
  const filled = level ? FILLED[level] : 0;

  return (
    <div role="img" aria-label={label} title={label} className="flex items-center gap-1">
      {BARS.map((bar) => (
        <div key={bar} className={`h-3 w-2 rounded-xs ${level && bar <= filled ? COLORS[level] : "bg-surface-2"}`} />
      ))}
    </div>
  );
}
