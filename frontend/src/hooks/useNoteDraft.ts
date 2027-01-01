// src/hooks/useNoteDraft.ts
import { useQueryClient } from "@tanstack/react-query";
import { useRef, useState } from "react";

import { challengeKeys, getNote, updateNote } from "@/api/challenges";
import { toApiError, type ApiError } from "@/lib/api-error";
import type { NoteKind, NoteResponse, UpdateNoteInput } from "@/lib/api/types";
import { applyNote } from "@/lib/challenge-cache";
import { sameSession } from "@/lib/session-end";

export type NoteFields = Readonly<{ title: string; kind: NoteKind; body: string }>;

/** `theirs` is the note as it now is, `base` the one the draft was made from. */
export type NoteConflict = Readonly<{ theirs: NoteResponse; base: NoteResponse }>;

export type SaveOutcome =
  | Readonly<{ status: "saved"; note: NoteResponse }>
  /** Nothing to save: nothing was sent. */
  | Readonly<{ status: "unchanged" }>
  | Readonly<{ status: "conflict"; conflict: NoteConflict }>
  | Readonly<{ status: "gone" }>
  | Readonly<{ status: "failed"; error: ApiError }>;

export type NoteDraft = Readonly<{
  fields: NoteFields;
  change: (patch: Partial<NoteFields>) => void;
  /** Something would be sent. */
  dirty: boolean;
  isSaving: boolean;
  /** Why the last save failed. Not for a conflict, nor for a deleted note. */
  error: ApiError | null;
  /** The note changed elsewhere, and the save wrote nothing. */
  conflict: NoteConflict | null;
  /** The note was deleted. `fields` can make another one. */
  gone: boolean;
  /** A later revision is known: a save would meet a conflict. */
  outdated: boolean;
  /** Never rejects. */
  save: () => Promise<SaveOutcome>;
  /** Out of a conflict: writes what was changed here over `theirs`, whose other fields stay. */
  keepMine: () => Promise<SaveOutcome>;
  /** Out of a conflict: drops the draft for `theirs`. */
  takeTheirs: () => void;
  /** Drops the draft for the note as it was last read. */
  reset: () => void;
}>;

type State = Readonly<{
  /** What the draft was made from. A note read again never replaces it. */
  base: NoteResponse;
  fields: NoteFields;
  isSaving: boolean;
  error: ApiError | null;
  conflict: NoteConflict | null;
  gone: boolean;
}>;

const CALM = { isSaving: false, error: null, conflict: null, gone: false } as const;
const fieldsOf = ({ title, kind, body }: NoteResponse): NoteFields => ({ title, kind, body });
const startFrom = (note: NoteResponse): State => ({ base: note, fields: fieldsOf(note), ...CALM });

/** The fields that differ, and only those. */
function changed({ fields, base }: State): Omit<UpdateNoteInput, "revision"> {
  return {
    ...(fields.title !== base.title && { title: fields.title }),
    ...(fields.kind !== base.kind && { kind: fields.kind }),
    ...(fields.body !== base.body && { body: fields.body }),
  };
}

const isEmpty = (patch: object) => Object.keys(patch).length === 0;

/** What was typed while `sent` was being saved stays; the rest is as the API wrote it. */
function afterSave(now: NoteFields, sent: NoteFields, saved: NoteResponse): NoteFields {
  return {
    title: now.title === sent.title ? saved.title : now.title,
    kind: now.kind === sent.kind ? saved.kind : now.kind,
    body: now.body === sent.body ? saved.body : now.body,
  };
}

/**
 * The note its author is editing. Nothing but `takeTheirs`, `reset` and the
 * author changes the draft: not an error, nor the note read again.
 *
 * Only the author may edit a note, so a conflict is with another tab or device
 * of theirs. Mount it with `key={note.id}`. The draft is in memory: a reload
 * loses it, and so does leaving the page.
 */
export function useNoteDraft(slug: string, challenge: string, note: NoteResponse): NoteDraft {
  const queryClient = useQueryClient();
  const [state, setState] = useState(() => startFrom(note));
  // As it will be at the next render: a save called in the same event as a change sends it.
  const latest = useRef(state);
  const update = (patch: Partial<State>) => {
    latest.current = { ...latest.current, ...patch };
    setState(latest.current);
  };
  const saving = useRef<Promise<SaveOutcome> | null>(null);
  const { base, fields, ...phase } = state;
  /** The last known: after a save, `note` may still be the one before. */
  const newest = note.id === base.id && note.revision < base.revision ? base : note;

  const write = async (revision: number): Promise<SaveOutcome> => {
    const before = latest.current;
    const isSameSession = sameSession();
    const target = { slug, challenge };
    const id = before.base.id;
    try {
      const saved = await updateNote(slug, challenge, id, { ...changed(before), revision });
      if (isSameSession()) void applyNote(queryClient, target, saved);
      update({ base: saved, fields: afterSave(latest.current.fields, before.fields, saved), ...CALM });
      return { status: "saved", note: saved };
    } catch (raw) {
      let error = toApiError(raw);
      if (error.code === "stale_revision") {
        try {
          // The refusal holds no note: this is what the other tab wrote.
          const theirs = await getNote(slug, challenge, id);
          if (isSameSession()) void applyNote(queryClient, target, theirs);
          const conflict = { theirs, base: before.base };
          update({ ...CALM, conflict });
          return { status: "conflict", conflict };
        } catch (again) {
          error = toApiError(again);
        }
      }
      if (error.code === "note_not_found") {
        // The note stays in the cache: without it, the page would close the draft.
        if (isSameSession()) {
          void queryClient.invalidateQueries({ queryKey: challengeKeys.notes(slug, challenge) });
        }
        update({ ...CALM, gone: true });
        return { status: "gone" };
      }
      // A conflict not settled yet is still there.
      update({ isSaving: false, error });
      return { status: "failed", error };
    }
  };

  /** One at a time: a second one from the same revision would be in conflict with the first. */
  const send = (revision: number): Promise<SaveOutcome> => {
    if (saving.current) return saving.current;
    if (isEmpty(changed(latest.current))) return Promise.resolve({ status: "unchanged" });
    update({ isSaving: true, error: null });
    const sent = write(revision).finally(() => {
      saving.current = null;
    });
    saving.current = sent;
    return sent;
  };

  const restart = (from: NoteResponse) => update(startFrom(from));

  return {
    fields,
    ...phase,
    dirty: !isEmpty(changed(state)),
    outdated: note.id === base.id && note.revision > base.revision,
    change: (patch) => update({ fields: { ...latest.current.fields, ...patch } }),
    save: () => send(latest.current.base.revision),
    keepMine: () => {
      const { conflict, base: from } = latest.current;
      // Nothing of ours is left to write over theirs.
      if (conflict && isEmpty(changed(latest.current))) restart(conflict.theirs);
      return send(conflict?.theirs.revision ?? from.revision);
    },
    takeTheirs: () => restart(latest.current.conflict?.theirs ?? newest),
    reset: () => restart(newest),
  };
}
