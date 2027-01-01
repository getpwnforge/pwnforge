import { useTranslation } from "react-i18next";

import { StatusBadge } from "@/components/ui/status-badge";
import type { StatusVariant } from "@/components/ui/status-badge-variants";
import type { ChallengeStatus } from "@/lib/api/types";

const VARIANT: Record<ChallengeStatus, StatusVariant> = {
  todo: "default",
  in_progress: "info",
  solved: "success",
  blocked: "danger",
};

export function ChallengeStatusBadge({ status }: Readonly<{ status: ChallengeStatus }>) {
  const { t } = useTranslation("challenges");
  return <StatusBadge variant={VARIANT[status]}>{t(`status.${status}`)}</StatusBadge>;
}
