import { RotateCcwIcon } from "lucide-react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useLocation } from "react-router";

import { ErrorBoundary } from "@/components/common/ErrorBoundary";
import { Button } from "@/components/ui/button";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyTitle } from "@/components/ui/empty";

/**
 * Around the page alone: an error in it leaves the sidebar in place, and going
 * to another page, or to the same one with other filters, clears it.
 */
export function PageBoundary({ children }: Readonly<{ children: ReactNode }>) {
  const { key } = useLocation();
  return (
    <ErrorBoundary resetKey={key} fallback={(retry) => <PageFailed onRetry={retry} />}>
      {children}
    </ErrorBoundary>
  );
}

function PageFailed({ onRetry }: Readonly<{ onRetry: () => void }>) {
  const { t } = useTranslation("common");
  return (
    <Empty role="alert" className="h-full">
      <EmptyHeader>
        <EmptyTitle>{t("pageFailed.title")}</EmptyTitle>
        <EmptyDescription>{t("pageFailed.description")}</EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <Button variant="primary" onClick={onRetry}>
          <RotateCcwIcon aria-hidden />
          {t("pageFailed.retry")}
        </Button>
      </EmptyContent>
    </Empty>
  );
}
