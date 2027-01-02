import { FlagIcon, PlusIcon, SearchXIcon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Link, type LinkProps } from "react-router";

import { ChallengesBoard } from "@/components/challenges/ChallengesBoard";
import { ChallengesTable } from "@/components/challenges/ChallengesTable";
import { FormError } from "@/components/common/FormError";
import { Button } from "@/components/ui/button";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Skeleton } from "@/components/ui/skeleton";
import type { useChallenges } from "@/hooks/useChallenges";
import { cn } from "@/lib/utils";

type Props = Readonly<{
  slug: string;
  view: "table" | "board";
  list: ReturnType<typeof useChallenges>;
  /** A filter or a text is set: an empty list then means "no match". */
  filtered: boolean;
  onClear: () => void;
  /** Opens the form that creates a challenge. `null` for whoever may not. */
  createLink: Pick<LinkProps, "to" | "state"> | null;
}>;

export function ChallengesResults({ slug, view, list, filtered, onClear, createLink }: Props) {
  const { t } = useTranslation(["challenges", "common"]);
  const items = list.data?.items ?? [];

  // 1. First load, or an empty list waiting for the answer to other filters.
  if (list.isPending || (list.isPlaceholderData && items.length === 0)) return <LoadingRows />;

  // 2. Nothing to show but the error.
  if (!list.data) {
    return (
      <div className="flex flex-col items-start gap-3">
        <FormError error={list.error} />
        <Button variant="secondary" size="sm" onClick={() => void list.refetch()}>
          {t("common:pageFailed.retry")}
        </Button>
      </div>
    );
  }

  // 3. No match, or no challenge at all.
  if (items.length === 0) {
    return filtered ? <NoMatch onClear={onClear} /> : <NoChallenge createLink={createLink} />;
  }

  // 4. The list, dimmed while it still shows the previous filters.
  return (
    <div
      aria-busy={list.isPlaceholderData}
      className={cn("flex flex-col gap-3 transition-opacity", list.isPlaceholderData && "opacity-60")}
    >
      {list.isError ? <FormError error={list.error} /> : null}
      {view === "board" ? (
        <ChallengesBoard slug={slug} items={items} counts={filtered ? null : list.data.counts} />
      ) : (
        <ChallengesTable slug={slug} items={items} />
      )}
      {list.hasNextPage ? (
        <Button
          variant="secondary"
          className="self-center"
          disabled={list.isFetchingNextPage || list.isPlaceholderData}
          onClick={() => void list.fetchNextPage()}
        >
          {t("challenges:list.loadMore")}
        </Button>
      ) : null}
    </div>
  );
}

function LoadingRows() {
  return (
    <div aria-busy className="flex flex-col gap-2">
      {[0, 1, 2, 3, 4, 5].map((row) => (
        <Skeleton key={row} className="h-12" />
      ))}
    </div>
  );
}

function NoMatch({ onClear }: Readonly<{ onClear: () => void }>) {
  const { t } = useTranslation(["challenges", "common"]);
  return (
    <Empty>
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <SearchXIcon aria-hidden />
        </EmptyMedia>
        <EmptyTitle>{t("common:emptyState.noResults")}</EmptyTitle>
        <EmptyDescription>{t("common:emptyState.noResultsHint")}</EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <Button variant="secondary" size="sm" onClick={onClear}>
          {t("challenges:filters.clear")}
        </Button>
      </EmptyContent>
    </Empty>
  );
}

function NoChallenge({ createLink }: Readonly<Pick<Props, "createLink">>) {
  const { t } = useTranslation(["challenges"]);
  return (
    <Empty>
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <FlagIcon aria-hidden />
        </EmptyMedia>
        <EmptyTitle>{t("challenges:list.emptyTitle")}</EmptyTitle>
        <EmptyDescription>{t("challenges:list.emptyText")}</EmptyDescription>
      </EmptyHeader>
      {createLink ? (
        <EmptyContent>
          <Button asChild variant="primary">
            <Link {...createLink}>
              <PlusIcon aria-hidden />
              {t("challenges:list.newChallenge")}
            </Link>
          </Button>
        </EmptyContent>
      ) : null}
    </Empty>
  );
}
