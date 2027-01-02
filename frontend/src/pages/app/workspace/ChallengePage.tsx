import { CheckIcon, PencilIcon } from "lucide-react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useParams } from "react-router";

import { ChallengeAside } from "@/components/challenges/ChallengeAside";
import { ChallengeStatement } from "@/components/challenges/ChallengeStatement";
import { ChallengeStatusBadge } from "@/components/challenges/ChallengeStatusBadge";
import { ChallengeTabs } from "@/components/challenges/ChallengeTabs";
import { EditChallengeDialog } from "@/components/challenges/EditChallengeDialog";
import { FlagCard } from "@/components/challenges/FlagCard";
import { FlagDialog } from "@/components/challenges/FlagDialog";
import { FormError } from "@/components/common/FormError";
import { Difficulty } from "@/components/data/Difficulty";
import { PageChrome } from "@/components/layout/PageChrome";
import { Button } from "@/components/ui/button";
import { CategoryBadge } from "@/components/ui/category-badge";
import { RelativeTime } from "@/components/ui/relative-time";
import { Skeleton } from "@/components/ui/skeleton";
import { useChallengeCrumbs } from "@/hooks/useChallengeCrumbs";
import { useChallengeRights } from "@/hooks/useChallengeRights";
import { useChallenge } from "@/hooks/useChallenges";
import { useCurrentWorkspace } from "@/hooks/useCurrentWorkspace";
import { usePageTitle } from "@/hooks/usePageTitle";
import { useCategories } from "@/hooks/useTags";
import { isApiError } from "@/lib/api-error";
import type { ChallengeResponse } from "@/lib/api/types";
import { categoryColor } from "@/lib/challenge-display";
import { displayName } from "@/lib/display-name";
import { NotFoundPage } from "@/pages/app/NotFoundPage";

/** One challenge. */
export function ChallengePage() {
  const { t } = useTranslation(["challenges"]);
  const { challengeSlug } = useParams();
  const workspace = useCurrentWorkspace();
  const { data: challenge, isPending, error } = useChallenge(workspace.slug, challengeSlug);
  const crumbs = useChallengeCrumbs(challenge);

  // What is known stays on screen when a later read fails.
  if (challenge) return <Loaded key={challenge.id} challenge={challenge} crumbs={crumbs} />;
  if (isPending) {
    return (
      <div aria-busy className="flex flex-col gap-4 p-6">
        <Skeleton className="h-8 w-72" />
        <Skeleton className="h-48" />
      </div>
    );
  }
  if (isApiError(error) && error.status === 404) {
    return (
      <NotFoundPage title={t("challenges:detail.notFoundTitle")} description={t("challenges:detail.notFoundText")} />
    );
  }
  return (
    <div className="p-6">
      <FormError error={error} />
    </div>
  );
}

type LoadedProps = Readonly<{ challenge: ChallengeResponse; crumbs: ReturnType<typeof useChallengeCrumbs> }>;

function Loaded({ challenge, crumbs }: LoadedProps) {
  const { t } = useTranslation(["challenges"]);
  const workspace = useCurrentWorkspace();
  const allRights = useChallengeRights(workspace);
  const rights = allRights.challenge(challenge);
  const [dialog, setDialog] = useState<"edit" | "solve" | null>(null);
  const editButton = useRef<HTMLButtonElement>(null);
  const closeDialog = () => setDialog(null);
  const target = { slug: workspace.slug, challenge: challenge.slug };
  usePageTitle(challenge.name);

  return (
    <>
      <PageChrome crumbs={crumbs}>
        {rights.edit.reason === "challenge_locked" ? (
          <span className="hidden text-xs text-text-muted sm:inline">{t("challenges:list.locked")}</span>
        ) : null}
        {rights.edit.allowed ? (
          <Button ref={editButton} variant="secondary" size="sm" onClick={() => setDialog("edit")}>
            <PencilIcon aria-hidden />
            {t("challenges:detail.edit")}
          </Button>
        ) : null}
        {rights.solve.allowed ? (
          <Button variant="primary" size="sm" onClick={() => setDialog("solve")}>
            <CheckIcon aria-hidden />
            {t("challenges:detail.markSolved")}
          </Button>
        ) : null}
      </PageChrome>

      <div className="grid items-start gap-6 p-6 lg:grid-cols-[minmax(0,1fr)_20rem]">
        <div className="flex min-w-0 flex-col gap-4">
          <Heading challenge={challenge} />
          {challenge.status === "solved" && rights.revealFlag.reason !== "insufficient_role" ? (
            <FlagCard {...target} hasFlag={challenge.has_flag} setFlag={rights.setFlag} />
          ) : null}
          <ChallengeStatement challenge={challenge} />
          <ChallengeTabs slug={workspace.slug} challenge={challenge} rights={allRights} />
        </div>
        <ChallengeAside workspace={workspace} challenge={challenge} rights={rights} />
      </div>

      <EditChallengeDialog
        slug={workspace.slug}
        challenge={challenge}
        open={dialog === "edit"}
        onClose={closeDialog}
        returnFocusTo={editButton}
      />
      <FlagDialog target={target} mode="solve" open={dialog === "solve"} onClose={closeDialog} />
    </>
  );
}

function Heading({ challenge }: Readonly<{ challenge: ChallengeResponse }>) {
  const { t } = useTranslation(["challenges"]);
  const { data: categories = [] } = useCategories();
  return (
    <header>
      <div className="flex flex-wrap items-center gap-2.5">
        <CategoryBadge category={challenge.category} color={categoryColor(categories, challenge.category)} />
        <Difficulty level={challenge.difficulty} />
        {challenge.points > 0 ? (
          <span className="text-xs font-medium tabular-nums text-text">
            {t("challenges:detail.points", { count: challenge.points })}
          </span>
        ) : null}
        <ChallengeStatusBadge status={challenge.status} />
      </div>
      <h1 className="mt-2 font-mono text-h1 font-semibold tracking-tight wrap-anywhere text-text">{challenge.name}</h1>
      <p className="mt-1 text-[13px] text-text-muted">
        {challenge.created_by
          ? t("challenges:detail.createdByName", { name: displayName(challenge.created_by) })
          : t("challenges:detail.createdByGone")}
        {" · "}
        <RelativeTime timestamp={challenge.created_at} />
      </p>
    </header>
  );
}
