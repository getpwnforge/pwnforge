import { useTranslation } from "react-i18next";

import { FormError } from "@/components/common/FormError";
import { NoteFieldsForm } from "@/components/notes/NoteFieldsForm";
import { UnsavedChangesGuard, type SaveThen } from "@/components/settings/UnsavedChangesGuard";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useCreateNote } from "@/hooks/useChallengeWrites";
import { useNote } from "@/hooks/useChallenges";
import { useNoteDraft, type NoteDraft, type SaveOutcome } from "@/hooks/useNoteDraft";
import type { NoteResponse } from "@/lib/api/types";
import type { ChallengeTarget } from "@/lib/challenge-cache";

type Props = Readonly<{ target: ChallengeTarget; id: string; onClose: () => void }>;

/** The list only has the start of a note: its editor waits for the whole text. */
export function EditNote({ target, id, onClose }: Props) {
  const { t } = useTranslation(["common"]);
  const note = useNote(target.slug, target.challenge, id);

  // Before the error: a note deleted elsewhere stays here, with the draft.
  if (note.data) return <Editor key={note.data.id} target={target} note={note.data} onClose={onClose} />;
  if (note.isPending) return <Skeleton aria-busy className="h-60" />;
  return (
    <div className="flex flex-col items-start gap-3">
      <FormError error={note.error} />
      <Button variant="ghost" size="sm" onClick={onClose}>
        {t("common:actions.cancel")}
      </Button>
    </div>
  );
}

function Editor({ target, note, onClose }: Readonly<{ target: ChallengeTarget; note: NoteResponse; onClose: () => void }>) {
  const { t } = useTranslation(["challenges", "common"]);
  const draft = useNoteDraft(target.slug, target.challenge, note);
  const settled = ({ status }: SaveOutcome) => status === "saved" || status === "unchanged";

  const save = (outcome?: Parameters<SaveThen>[0]) =>
    void draft.save().then((result) => {
      if (settled(result)) {
        outcome?.onSaved();
        onClose();
      } else {
        outcome?.onFailed();
      }
    });

  return (
    <form
      noValidate
      className="flex flex-col gap-4 rounded-lg border border-border-strong bg-bg-elev p-4"
      onSubmit={(event) => {
        event.preventDefault();
        save();
      }}
    >
      {draft.error ? <FormError error={draft.error} /> : null}
      {draft.outdated && !draft.conflict ? (
        <p role="status" className="text-xs text-warning-text">
          {t("challenges:notes.outdated")}
        </p>
      ) : null}
      {draft.conflict ? (
        <Conflict
          theirs={draft.conflict.theirs}
          saving={draft.isSaving}
          onKeepMine={() => void draft.keepMine().then((result) => { if (settled(result)) onClose(); })}
          onTakeTheirs={draft.takeTheirs}
        />
      ) : null}
      {draft.gone ? <Gone target={target} draft={draft} onClose={onClose} /> : null}

      <NoteFieldsForm fields={draft.fields} onChange={draft.change} />
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onClose}>
          {t("common:actions.cancel")}
        </Button>
        <Button
          type="submit"
          disabled={draft.isSaving || draft.gone || !!draft.conflict || draft.fields.title.trim() === ""}
        >
          {t("common:actions.save")}
        </Button>
      </div>
      <UnsavedChangesGuard dirty={draft.dirty} saving={draft.isSaving} onSave={save} />
    </form>
  );
}

type ConflictProps = Readonly<{
  theirs: NoteResponse;
  saving: boolean;
  onKeepMine: () => void;
  onTakeTheirs: () => void;
}>;

/** Only the author edits a note: the other version comes from another tab or device of theirs. */
function Conflict({ theirs, saving, onKeepMine, onTakeTheirs }: ConflictProps) {
  const { t } = useTranslation(["challenges"]);
  return (
    <div role="alert" className="flex flex-col gap-3 rounded-md border border-warning/45 bg-warning-soft p-3 text-sm">
      <p className="text-warning-text">{t("challenges:notes.conflict.text")}</p>
      <details>
        <summary className="cursor-pointer text-text">{t("challenges:notes.conflict.show")}</summary>
        <p className="mt-2 font-medium wrap-anywhere text-text">{theirs.title}</p>
        <pre className="mt-1 max-h-48 overflow-y-auto font-mono text-xs wrap-anywhere whitespace-pre-wrap text-text">
          {theirs.body}
        </pre>
      </details>
      <div className="flex flex-wrap gap-2">
        <Button type="button" variant="secondary" size="sm" disabled={saving} onClick={onKeepMine}>
          {t("challenges:notes.conflict.keepMine")}
        </Button>
        <Button type="button" variant="ghost" size="sm" disabled={saving} onClick={onTakeTheirs}>
          {t("challenges:notes.conflict.takeTheirs")}
        </Button>
      </div>
    </div>
  );
}

/** The note was deleted from elsewhere. What was typed can still make a new one. */
function Gone({ target, draft, onClose }: Readonly<{ target: ChallengeTarget; draft: NoteDraft; onClose: () => void }>) {
  const { t } = useTranslation(["challenges"]);
  const create = useCreateNote();
  return (
    <div role="alert" className="flex flex-col items-start gap-3 rounded-md border border-warning/45 bg-warning-soft p-3 text-sm">
      <p className="text-warning-text">{t("challenges:notes.gone.text")}</p>
      {create.error ? <FormError error={create.error} /> : null}
      <Button
        type="button"
        variant="secondary"
        size="sm"
        disabled={create.isPending}
        onClick={() => void create.mutateAsync({ ...target, body: draft.fields }).then(onClose, () => undefined)}
      >
        {t("challenges:notes.gone.save")}
      </Button>
    </div>
  );
}
