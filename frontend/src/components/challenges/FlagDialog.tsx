import { useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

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
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { useSetFlag, useSolveChallenge } from "@/hooks/useFlags";
import type { ChallengeTarget } from "@/lib/challenge-cache";

type Props = Readonly<{
  target: ChallengeTarget;
  /** `solve` takes a flag or none; `correct` replaces the one of a solved challenge. */
  mode: "solve" | "correct";
  open: boolean;
  onClose: () => void;
}>;

/** Asks for a flag. It stays in the state of this dialog, and goes when it closes. */
export function FlagDialog({ target, mode, open, onClose }: Props) {
  const { t } = useTranslation(["challenges", "common"]);
  const [flag, setFlag] = useState("");
  const solve = useSolveChallenge();
  const correct = useSetFlag();
  const { send, isPending, error, reset } = mode === "solve" ? solve : correct;
  const inputId = useId();
  // Without a DialogTrigger, Radix gives focus back to nothing.
  const opener = useRef<Element | null>(null);

  const close = () => {
    setFlag("");
    reset();
    onClose();
  };

  const submit = () => {
    // Solving without a flag is fine. Correcting with a blank one is refused by the hook.
    const value = mode === "solve" ? flag || null : flag;
    send({ ...target, flag: value }).then(
      () => {
        close();
        toast.success(t(`challenges:flag.${mode}.done`));
      },
      () => undefined, // `error` says why.
    );
  };

  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) close(); }}>
      <DialogContent
        onInteractOutside={(event) => { if (flag) event.preventDefault(); }}
        onOpenAutoFocus={() => { opener.current = document.activeElement; }}
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          if (opener.current instanceof HTMLElement) opener.current.focus();
        }}
      >
        <DialogHeader>
          <DialogTitle>{t(`challenges:flag.${mode}.title`)}</DialogTitle>
          <DialogDescription>{t(`challenges:flag.${mode}.text`)}</DialogDescription>
        </DialogHeader>
        <form
          noValidate
          className="flex flex-col gap-4"
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          {error ? <FormError error={error} /> : null}
          <Field>
            <FieldLabel htmlFor={inputId}>{t(`challenges:flag.${mode}.label`)}</FieldLabel>
            <Input
              id={inputId}
              // The browser must not keep it.
              autoComplete="off"
              autoCapitalize="off"
              spellCheck={false}
              className="font-mono"
              value={flag}
              onChange={(event) => setFlag(event.target.value)}
            />
          </Field>
          <DialogFooter>
            <DialogClose asChild>
              <Button type="button" variant="ghost">
                {t("common:actions.cancel")}
              </Button>
            </DialogClose>
            <Button type="submit" disabled={isPending}>
              {t(`challenges:flag.${mode}.submit`)}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
