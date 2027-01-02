import { EllipsisIcon } from "lucide-react";
import { useState, type DragEvent } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { toast } from "sonner";

import { ChallengeStatusBadge } from "@/components/challenges/ChallengeStatusBadge";
import { FlagDialog } from "@/components/challenges/FlagDialog";
import { Difficulty } from "@/components/data/Difficulty";
import { Button } from "@/components/ui/button";
import { CategoryBadge } from "@/components/ui/category-badge";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Tag } from "@/components/ui/tag";
import { UserAvatarGroup } from "@/components/ui/user-avatar";
import { useChallengeRights } from "@/hooks/useChallengeRights";
import { useCurrentWorkspace } from "@/hooks/useCurrentWorkspace";
import { useSetChallengeStatus } from "@/hooks/useOptimisticChallenge";
import { useCategories } from "@/hooks/useTags";
import { apiErrorKey } from "@/lib/api-error";
import type { AccentColor, ChallengeCounts, ChallengeStatus, ChallengeSummary } from "@/lib/api/types";
import { categoryColor, groupByStatus, toAvatar } from "@/lib/challenge-display";
import { CHALLENGE_STATUSES } from "@/lib/challenge-filters";
import { ROUTES } from "@/lib/routes";
import { cn } from "@/lib/utils";

const TAGS_MAX = 3;

type Props = Readonly<{
  slug: string;
  items: readonly ChallengeSummary[];
  /** How many each column holds in all. `null` under a filter: only what is shown is known. */
  counts: ChallengeCounts | null;
}>;

/**
 * The list the table shows, by status. A card moves by dragging it, or from its
 * menu for a keyboard or a finger. To "solved", it asks for the flag; out of it,
 * the solve is undone on the page of the challenge, where the flag would go too.
 */
export function ChallengesBoard({ slug, items, counts }: Props) {
  const { t } = useTranslation(["challenges", "errors"]);
  const workspace = useCurrentWorkspace();
  const rights = useChallengeRights(workspace);
  const { data: categories = [] } = useCategories();
  const setStatus = useSetChallengeStatus();
  const [dragged, setDragged] = useState<ChallengeSummary | null>(null);
  const [over, setOver] = useState<ChallengeStatus | null>(null);
  const [solving, setSolving] = useState<string | null>(null);
  const columns = groupByStatus(items);

  const move = ({ slug: challenge, status }: ChallengeSummary, to: ChallengeStatus) => {
    if (to === status) return;
    if (to === "solved") setSolving(challenge);
    else setStatus.mutate({ slug, challenge, status: to }, { onError: (error) => toast.error(t(apiErrorKey(error))) });
  };
  const endDrag = () => {
    setDragged(null);
    setOver(null);
  };
  /** What a column does with the card held over it. Nothing for the one it comes from. */
  const dropOn = (status: ChallengeStatus) => ({
    onDragOver: (event: DragEvent) => {
      if (!dragged || dragged.status === status) return;
      event.preventDefault();
      setOver(status);
    },
    onDragLeave: () => setOver(null),
    onDrop: (event: DragEvent) => {
      event.preventDefault();
      if (dragged) move(dragged, status);
      endDrag();
    },
  });

  return (
    <>
      <div className="grid auto-cols-[minmax(16rem,1fr)] grid-flow-col items-start gap-4 overflow-x-auto pb-2">
        {CHALLENGE_STATUSES.map((status) => (
          <section
            key={status}
            aria-labelledby={`board-${status}`}
            {...dropOn(status)}
            className={cn(
              "flex flex-col rounded-lg border border-border bg-surface",
              over === status && "border-ember bg-ember-soft",
            )}
          >
            <h2 id={`board-${status}`} className="flex items-center justify-between px-3 pt-3 pb-2">
              <ChallengeStatusBadge status={status} />
              <span className="text-xs tabular-nums text-text-muted">{counts?.[status] ?? columns[status].length}</span>
            </h2>
            <ul className="flex max-h-[calc(100dvh-18rem)] min-h-24 flex-col gap-2 overflow-y-auto px-2 pb-2">
              {columns[status].map((challenge) => {
                const { setStatus: canSet, solve } = rights.challenge(challenge);
                return (
                  <Card
                    key={challenge.id}
                    slug={slug}
                    challenge={challenge}
                    color={categoryColor(categories, challenge.category)}
                    targets={CHALLENGE_STATUSES.filter(
                      (to) => to !== status && (to === "solved" ? solve : canSet).allowed,
                    )}
                    withAssignees={workspace.mode !== "solo"}
                    onMove={(to) => move(challenge, to)}
                    onDragStart={() => setDragged(challenge)}
                    onDragEnd={endDrag}
                  />
                );
              })}
            </ul>
          </section>
        ))}
      </div>
      <FlagDialog
        target={{ slug, challenge: solving ?? "" }}
        mode="solve"
        open={solving !== null}
        onClose={() => setSolving(null)}
      />
    </>
  );
}

