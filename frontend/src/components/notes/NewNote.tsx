import { useState } from "react";
import { useTranslation } from "react-i18next";

import { FormError } from "@/components/common/FormError";
import { NoteFieldsForm } from "@/components/notes/NoteFieldsForm";
import { UnsavedChangesGuard, type SaveThen } from "@/components/settings/UnsavedChangesGuard";
import { Button } from "@/components/ui/button";
import { useCreateNote } from "@/hooks/useChallengeWrites";
import type { NoteFields } from "@/hooks/useNoteDraft";
import type { ChallengeTarget } from "@/lib/challenge-cache";

const EMPTY_NOTE: NoteFields = { title: "", kind: "other", body: "" };

type Props = Readonly<{ target: ChallengeTarget; onClose: () => void }>;

export function NewNote({ target, onClose }: Props) {
  const { t } = useTranslation(["challenges", "common"]);
  const [fields, setFields] = useState(EMPTY_NOTE);
  const create = useCreateNote();
  const dirty = fields.title !== "" || fields.body !== "";

  const save = (outcome?: Parameters<SaveThen>[0]) =>
    void create.mutateAsync({ ...target, body: fields }).then(
      () => {
        outcome?.onSaved();
        onClose();
      },
      () => outcome?.onFailed(), // `create.error` says why.
    );

  return (
    <form
      noValidate
      className="flex flex-col gap-4 rounded-lg border border-border-strong bg-bg-elev p-4"
      onSubmit={(event) => {
        event.preventDefault();
        save();
      }}
    >
      {create.error ? <FormError error={create.error} /> : null}
      <NoteFieldsForm fields={fields} onChange={(patch) => setFields((current) => ({ ...current, ...patch }))} />
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onClose}>
          {t("common:actions.cancel")}
        </Button>
        <Button type="submit" disabled={create.isPending || fields.title.trim() === ""}>
          {t("challenges:notes.create")}
        </Button>
      </div>
      <UnsavedChangesGuard dirty={dirty} saving={create.isPending} onSave={save} />
    </form>
  );
}
