import { EyeIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

import { FlagDialog } from "@/components/challenges/FlagDialog";
import { FlagValue } from "@/components/challenges/FlagValue";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { FormError } from "@/components/common/FormError";
import { Button } from "@/components/ui/button";
import { useFlagReveal } from "@/hooks/useFlagReveal";
import { useSetFlag } from "@/hooks/useFlags";
import { apiErrorKey } from "@/lib/api-error";
import type { Verdict } from "@/lib/challenge-rights";

type Props = Readonly<{
  slug: string;
  challenge: string;
  hasFlag: boolean;
  /** Whether this person may add, correct and erase it. */
  setFlag: Verdict;
}>;

/** The flag of a solved challenge, for whoever may read it. Never revealed without a click. */
export function FlagCard({ slug, challenge, hasFlag, setFlag }: Props) {
  const { t } = useTranslation(["challenges", "errors"]);
  const { flag, isPending, error, reveal, hide } = useFlagReveal(slug, challenge);
  const erase = useSetFlag();
  const [correcting, setCorrecting] = useState(false);
  const target = { slug, challenge };

  const eraseFlag = () =>
    void erase.send({ ...target, flag: null }).then(
      () => toast.success(t("challenges:flag.erase.done")),
      (failure: unknown) => toast.error(t(apiErrorKey(failure))),
    );

  return (
    <section aria-labelledby="challenge-flag-title" className="rounded-lg border border-border bg-bg-elev p-4">
      <div className="flex flex-wrap items-center gap-2">
        <h2 id="challenge-flag-title" className="flex-1 text-sm font-semibold text-text">
          {t("challenges:flag.title")}
        </h2>
        {setFlag.allowed ? (
          <Button variant="ghost" size="sm" onClick={() => setCorrecting(true)}>
            {t(hasFlag ? "challenges:flag.correct.open" : "challenges:flag.add")}
          </Button>
        ) : null}
        {setFlag.allowed && hasFlag ? (
          <ConfirmDialog
            trigger={
              <Button variant="ghost" size="sm" disabled={erase.isPending}>
                {t("challenges:flag.erase.open")}
              </Button>
            }
            title={t("challenges:flag.erase.title")}
            description={t("challenges:flag.erase.text")}
            confirmLabel={t("challenges:flag.erase.open")}
            danger
            onConfirm={eraseFlag}
          />
        ) : null}
      </div>

      <div className="mt-3 flex flex-col gap-3">
        {error ? <FormError error={error} /> : null}
        {flag === null ? null : <FlagValue value={flag} onHide={hide} />}
        {flag === null && hasFlag ? (
          <div className="flex flex-wrap items-center gap-3">
            <Button variant="secondary" size="sm" disabled={isPending} onClick={() => void reveal()}>
              <EyeIcon aria-hidden />
              {t("challenges:flag.reveal")}
            </Button>
            <span className="text-xs text-text-muted">{t("challenges:flag.traced")}</span>
          </div>
        ) : null}
        {hasFlag ? null : <p className="text-sm text-text-muted">{t("challenges:flag.none")}</p>}
      </div>

      <FlagDialog target={target} mode="correct" open={correcting} onClose={() => setCorrecting(false)} />
    </section>
  );
}