type CardProps = Readonly<{
  slug: string;
  challenge: ChallengeSummary;
  color: AccentColor | undefined;
  /** Where this person may move it. Empty: it stays there. */
  targets: readonly ChallengeStatus[];
  /** Nobody else is in a solo workspace: a face says nothing there. */
  withAssignees: boolean;
  onMove: (to: ChallengeStatus) => void;
  onDragStart: () => void;
  onDragEnd: () => void;
}>;

function Card({ slug, challenge: c, color, targets, withAssignees, onMove, onDragStart, onDragEnd }: CardProps) {
  const { t } = useTranslation(["challenges"]);
  const canMove = targets.length > 0;

  return (
    <li
      draggable={canMove}
      onDragStart={(event) => {
        // Firefox starts no drag without data. Not the name: another site could receive it.
        event.dataTransfer.setData("text/plain", "");
        event.dataTransfer.effectAllowed = "move";
        onDragStart();
      }}
      onDragEnd={onDragEnd}
      className={cn(
        "relative flex flex-col gap-2 rounded-md border border-border bg-bg-elev p-3 hover:border-border-strong",
        canMove && "cursor-grab active:cursor-grabbing",
      )}
    >
      <div className="flex items-start gap-2">
        {/* Not draggable itself: the card is, and the browser would drag the address instead. */}
        <Link
          to={ROUTES.challenge(slug, c.slug)}
          draggable={false}
          className="min-w-0 flex-1 outline-none after:absolute after:inset-0 after:rounded-md focus-visible:after:ring-2 focus-visible:after:ring-ring"
        >
          <span className="line-clamp-2 font-mono text-sm font-medium wrap-anywhere text-text">{c.name}</span>
        </Link>
        {canMove ? (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              {/* Above the link, which covers the card. */}
              <Button
                variant="ghost"
                size="icon-xs"
                className="relative z-10"
                aria-label={t("challenges:board.move", { name: c.name })}
              >
                <EllipsisIcon aria-hidden />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-44">
              <DropdownMenuLabel>{t("challenges:board.moveTo")}</DropdownMenuLabel>
              {targets.map((to) => (
                <DropdownMenuItem key={to} onSelect={() => onMove(to)}>
                  {t(`challenges:status.${to}`)}
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        ) : null}
      </div>
      {c.tags.length > 0 ? (
        <div className="flex flex-wrap gap-1">
          {c.tags.slice(0, TAGS_MAX).map((tag) => (
            <Tag key={tag.id} variant={tag.is_system ? "system" : "custom"} className="max-w-full">
              <span className="truncate">{tag.slug}</span>
            </Tag>
          ))}
          {c.tags.length > TAGS_MAX ? (
            <span className="text-xs text-text-muted">+{c.tags.length - TAGS_MAX}</span>
          ) : null}
        </div>
      ) : null}
      <div className="flex items-center gap-2">
        <CategoryBadge category={c.category} color={color} />
        <Difficulty level={c.difficulty} />
        {c.points > 0 ? <span className="text-xs tabular-nums text-text-muted">{c.points}</span> : null}
        <div className="flex-1" />
        {withAssignees && c.assignee_count > 0 ? (
          <UserAvatarGroup people={c.assignees.map(toAvatar)} total={c.assignee_count} max={3} size="sm" />
        ) : null}
      </div>
    </li>
  );
}
