import { useTranslation } from "react-i18next";
import { toast } from "sonner";

import { ChallengeStatusBadge } from "@/components/challenges/ChallengeStatusBadge";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { useSetChallengeStatus } from "@/hooks/useOptimisticChallenge";
import { apiErrorKey } from "@/lib/api-error";
import type { ChallengeStatus, OpenStatus } from "@/lib/api/types";
import type { ChallengeTarget } from "@/lib/challenge-cache";

/** Solving is an action of its own, with its flag. */
const OPEN_STATUSES = ["todo", "in_progress", "blocked"] as const satisfies readonly OpenStatus[];

type Props = Readonly<{ target: ChallengeTarget; status: ChallengeStatus; canSet: boolean }>;

export function StatusSelect({ target, status, canSet }: Props) {
  const { t } = useTranslation(["challenges", "errors"]);
  const setStatus = useSetChallengeStatus();
  if (!canSet) return <ChallengeStatusBadge status={status} />;

  const change = (value: string) => {
    const next = OPEN_STATUSES.find((known) => known === value);
    if (!next || next === status) return;
    setStatus.mutate({ ...target, status: next }, { onError: (error) => toast.error(t(apiErrorKey(error))) });
  };

  return (
    <Select value={status} onValueChange={change}>
      <SelectTrigger size="sm" className="w-full" aria-label={t("challenges:detail.sidebar.status")}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {OPEN_STATUSES.map((value) => (
          <SelectItem key={value} value={value}>
            {t(`challenges:status.${value}`)}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
