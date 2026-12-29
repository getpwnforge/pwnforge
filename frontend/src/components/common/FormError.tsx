// src/components/common/FormError.tsx
import { useTranslation } from "react-i18next";
import type { ReactNode } from "react";
import { AlertCircle } from "lucide-react";
import { apiErrorKey, isApiError } from "@/lib/api-error";

/**
 * Renders a failed submission above the form.
 *
 * The message always comes from the backend's error code translated locally —
 * the API never returns a sentence to display, and the codes it does return are
 * deliberately vague on the auth routes (anti-enumeration).
 *
 * `messages` words a code for the form at hand, by its translation key, when
 * the shared sentence does not say what to do next there.
 */
export function FormError({
  error,
  action,
  messages,
}: Readonly<{
  error: unknown;
  action?: ReactNode;
  messages?: Partial<Record<string, string>>;
}>) {
  const { t } = useTranslation();

  if (!error) return null;
  const own = isApiError(error) ? messages?.[error.code] : undefined;

  return (
    <div
      role="alert"
      className="flex items-start gap-2 rounded-md border border-danger-soft bg-danger-soft px-3 py-2 text-sm text-danger-text"
    >
      <AlertCircle className="mt-px size-4 shrink-0" />
      <span>
        {t(own ?? apiErrorKey(error))}
        {action ? <span className="ml-1">{action}</span> : null}
      </span>
    </div>
  );
}
