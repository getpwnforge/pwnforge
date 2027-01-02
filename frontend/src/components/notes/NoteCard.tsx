import { PencilIcon, Trash2Icon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

import { TagPicker } from "@/components/challenges/TagPicker";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { FormError } from "@/components/common/FormError";
import { Badge } from "@/components/ui/badge";
import type { BadgeVariants } from "@/components/ui/badge-variants";
import { Button } from "@/components/ui/button";
import { RelativeTime } from "@/components/ui/relative-time";
import { Skeleton } from "@/components/ui/skeleton";
import { UserAvatar } from "@/components/ui/user-avatar";
import { MarkdownPreview } from "@/components/writeups/MarkdownPreview";
import type { useChallengeRights } from "@/hooks/useChallengeRights";
import { useDeleteNote, useSetNoteTags } from "@/hooks/useChallengeWrites";
import { useNote } from "@/hooks/useChallenges";
import { apiErrorKey } from "@/lib/api-error";
import type { NoteKind, NoteSummary } from "@/lib/api/types";
import type { ChallengeTarget } from "@/lib/challenge-cache";
import { toAvatar } from "@/lib/challenge-display";

const VARIANT: Record<NoteKind, BadgeVariants["variant"]> = {
  analysis: "info",
  idea: "accent",
  plan: "default",
  gotcha: "warning",
  finding: "success",
  reference: "default",
  other: "muted",
};

type Props = Readonly<{
  target: ChallengeTarget;
  note: NoteSummary;
  rights: ReturnType<ReturnType<typeof useChallengeRights>["note"]>;
  /** Another note is being written: one editor at a time. */
  busy: boolean;
  onEdit: () => void;
}>;

export function NoteCard({ target, note, rights, busy, onEdit }: Props) {
  const { t } = useTranslation(["challenges", "common", "errors"]);
  const remove = useDeleteNote();
  const setTags = useSetNoteTags();
  const onError = (error: Error) => toast.error(t(apiErrorKey(error)));
  const author = note.author ? toAvatar(note.author) : null;
  const isEdited = note.updated_at !== note.created_at;

  return (
    <article aria-labelledby={`note-${note.id}`} className="rounded-lg border border-border bg-bg-elev p-4">
      <header className="flex flex-wrap items-center gap-2">
        {author ? <UserAvatar name={author.name} src={author.src} size="sm" /> : null}
        <span className="text-sm font-medium text-text">{author?.name ?? t("challenges:notes.authorGone")}</span>
        <span className="text-xs text-text-muted">
          <RelativeTime timestamp={note.updated_at} />
          {isEdited ? ` · ${t("challenges:notes.edited")}` : null}
        </span>
        <Badge variant={VARIANT[note.kind]}>{t(`challenges:notes.kinds.${note.kind}`)}</Badge>
        <div className="flex-1" />
        {rights.edit.allowed ? (
          <Button
            variant="ghost"
            size="icon-sm"
            disabled={busy}
            aria-label={t("challenges:notes.edit", { title: note.title })}
            onClick={onEdit}
          >
            <PencilIcon aria-hidden />
          </Button>
        ) : null}
        {rights.remove.allowed ? (
          <ConfirmDialog
            trigger={
              <Button
                variant="ghost"
                size="icon-sm"
                disabled={remove.isPending}
                aria-label={t("challenges:notes.remove.open", { title: note.title })}
              >
                <Trash2Icon aria-hidden />
              </Button>
            }
            title={t("challenges:notes.remove.title")}
            description={t("challenges:notes.remove.text", { title: note.title })}
            confirmLabel={t("common:actions.delete")}
            danger
            onConfirm={() => remove.mutate({ ...target, id: note.id }, { onError })}
          />
        ) : null}
      </header>

      <h3 id={`note-${note.id}`} className="mt-3 text-sm font-semibold wrap-anywhere text-text">
        {note.title}
      </h3>
      <Body target={target} note={note} />

      {note.tags.length > 0 || rights.setTags.allowed ? (
        <div className="mt-3">
          <TagPicker
            slug={target.slug}
            tags={note.tags}
            canEdit={rights.setTags.allowed}
            saving={setTags.isPending}
            onSave={(tagIds) => setTags.mutate({ ...target, id: note.id, tagIds }, { onError })}
          />
        </div>
      ) : null}
    </article>
  );
}

/** A short note is whole in the list. A longer one is read when asked for, and its start shown as plain text: it is cut anywhere. */
function Body({ target, note }: Readonly<{ target: ChallengeTarget; note: NoteSummary }>) {
  const { t } = useTranslation(["challenges", "common"]);
  const [open, setOpen] = useState(false);
  const whole = useNote(target.slug, target.challenge, open ? note.id : undefined);

  if (!note.excerpt_truncated) {
    return note.excerpt ? (
      <div className="mt-1 wrap-anywhere">
        <MarkdownPreview content={note.excerpt} />
      </div>
    ) : null;
  }
  return (
    <div className="mt-1 flex flex-col items-start gap-2 wrap-anywhere">
      {open && whole.data ? (
        <div className="w-full">
          <MarkdownPreview content={whole.data.body} />
        </div>
      ) : (
        <p className="text-sm whitespace-pre-line text-text">{note.excerpt}…</p>
      )}
      {open && whole.isPending ? <Skeleton aria-busy className="h-24 w-full" /> : null}
      {open && whole.isError && !whole.data ? <FormError error={whole.error} /> : null}
      <Button variant="ghost" size="sm" aria-expanded={open} onClick={() => setOpen(!open)}>
        {t(open ? "challenges:notes.less" : "challenges:notes.more")}
      </Button>
    </div>
  );
}
