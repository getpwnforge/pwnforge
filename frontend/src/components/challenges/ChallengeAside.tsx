import { useId, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";
import { toast } from "sonner";

import { AssigneePicker } from "@/components/challenges/AssigneePicker";
import { StatusSelect } from "@/components/challenges/StatusSelect";
import { TagPicker } from "@/components/challenges/TagPicker";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { RelativeTime } from "@/components/ui/relative-time";
import type { useChallengeRights } from "@/hooks/useChallengeRights";
import { useDeleteChallenge, useSetChallengeTags, useUnsolveChallenge } from "@/hooks/useChallengeWrites";
import { apiErrorKey } from "@/lib/api-error";
import type { ChallengeResponse, WorkspaceResponse } from "@/lib/api/types";
import { displayName } from "@/lib/display-name";
import { formatDuration } from "@/lib/format";
import { ROUTES } from "@/lib/routes";

type Rights = ReturnType<ReturnType<typeof useChallengeRights>["challenge"]>;
type Props = Readonly<{ workspace: WorkspaceResponse; challenge: ChallengeResponse; rights: Rights }>;

/** What changes while the challenge is worked on, and what undoes it. */
export function ChallengeAside({ workspace, challenge, rights }: Props) {
  const { t } = useTranslation(["challenges", "errors"]);
  const target = { slug: workspace.slug, challenge: challenge.slug };
  const setTags = useSetChallengeTags();

  return (
    <aside className="flex flex-col gap-5 rounded-lg border border-border bg-surface p-4">
      <Detail label={t("challenges:detail.sidebar.status")}>
        <StatusSelect target={target} status={challenge.status} canSet={rights.setStatus.allowed} />
        {challenge.status === "solved" ? <Solved challenge={challenge} /> : null}
        {rights.unsolve.allowed ? <Unsolve target={target} hasFlag={challenge.has_flag} /> : null}
      </Detail>
      {workspace.mode === "solo" ? null : (
        <Detail label={t("challenges:detail.sidebar.assignedTo")}>
          <AssigneePicker target={target} assignees={challenge.assignees} canAssign={rights.assign.allowed} />
        </Detail>
      )}
      <Detail label={t("challenges:filters.tags")}>
        <TagPicker
          slug={workspace.slug}
          tags={challenge.tags}
          canEdit={rights.setTags.allowed}
          saving={setTags.isPending}
          onSave={(tagIds) =>
            setTags.mutate({ ...target, tagIds }, { onError: (error) => toast.error(t(apiErrorKey(error))) })
          }
          linked
        />
      </Detail>
      {rights.remove.allowed ? <Remove target={target} challenge={challenge} /> : null}
    </aside>
  );
}

function Detail({ label, children }: Readonly<{ label: string; children: ReactNode }>) {
  const id = useId();
  return (
    <section aria-labelledby={id} className="flex flex-col items-stretch gap-2">
      <h2 id={id} className="text-nav font-medium tracking-nav text-text-muted uppercase">
        {label}
      </h2>
      {children}
    </section>
  );
}

/** Who solved it, when, and how long it took. */
function Solved({ challenge }: Readonly<{ challenge: ChallengeResponse }>) {
  const { t, i18n } = useTranslation(["challenges"]);
  const { solved_by: by, solved_at: at, time_to_solve_secs: seconds, is_upsolve } = challenge;
  return (
    <div className="flex flex-col items-start gap-1 text-xs text-text-muted">
      <span>{by ? t("challenges:detail.solvedBy", { name: displayName(by) }) : t("challenges:detail.solvedByGone")}</span>
      {at ? <RelativeTime timestamp={at} /> : null}
      {typeof seconds === "number" ? (
        <span>{t("challenges:detail.solvedIn", { duration: formatDuration(seconds, i18n.language) })}</span>
      ) : null}
      {is_upsolve ? <Badge variant="info">{t("challenges:detail.upsolve")}</Badge> : null}
    </div>
  );
}

type Target = Readonly<{ slug: string; challenge: string }>;

function Unsolve({ target, hasFlag }: Readonly<{ target: Target; hasFlag: boolean }>) {
  const { t } = useTranslation(["challenges", "errors"]);
  const unsolve = useUnsolveChallenge();
  return (
    <ConfirmDialog
      trigger={
        <Button variant="secondary" size="sm" disabled={unsolve.isPending}>
          {t("challenges:detail.unsolve.open")}
        </Button>
      }
      title={t("challenges:detail.unsolve.title")}
      description={t(hasFlag ? "challenges:detail.unsolve.textFlag" : "challenges:detail.unsolve.text")}
      confirmLabel={t("challenges:detail.unsolve.open")}
      danger={hasFlag}
      onConfirm={() => unsolve.mutate(target, { onError: (error) => toast.error(t(apiErrorKey(error))) })}
    />
  );
}

function Remove({ target, challenge }: Readonly<{ target: Target; challenge: ChallengeResponse }>) {
  const { t } = useTranslation(["challenges", "common", "errors"]);
  const navigate = useNavigate();
  const remove = useDeleteChallenge();
  return (
    <div className="border-t border-border pt-4">
      <ConfirmDialog
        trigger={
          <Button variant="danger" size="sm" disabled={remove.isPending}>
            {t("challenges:detail.remove.open")}
          </Button>
        }
        title={t("challenges:detail.remove.title", { name: challenge.name })}
        description={t("challenges:detail.remove.text", {
          notes: challenge.note_count,
          files: challenge.attachment_count,
        })}
        confirmLabel={t("common:actions.delete")}
        danger
        onConfirm={() =>
          // Not `mutate`, whose callbacks are lost if the page goes with the challenge.
          void remove.mutateAsync(target).then(
            () => {
              toast.success(t("challenges:detail.remove.done"));
              void navigate(ROUTES.challenges(target.slug), { replace: true });
            },
            (error: unknown) => toast.error(t(apiErrorKey(error))),
          )
        }
      />
    </div>
  );
}
