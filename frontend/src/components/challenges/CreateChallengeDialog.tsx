import type { RefObject } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";

import { ChallengeFormDialog } from "@/components/challenges/ChallengeFormDialog";
import { useCreateChallenge } from "@/hooks/useChallengeWrites";
import { ROUTES } from "@/lib/routes";
import { EMPTY_CHALLENGE, toCreateInput } from "@/lib/schemas/challenge";

type Props = Readonly<{
  slug: string;
  open: boolean;
  onClose: () => void;
  returnFocusTo?: RefObject<HTMLElement | null>;
}>;

export function CreateChallengeDialog({ slug, open, onClose, returnFocusTo }: Props) {
  const { t } = useTranslation(["challenges"]);
  const navigate = useNavigate();
  const create = useCreateChallenge();

  return (
    <ChallengeFormDialog
      title={t("challenges:form.createTitle")}
      subtitle={t("challenges:form.createSubtitle")}
      submitLabel={t("challenges:form.create")}
      initial={EMPTY_CHALLENGE}
      open={open}
      onClose={() => {
        create.reset();
        onClose();
      }}
      isPending={create.isPending}
      error={create.error}
      returnFocusTo={returnFocusTo}
      onSubmit={({ values, onError }) =>
        create.mutate(
          { slug, body: toCreateInput(values) },
          {
            // Takes the place of the form in the history: going back must not open it again.
            onSuccess: (challenge) => void navigate(ROUTES.challenge(slug, challenge.slug), { replace: true }),
            onError,
          },
        )
      }
    />
  );
}
