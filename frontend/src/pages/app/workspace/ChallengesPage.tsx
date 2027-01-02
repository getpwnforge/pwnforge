import { useTranslation } from "react-i18next";

import { CategoryChips } from "@/components/challenges/CategoryChips";
import { ChallengeFiltersBar } from "@/components/challenges/ChallengeFiltersBar";
import { ChallengesResults } from "@/components/challenges/ChallengesResults";
import { PageChrome } from "@/components/layout/PageChrome";
import { useChallengeCrumbs } from "@/hooks/useChallengeCrumbs";
import { useChallengeFilters } from "@/hooks/useChallengeFilters";
import { useChallenges } from "@/hooks/useChallenges";
import { useCurrentWorkspace } from "@/hooks/useCurrentWorkspace";
import type { ChallengeCounts } from "@/lib/api/types";

const totalOf = ({ todo, in_progress, blocked, solved }: ChallengeCounts) => todo + in_progress + blocked + solved;

/** The challenges of a workspace. The filters live in the address, see `useChallengeFilters`. */
export function ChallengesPage() {
  const { t } = useTranslation(["challenges"]);
  const workspace = useCurrentWorkspace();
  const crumbs = useChallengeCrumbs();
  const state = useChallengeFilters();
  const { filters, setFilters, clear, activeCount } = state;
  const list = useChallenges(workspace.slug, filters);
  // Of the whole workspace, not of the filtered list.
  const counts = list.data?.counts;

  return (
    <>
      <PageChrome crumbs={crumbs} />
      <div className="flex flex-col gap-4 p-6">
        <header>
          <h1 className="text-page font-semibold tracking-tight text-text">{t("challenges:list.title")}</h1>
          {counts ? (
            <p className="mt-1 text-[13px] text-text-muted">
              {t("challenges:list.subtitle", { ...counts, total: totalOf(counts) })}
            </p>
          ) : null}
        </header>

        <ChallengeFiltersBar workspace={workspace} state={state} />
        <CategoryChips
          counts={list.data?.categoryCounts}
          selected={filters.categories}
          onChange={(categories) => setFilters({ categories })}
        />
        <ChallengesResults
          slug={workspace.slug}
          list={list}
          filtered={activeCount > 0 || filters.text !== ""}
          onClear={clear}
        />
      </div>
    </>
  );
}
