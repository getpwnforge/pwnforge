import { TriangleAlertIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

import { Button } from "@/components/ui/button";
import { splitInvisible } from "@/lib/invisible-characters";

type Props = Readonly<{
  /** From `useFlagReveal`. */
  value: string;
  onHide: () => void;
}>;

/**
 * A revealed flag, to read, select and copy. Whoever typed it may have put in
 * characters that show nothing or turn the text around: each one is named where
 * it is. The name is drawn by the style, so that a selection takes the flag and
 * not the name; the button copies the exact value.
 */
export function FlagValue({ value, onHide }: Props) {
  const { t } = useTranslation(["challenges", "common"]);
  const parts = useMemo(() => splitInvisible(value), [value]);
  const invisible = parts.filter(({ code }) => code !== null).length;
  const [copied, setCopied] = useState<string | null>(null);

  const copy = async () => {
    try {
      // Absent when the page is served over plain HTTP.
      await navigator.clipboard.writeText(value);
      setCopied(value);
    } catch {
      toast.error(t("challenges:flag.copyFailed"));
    }
  };

  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-start gap-2">
        <code
          dir="ltr"
          className="min-w-0 flex-1 rounded-md border border-border bg-surface px-3 py-2 font-mono text-sm wrap-anywhere whitespace-pre-wrap text-text select-text [unicode-bidi:isolate]"
        >
          {parts.map(({ text, code }, index) =>
            code === null ? (
              text
            ) : (
              // A box of its own: the direction it sets ends with it.
              <span
                key={index}
                data-code={code}
                className="mx-0.5 inline-block rounded-sm border border-warning px-1 text-xs text-warning-text before:content-[attr(data-code)]"
              >
                {text}
              </span>
            ),
          )}
        </code>
        <Button type="button" variant="secondary" onClick={() => void copy()}>
          {t(copied === value ? "challenges:flag.copied" : "common:actions.copy")}
        </Button>
        <Button type="button" variant="ghost" onClick={onHide}>
          {t("common:actions.hide")}
        </Button>
      </div>
      {invisible > 0 && (
        <p role="note" className="flex items-center gap-2 text-xs text-warning-text">
          <TriangleAlertIcon aria-hidden className="size-4 shrink-0" />
          {t("challenges:flag.invisible", { count: invisible })}
        </p>
      )}
    </div>
  );
}
