import { zodResolver } from "@hookform/resolvers/zod";
import { useEffect, useRef, type RefObject } from "react";
import { FormProvider, useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";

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
import { challengeFieldErrors } from "@/lib/challenge-form-errors";
import { challengeSchema, type ChallengeValues, type DirtyFields } from "@/lib/schemas/challenge";

/** What the form hands over with its values. */
export type Submission = Readonly<{
  values: ChallengeValues;
  dirty: DirtyFields;
  close: () => void;
  /** Puts an API error under the fields it is about. */
  onError: (error: Error) => void;
}>;

type Props = Readonly<{
  title: string;
  subtitle: string;
  submitLabel: string;
  initial: ChallengeValues;
  open: boolean;
  onClose: () => void;
  isPending: boolean;
  error: Error | null;
  onSubmit: (submission: Submission) => void;
  /** Without a DialogTrigger, Radix gives focus back to nothing: this element gets it on close. */
  returnFocusTo?: RefObject<HTMLElement | null>;
}>;

/** The form of a challenge in a dialog, to create one as to edit one. */
export function ChallengeFormDialog(props: Props) {
  const { title, subtitle, submitLabel, initial, open, onClose, isPending, error, onSubmit, returnFocusTo } = props;
  const { t } = useTranslation(["common"]);
  // `values` follows the challenge; what is typed and not sent survives a refresh from elsewhere.
  const form = useForm<ChallengeValues>({
    resolver: zodResolver(challengeSchema),
    values: initial,
    resetOptions: { keepDirtyValues: true },
  });
  const { isDirty, dirtyFields } = form.formState;

  // After a save, `close` runs from a render older than the answer: read the values of now.
  const latest = useRef(initial);
  useEffect(() => {
    latest.current = initial;
  });

  // Closing forgets everything: the next opening starts afresh.
  const close = () => {
    form.reset(latest.current);
    onClose();
  };

  const submit = (values: ChallengeValues) =>
    onSubmit({
      values,
      dirty: dirtyFields,
      close,
      onError: (failure) =>
        challengeFieldErrors(failure).forEach(({ field, message }, index) =>
          form.setError(field, { message }, { shouldFocus: index === 0 }),
        ),
    });

  // An error already shown under its field is not repeated above the form.
  const unplaced = error && challengeFieldErrors(error).length === 0 ? error : null;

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
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{subtitle}</DialogDescription>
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
              <Button type="submit" disabled={isPending}>
                {submitLabel}
              </Button>
            </DialogFooter>
          </form>
        </FormProvider>
      </DialogContent>
    </Dialog>
  );
}
