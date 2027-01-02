import { PaperclipIcon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";

import { ChallengeStatusBadge } from "@/components/challenges/ChallengeStatusBadge";
import { Difficulty } from "@/components/data/Difficulty";
import { CategoryBadge } from "@/components/ui/category-badge";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tag } from "@/components/ui/tag";
import { UserAvatarGroup } from "@/components/ui/user-avatar";
import { useCategories } from "@/hooks/useTags";
import type { AccentColor, ChallengeSummary } from "@/lib/api/types";
import { categoryColor, toAvatar } from "@/lib/challenge-display";
import { ROUTES } from "@/lib/routes";
import { useCurrentWorkspace } from "@/hooks/useCurrentWorkspace";

/** Tags shown under a name before the "+N". */
const TAGS_MAX = 3;

export function ChallengesTable({ slug, items }: Readonly<{ slug: string; items: readonly ChallengeSummary[] }>) {
  const { t } = useTranslation(["challenges"]);
  const { data: categories = [] } = useCategories();
  const withAssignees = useCurrentWorkspace().mode !== "solo";

  return (
    <div className="rounded-lg border border-border bg-bg-elev">
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>{t("challenges:list.columns.challenge")}</TableHead>
            <TableHead>{t("challenges:list.columns.category")}</TableHead>
            <TableHead>{t("challenges:list.columns.difficulty")}</TableHead>
            <TableHead className="text-right">{t("challenges:list.columns.points")}</TableHead>
            <TableHead>{t("challenges:list.columns.status")}</TableHead>
            {withAssignees ? <TableHead>{t("challenges:list.columns.assignee")}</TableHead> : null}
          </TableRow>
        </TableHeader>
        <TableBody>
          {items.map((challenge) => (
            <ChallengeRow
              key={challenge.id}
              slug={slug}
              challenge={challenge}
              color={categoryColor(categories, challenge.category)}
              withAssignees={withAssignees}
            />
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

type RowProps = Readonly<{ slug: string; challenge: ChallengeSummary; color: AccentColor | undefined; withAssignees: boolean }>;

function ChallengeRow({ slug, challenge: c, color, withAssignees }: RowProps) {
  const { t } = useTranslation(["challenges"]);
  const moreTags = c.tags.length - TAGS_MAX;

  return (
    // relative: the link below stretches over the whole row.
    <TableRow className="relative">
      {/* whitespace-normal: TableCell is nowrap by default, a long name would widen the table. */}
      <TableCell className="min-w-64 whitespace-normal">
        <Link
          to={ROUTES.challenge(slug, c.slug)}
          className="outline-none after:absolute after:inset-0 focus-visible:after:ring-2 focus-visible:after:ring-inset focus-visible:after:ring-ring"
        >
          <span className="line-clamp-2 font-mono text-sm font-medium wrap-anywhere text-text">{c.name}</span>
        </Link>
        <div className="mt-1 flex flex-wrap items-center gap-1">
          {c.tags.slice(0, TAGS_MAX).map((tag) => (
            <Tag key={tag.id} variant={tag.is_system ? "system" : "custom"}>
              {tag.slug}
            </Tag>
          ))}
          {moreTags > 0 ? <span className="text-xs text-text-muted">+{moreTags}</span> : null}
          {c.attachment_count > 0 ? (
            <span className="inline-flex items-center gap-1 text-xs text-text-muted">
              <PaperclipIcon aria-hidden className="size-3" />
              <span aria-hidden>{c.attachment_count}</span>
              <span className="sr-only">{t("challenges:list.files", { count: c.attachment_count })}</span>
            </span>
          ) : null}
        </div>
      </TableCell>
      <TableCell>
        <CategoryBadge category={c.category} color={color} />
      </TableCell>
      <TableCell>
        <Difficulty level={c.difficulty} />
      </TableCell>
      <TableCell className="text-right font-medium tabular-nums">{c.points === 0 ? "—" : c.points}</TableCell>
      <TableCell>
        <ChallengeStatusBadge status={c.status} />
      </TableCell>
      {withAssignees ? (
        <TableCell>
          {c.assignee_count > 0 ? (
            <UserAvatarGroup people={c.assignees.map(toAvatar)} total={c.assignee_count} size="sm" />
          ) : (
            <span className="text-text-muted">—</span>
          )}
        </TableCell>
      ) : null}
    </TableRow>
  );
}
