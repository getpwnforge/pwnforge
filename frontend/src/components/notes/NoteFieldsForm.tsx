import { useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { Field, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { SegmentedControl } from "@/components/ui/segmented-control";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { MarkdownPreview } from "@/components/writeups/MarkdownPreview";
import type { NoteFields } from "@/hooks/useNoteDraft";
import { NOTE_KINDS } from "@/lib/note-kinds";

const VIEWS = ["write", "preview"] as const;

type Props = Readonly<{ fields: NoteFields; onChange: (patch: Partial<NoteFields>) => void }>;

/** Title, kind and Markdown of a note, new or edited. Holds no draft: `fields` comes from the caller. */
export function NoteFieldsForm({ fields, onChange }: Props) {
  const { t } = useTranslation(["challenges"]);
  const [view, setView] = useState<(typeof VIEWS)[number]>("write");
  const id = useId();

  return (
    <div className="flex flex-col gap-4">
      <div className="grid gap-4 sm:grid-cols-[minmax(0,1fr)_11rem]">
        <Field>
          <FieldLabel htmlFor={`${id}-title`}>{t("challenges:notes.title")}</FieldLabel>
          <Input
            id={`${id}-title`}
            autoComplete="off"
            value={fields.title}
            onChange={(event) => onChange({ title: event.target.value })}
          />
        </Field>
        <Field>
          <FieldLabel id={`${id}-kind-label`} htmlFor={`${id}-kind`}>
            {t("challenges:notes.kind")}
          </FieldLabel>
          <Select
            value={fields.kind}
            onValueChange={(value) => onChange({ kind: NOTE_KINDS.find((kind) => kind === value) ?? fields.kind })}
          >
            <SelectTrigger id={`${id}-kind`} aria-labelledby={`${id}-kind-label`} className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {NOTE_KINDS.map((kind) => (
                <SelectItem key={kind} value={kind}>
                  {t(`challenges:notes.kinds.${kind}`)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
      </div>

      <Field>
        <div className="flex items-end justify-between gap-2">
          <FieldLabel htmlFor={`${id}-body`}>{t("challenges:notes.body")}</FieldLabel>
          <SegmentedControl
            label={t("challenges:notes.view")}
            options={VIEWS.map((value) => ({ value, label: t(`challenges:notes.views.${value}`) }))}
            value={view}
            onChange={setView}
          />
        </div>
        {view === "write" ? (
          <Textarea
            id={`${id}-body`}
            className="field-sizing-fixed h-60 min-h-36 font-mono"
            value={fields.body}
            onChange={(event) => onChange({ body: event.target.value })}
            aria-describedby={`${id}-hint`}
          />
        ) : (
          <div className="h-60 overflow-y-auto rounded-md border border-border px-3 py-2 wrap-anywhere">
            <MarkdownPreview content={fields.body} />
          </div>
        )}
        <FieldDescription id={`${id}-hint`}>{t("challenges:notes.hint")}</FieldDescription>
      </Field>
    </div>
  );
}
