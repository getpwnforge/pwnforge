import { PlusIcon } from "lucide-react";
import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";

import { CategoryChips } from "@/components/challenges/CategoryChips";
import { ChallengeFiltersBar } from "@/components/challenges/ChallengeFiltersBar";
import { ChallengesResults } from "@/components/challenges/ChallengesResults";
import { CreateChallengeDialog } from "@/components/challenges/CreateChallengeDialog";
import { PageChrome } from "@/components/layout/PageChrome";
import { Button } from "@/components/ui/button";
import { useChallengeCreation } from "@/hooks/useChallengeCreation";
import { useChallengeCrumbs } from "@/hooks/useChallengeCrumbs";
import { useChallengeFilters } from "@/hooks/useChallengeFilters";
import { useChallengeRights } from "@/hooks/useChallengeRights";
import { useChallenges } from "@/hooks/useChallenges";
import { useCurrentWorkspace } from "@/hooks/useCurrentWorkspace";
import { useTabParam } from "@/hooks/useTabParam";
import { totalOf } from "@/lib/challenge-display";

/** The challenges of a workspace. The filters live in the address, see `useChallengeFilters`. */
export function ChallengesPage() {
  const { t } = useTranslation(["challenges"]);
  const workspace = useCurrentWorkspace();
  const crumbs = useChallengeCrumbs();
  const state = useChallengeFilters();
  const { filters, setFilters, clear, activeCount } = state;
  const [view, setView] = useTabParam(["table", "board"], "table", "view");
  const list = useChallenges(workspace.slug, filters);
  const { create } = useChallengeRights(workspace);
  const creation = useChallengeCreation(workspace.slug);
  const newButton = useRef<HTMLAnchorElement>(null);
  // Of the whole workspace, not of the filtered list.
  const counts = list.data?.counts;

  return (
    <>
      <PageChrome crumbs={crumbs}>
        {create.allowed ? (
          <Button asChild variant="primary" size="sm">
            <Link ref={newButton} {...creation.link}>
              <PlusIcon aria-hidden />
              {t("challenges:list.newChallenge")}
            </Link>
          </Button>
        ) : null}
        {create.reason === "challenge_locked" ? (
          <span className="text-xs text-text-muted">{t("challenges:list.locked")}</span>
        ) : null}
      </PageChrome>
      <div className="flex flex-col gap-4 p-6">
        <header>
          <h1 className="text-page font-semibold tracking-tight text-text">{t("challenges:list.title")}</h1>
          {counts ? (
            <p className="mt-1 text-[13px] text-text-muted">
              {t("challenges:list.subtitle", { ...counts, total: totalOf(counts) })}
            </p>
          ) : null}
        </header>

        <ChallengeFiltersBar workspace={workspace} state={state} view={view} onViewChange={setView} />
        <CategoryChips
          counts={list.data?.categoryCounts}
          selected={filters.categories}
          onChange={(categories) => setFilters({ categories })}
        />
        <ChallengesResults
          slug={workspace.slug}
          view={view}
          list={list}
          filtered={activeCount > 0 || filters.text !== ""}
          onClear={clear}
          createLink={create.allowed ? creation.link : null}
        />
      </div>
      {/* Its text is not for another workspace: the page stays mounted from one to the next. */}
      <CreateChallengeDialog
        key={workspace.id}
        slug={workspace.slug}
        open={creation.isOpen && create.allowed}
        onClose={creation.close}
        returnFocusTo={newButton}
      />
    </>
  );
}
