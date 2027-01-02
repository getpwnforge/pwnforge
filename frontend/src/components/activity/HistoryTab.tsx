import { useTranslation } from "react-i18next";

import { ActivityItem } from "@/components/activity/ActivityItem";
import { FormError } from "@/components/common/FormError";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useChallengeActivity } from "@/hooks/useChallenges";
import type { ChallengeTarget } from "@/lib/challenge-cache";

/** What happened to the challenge, last first. */
export function HistoryTab({ target }: Readonly<{ target: ChallengeTarget }>) {
  const { t } = useTranslation(["activity", "challenges"]);
  const list = useChallengeActivity(target.slug, target.challenge);
  const events = list.data ?? [];

  return (
    <div className="flex flex-col gap-3">
      {list.isError ? <FormError error={list.error} /> : null}
      {list.isPending ? <Skeleton aria-busy className="h-40" /> : null}
      {events.length > 0 ? (
        <ol className="divide-y divide-border overflow-hidden rounded-lg border border-border bg-bg-elev">
          {events.map((event) => (
            <li key={event.id}>
              <ActivityItem activity={event} />
            </li>
          ))}
        </ol>
      ) : null}
      {list.isSuccess && events.length === 0 ? (
        <p className="py-4 text-center text-sm text-text-muted">{t("activity:empty")}</p>
      ) : null}
      {list.hasNextPage ? (
        <Button
          variant="secondary"
          className="self-center"
          disabled={list.isFetchingNextPage}
          onClick={() => void list.fetchNextPage()}
        >
          {t("challenges:list.loadMore")}
        </Button>
      ) : null}
    </div>
  );
}
