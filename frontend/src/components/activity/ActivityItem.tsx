import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";

import { ChallengeStatusBadge } from "@/components/challenges/ChallengeStatusBadge";
import { RelativeTime } from "@/components/ui/relative-time";
import { UserAvatar } from "@/components/ui/user-avatar";
import { toAvatar } from "@/lib/challenge-display";
import type { ChallengeActivity, Person } from "@/lib/api/types";

/** What they did, without who. Of the twelve kinds, none can be left out: the switch would not compile. */
function sentence(event: ChallengeActivity, t: TFunction<"activity">, language: string): string {
  const name = (person: Person | null | undefined) => (person ? toAvatar(person).name : t("deletedAccount"));

  switch (event.type) {
    case "challenge.created":
      return t("events.challenge_created");
    case "challenge.updated": {
      const fields = event.fields.map((field) => t(`fields.${field}`));
      return t("events.challenge_updated", { fields: new Intl.ListFormat(language).format(fields) });
    }
    case "challenge.status_changed":
      return t("events.challenge_status_changed", {
        from: t(`challenges:status.${event.from}`),
        to: t(`challenges:status.${event.to}`),
      });
    case "challenge.solved":
      return t("events.challenge_solved");
    case "challenge.unsolved":
      return t("events.challenge_unsolved", { person: name(event.solved_by) });
    case "challenge.assigned":
      return t("events.challenge_assigned", { person: name(event.user) });
    case "challenge.unassigned":
      return t("events.challenge_unassigned", { person: name(event.user) });
    case "challenge.deleted":
      return t("events.challenge_deleted");
    case "note.added":
      return t("events.note_added", { title: event.title ?? t("deletedNote") });
    case "note.deleted":
      return t("events.note_deleted", { person: name(event.author) });
    case "attachment.added":
      return t("events.attachment_added", { filename: event.filename ?? t("deletedFile") });
    case "attachment.deleted":
      return t("events.attachment_deleted", { person: name(event.uploader) });
  }
}

/** One line of a challenge's history. Someone whose account is deleted has no name left to show. */
export function ActivityItem({ activity }: Readonly<{ activity: ChallengeActivity }>) {
  const { t, i18n } = useTranslation(["activity", "challenges"]);
  const actor = activity.actor ? toAvatar(activity.actor) : { name: t("deletedAccount"), src: null };

  return (
    <div className="flex w-full items-center gap-2 rounded-md p-4 hover:bg-surface-2">
      <UserAvatar name={actor.name} src={actor.src} />
      <div className="flex min-w-0 flex-col">
        <div className="flex flex-wrap items-center gap-1 text-sm">
          <span className="font-bold">{actor.name}</span>
          <span className="min-w-0 break-words text-muted-foreground">{sentence(activity, t, i18n.language)}</span>
          {activity.type === "challenge.solved" && (
            <>
              <ChallengeStatusBadge status="solved" />
              {activity.points > 0 ? (
                <span className="text-muted-foreground">{t("meta.pointsGained", { points: activity.points })}</span>
              ) : null}
            </>
          )}
        </div>
        <RelativeTime timestamp={activity.at} className="text-xs text-text-subtle" />
      </div>
    </div>
  );
}
