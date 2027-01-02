import { zodResolver } from "@hookform/resolvers/zod";
import type { RefObject } from "react";
import { FormProvider, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";

import { ChallengeFields } from "@/components/challenges/ChallengeFields";
import { FormError } from "@/components/common/FormError";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useCreateChallenge } from "@/hooks/useChallengeWrites";
import { challengeFieldErrors } from "@/lib/challenge-form-errors";
import { ROUTES } from "@/lib/routes";
import { challengeSchema, EMPTY_CHALLENGE, toCreateInput, type ChallengeValues } from "@/lib/schemas/challenge";

type Props = Readonly<{
  slug: string;
  open: boolean;
  onClose: () => void;
  /** Without a DialogTrigger, Radix gives focus back to nothing: this element gets it on close. */
  returnFocusTo?: RefObject<HTMLElement | null>;
}>;

export function CreateChallengeDialog({ slug, open, onClose, returnFocusTo }: Props) {
  const { t } = useTranslation(["challenges", "common"]);
  const navigate = useNavigate();
  const create = useCreateChallenge();
  const form = useForm<ChallengeValues>({
    resolver: zodResolver(challengeSchema),
    defaultValues: EMPTY_CHALLENGE,
  });
  const { isDirty } = form.formState;

  // Closing forgets everything: the next opening starts from an empty form.
  const close = () => {
    form.reset(EMPTY_CHALLENGE);
    create.reset();
    onClose();
  };

  const submit = (values: ChallengeValues) =>
    create.mutate(
      { slug, body: toCreateInput(values) },
      {
        // Takes the place of the form in the history: going back must not open it again.
        onSuccess: (challenge) => void navigate(ROUTES.challenge(slug, challenge.slug), { replace: true }),
        onError: (error) => {
          challengeFieldErrors(error).forEach(({ field, message }, index) =>
            form.setError(field, { message }, { shouldFocus: index === 0 }),
          );
        },
      },
    );

  // An error already shown under its field is not repeated above the form.
  const unplaced = create.error && challengeFieldErrors(create.error).length === 0 ? create.error : null;

  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) close(); }}>
      <DialogContent
        className="flex max-h-[90vh] flex-col gap-0 p-0 sm:max-w-2xl"
        // A click beside the form must not lose what was typed.
        onInteractOutside={(event) => { if (isDirty) event.preventDefault(); }}
        onCloseAutoFocus={(event) => {
          if (!returnFocusTo?.current) return;
          event.preventDefault();
          returnFocusTo.current.focus();
        }}
      >
        <DialogHeader className="border-b border-border px-6 pt-6 pb-4">
          <DialogTitle>{t("challenges:form.createTitle")}</DialogTitle>
          <DialogDescription>{t("challenges:form.createSubtitle")}</DialogDescription>
        </DialogHeader>

        <FormProvider {...form}>
          <form
            noValidate
            className="flex min-h-0 flex-1 flex-col"
            onSubmit={(event) => void form.handleSubmit(submit)(event)}
          >
            {/* Only the fields scroll: the buttons stay in sight on a small screen. */}
            <div className="flex flex-col gap-4 overflow-y-auto px-6 py-5">
              {unplaced ? <FormError error={unplaced} /> : null}
              <ChallengeFields />
            </div>

            <DialogFooter className="m-0 border-t border-border bg-transparent px-6 py-4">
              <DialogClose asChild>
                <Button type="button" variant="ghost">
                  {t("common:actions.cancel")}
                </Button>
              </DialogClose>
              <Button type="submit" disabled={create.isPending}>
                {t("challenges:form.create")}
              </Button>
            </DialogFooter>
          </form>
        </FormProvider>
      </DialogContent>
    </Dialog>
  );
}
