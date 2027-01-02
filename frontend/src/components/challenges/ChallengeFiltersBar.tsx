import { SearchIcon, XIcon } from "lucide-react";
import { useId } from "react";
import { useTranslation } from "react-i18next";

import { AssigneeMenu } from "@/components/challenges/AssigneeMenu";
import { FilterMenu } from "@/components/challenges/FilterMenu";
import { SortMenu } from "@/components/challenges/SortMenu";
import { Button } from "@/components/ui/button";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { SegmentedControl } from "@/components/ui/segmented-control";
import type { ChallengeFiltersState } from "@/hooks/useChallengeFilters";
import { useTags } from "@/hooks/useTags";
import { fieldErrorKey } from "@/lib/api-error";
import type { WorkspaceResponse } from "@/lib/api/types";
import { CHALLENGE_STATUSES, DIFFICULTY_FILTERS, MAX_TAGS } from "@/lib/challenge-filters";

/** `table` is the one the address leaves out. */
export type ChallengesView = "table" | "board";

type Props = Readonly<{
  workspace: WorkspaceResponse;
  state: ChallengeFiltersState;
  view: ChallengesView;
  onViewChange: (view: ChallengesView) => void;
}>;

export function ChallengeFiltersBar({ workspace, state, view, onViewChange }: Props) {
  const { t } = useTranslation(["challenges", "errors"]);
  const { filters, text, setText, textError, setFilters, clear, activeCount } = state;
  const errorId = useId();
  const tags = useTags(workspace.slug);

  const tagOptions = (tags.data ?? []).map((tag) => ({ value: tag.id, label: tag.slug }));
  if (tags.isSuccess) {
    // In the address but deleted since: still there to be unchecked.
    for (const id of filters.tagIds) {
      if (!tagOptions.some((option) => option.value === id)) {
        tagOptions.push({ value: id, label: t("challenges:filters.unknownTag") });
      }
    }
  }

  return (
    <div className="rounded-lg border border-border bg-bg-elev p-2.5">
      <div className="flex flex-wrap items-center gap-2">
        <InputGroup className="w-full sm:max-w-60">
          <InputGroupAddon>
            <SearchIcon aria-hidden />
          </InputGroupAddon>
          <InputGroupInput
            type="search"
            // What is typed may be a piece of a flag: the browser must not keep it.
            autoComplete="off"
            value={text}
            onChange={(event) => setText(event.target.value)}
            placeholder={t("challenges:list.searchPlaceholder")}
            aria-label={t("challenges:list.searchPlaceholder")}
            aria-invalid={textError !== null}
            aria-describedby={textError ? errorId : undefined}
          />
        </InputGroup>

        <FilterMenu
          label={t("challenges:filters.status")}
          options={CHALLENGE_STATUSES.map((value) => ({ value, label: t(`challenges:status.${value}`) }))}
          selected={filters.statuses}
          onChange={(statuses) => setFilters({ statuses })}
        />
        <FilterMenu
          label={t("challenges:filters.difficulty")}
          options={DIFFICULTY_FILTERS.map((value) => ({ value, label: t(`challenges:difficulty.${value}`) }))}
          selected={filters.difficulties}
          onChange={(difficulties) => setFilters({ difficulties })}
        />
        {workspace.mode === "solo" ? null : (
          <AssigneeMenu
            slug={workspace.slug}
            value={filters.assignee}
            onChange={(assignee) => setFilters({ assignee })}
          />
        )}
        <FilterMenu
          label={t("challenges:filters.tags")}
          options={tagOptions}
          selected={filters.tagIds}
          onChange={(tagIds) => setFilters({ tagIds })}
          max={MAX_TAGS}
        />

        {activeCount > 0 || text !== "" ? (
          <Button variant="ghost" size="sm" onClick={clear}>
            <XIcon aria-hidden />
            {t("challenges:filters.clear")}
          </Button>
        ) : null}
        <div className="flex-1" />
        <SortMenu sort={filters.sort} order={filters.order} onChange={setFilters} />
        <SegmentedControl<ChallengesView>
          label={t("challenges:list.view")}
          options={[
            { value: "table", label: t("challenges:list.viewModes.list") },
            { value: "board", label: t("challenges:list.viewModes.kanban") },
          ]}
          value={view}
          onChange={onViewChange}
        />
      </div>

      {textError ? (
        <p id={errorId} role="alert" className="mt-2 text-xs text-danger-text">
          {t(fieldErrorKey(textError))}
        </p>
      ) : null}
    </div>
  );
}
