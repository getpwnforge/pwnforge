import { CheckIcon, CopyIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

import { Button } from "@/components/ui/button";

/** Copies a text that is no secret: a flag has `FlagValue`. */
export function CopyButton({
  value,
  label,
}: Readonly<{
  value: string;
  /** What it copies, for a button with its icon alone. */
  label?: string;
}>) {
  const { t } = useTranslation(["challenges", "common"]);
  const [copied, setCopied] = useState<string | null>(null);
  const done = copied === value;
  const text = t(done ? "challenges:detail.copied" : "common:actions.copy");

  const copy = async () => {
    try {
      // Absent when the page is served over plain HTTP.
      await navigator.clipboard.writeText(value);
      setCopied(value);
    } catch {
      toast.error(t("challenges:detail.copyFailed"));
    }
  };

  return (
    <Button
      type="button"
      variant="ghost"
      size={label ? "icon-xs" : "sm"}
      aria-label={label}
      onClick={() => void copy()}
    >
      {done ? <CheckIcon aria-hidden /> : <CopyIcon aria-hidden />}
      {label ? null : text}
    </Button>
  );
}
