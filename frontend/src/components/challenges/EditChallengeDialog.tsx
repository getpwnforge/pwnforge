import type { RefObject } from "react";
import { useTranslation } from "react-i18next";

import { ChallengeFormDialog } from "@/components/challenges/ChallengeFormDialog";
import { useUpdateChallenge } from "@/hooks/useChallengeWrites";
import type { ChallengeResponse } from "@/lib/api/types";
import { toChallengePatch, valuesOf } from "@/lib/schemas/challenge";

type Props = Readonly<{
  slug: string;
  challenge: ChallengeResponse;
  open: boolean;
  onClose: () => void;
  returnFocusTo?: RefObject<HTMLElement | null>;
}>;

/** Sends only what changed: someone else may be editing another field. */
export function EditChallengeDialog({ slug, challenge, open, onClose, returnFocusTo }: Props) {
  const { t } = useTranslation(["challenges", "common"]);
  const update = useUpdateChallenge();

  return (
    <ChallengeFormDialog
      title={t("challenges:form.editTitle")}
      subtitle={t("challenges:form.editSubtitle")}
      submitLabel={t("common:actions.save")}
      initial={valuesOf(challenge)}
      open={open}
      onClose={() => {
        update.reset();
        onClose();
      }}
      isPending={update.isPending}
      error={update.error}
      returnFocusTo={returnFocusTo}
      onSubmit={({ values, dirty, close, onError }) => {
        const patch = toChallengePatch(values, dirty);
        if (Object.keys(patch).length === 0) close();
        else update.mutate({ slug, challenge: challenge.slug, patch }, { onSuccess: close, onError });
      }}
    />
  );
}
