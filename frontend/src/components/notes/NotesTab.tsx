import { PlusIcon, StickyNoteIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { FormError } from "@/components/common/FormError";
import { EditNote } from "@/components/notes/EditNote";
import { NewNote } from "@/components/notes/NewNote";
import { NoteCard } from "@/components/notes/NoteCard";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Skeleton } from "@/components/ui/skeleton";
import type { useChallengeRights } from "@/hooks/useChallengeRights";
import { useNotes } from "@/hooks/useChallenges";
import type { ChallengeTarget } from "@/lib/challenge-cache";

type Props = Readonly<{
  target: ChallengeTarget;
  canAdd: boolean;
  noteRights: ReturnType<typeof useChallengeRights>["note"];
}>;

/** The notes of a challenge, last written first. One editor at a time, for a draft never to be lost to another. */
export function NotesTab({ target, canAdd, noteRights }: Props) {
  const { t } = useTranslation(["challenges"]);
  const list = useNotes(target.slug, target.challenge);
  const [editing, setEditing] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const busy = adding || editing !== null;
  const notes = list.data ?? [];
  // Deleted elsewhere while it was edited: its card is gone, its draft is not. In the same
  // array and under the same key, for React to keep the editor.
  const isOrphan = editing !== null && !notes.some(({ id }) => id === editing);
  const entries = [...(isOrphan ? [{ id: editing, note: null }] : []), ...notes.map((note) => ({ id: note.id, note }))];
  const stopEditing = () => setEditing(null);

  return (
    <div className="flex flex-col gap-3">
      {canAdd && !adding ? (
        <Button variant="secondary" size="sm" className="self-end" disabled={busy} onClick={() => setAdding(true)}>
          <PlusIcon aria-hidden />
          {t("challenges:notes.new")}
        </Button>
      ) : null}
      {adding ? <NewNote target={target} onClose={() => setAdding(false)} /> : null}
      {list.isError ? <FormError error={list.error} /> : null}
      {list.isPending ? <Skeleton aria-busy className="h-28" /> : null}

      {entries.map(({ id, note }) =>
        note === null || id === editing ? (
          <EditNote key={id} target={target} id={id} onClose={stopEditing} />
        ) : (
          <NoteCard
            key={id}
            target={target}
            note={note}
            rights={noteRights(note)}
            busy={busy}
            onEdit={() => setEditing(id)}
          />
        ),
      )}

      {list.isSuccess && notes.length === 0 && !busy ? (
        <Empty>
          <EmptyHeader>
            <EmptyMedia variant="icon">
              <StickyNoteIcon aria-hidden />
            </EmptyMedia>
            <EmptyTitle>{t("challenges:notes.empty")}</EmptyTitle>
            <EmptyDescription>{t("challenges:notes.emptyText")}</EmptyDescription>
          </EmptyHeader>
        </Empty>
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
