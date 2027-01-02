import { useTranslation } from "react-i18next";
import { Link } from "react-router";

import { FormError } from "@/components/common/FormError";
import { Button } from "@/components/ui/button";
import { RelativeTime } from "@/components/ui/relative-time";
import { Skeleton } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { UserAvatar } from "@/components/ui/user-avatar";
import { useFlagReveals } from "@/hooks/useWorkspaces";
import type { FlagRevealResponse } from "@/lib/api/types";
import { toAvatar } from "@/lib/challenge-display";
import { ROUTES } from "@/lib/routes";

/** Who read which flag, last first. For an Admin alone: the page mounts it for nobody else. */
export function FlagRevealsSection({ slug }: Readonly<{ slug: string }>) {
  const { t } = useTranslation(["workspaces", "challenges"]);
  const list = useFlagReveals(slug, true);
  const reveals = list.data ?? [];

  return (
    <div className="flex flex-col gap-4">
      <p className="text-sm text-text-muted">{t("workspaces:settings.reveals.intro")}</p>
      {list.isError ? <FormError error={list.error} /> : null}
      {list.isPending ? <Skeleton aria-busy className="h-40" /> : null}
      {reveals.length > 0 ? (
        <div className="rounded-lg border border-border bg-bg-elev">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t("workspaces:settings.reveals.who")}</TableHead>
                <TableHead>{t("workspaces:settings.reveals.challenge")}</TableHead>
                <TableHead>{t("workspaces:settings.reveals.when")}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {reveals.map((reveal) => (
                <RevealRow key={reveal.id} slug={slug} reveal={reveal} />
              ))}
            </TableBody>
          </Table>
        </div>
      ) : null}
      {list.isSuccess && reveals.length === 0 ? (
        <p className="text-sm text-text-muted">{t("workspaces:settings.reveals.empty")}</p>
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

function RevealRow({ slug, reveal }: Readonly<{ slug: string; reveal: FlagRevealResponse }>) {
  const { t } = useTranslation(["workspaces"]);
  const { user, challenge } = reveal;
  const person = user ? toAvatar(user) : null;

  return (
    <TableRow>
      <TableCell>
        {person ? (
          <span className="flex items-center gap-2">
            <UserAvatar name={person.name} src={person.src} size="sm" />
            <span className="truncate text-sm text-text">{person.name}</span>
          </span>
        ) : (
          <span className="text-sm text-text-muted">{t("workspaces:settings.reveals.accountGone")}</span>
        )}
      </TableCell>
      <TableCell className="whitespace-normal">
        {challenge ? (
          <Link
            to={ROUTES.challenge(slug, challenge.slug)}
            className="font-mono text-sm wrap-anywhere text-text hover:underline"
          >
            {challenge.name}
          </Link>
        ) : (
          <span className="text-sm text-text-muted">{t("workspaces:settings.reveals.challengeGone")}</span>
        )}
      </TableCell>
      <TableCell className="text-xs text-text-muted">
        <RelativeTime timestamp={reveal.revealed_at} />
      </TableCell>
    </TableRow>
  );
}
