// src/hooks/useChallengeWrites.ts
import { useQueryClient } from "@tanstack/react-query";

import {
  challengeKeys,
  createChallenge,
  createNote,
  deleteAttachment,
  deleteChallenge,
  deleteNote,
  downloadAttachment,
  setChallengeTags,
  setNoteTags,
  unsolveChallenge,
  updateChallenge,
} from "@/api/challenges";
import { workspaceKeys } from "@/api/workspaces";
import { useMutation } from "@/hooks/useMutation";
import type {
  AttachmentResponse,
  CreateChallengeInput,
  CreateNoteInput,
  UpdateChallengeInput,
} from "@/lib/api/types";
import {
  applyChallenge,
  applyNote,
  refreshChallenge,
  refreshFiles,
  type ChallengeTarget,
} from "@/lib/challenge-cache";
import { flagChanged } from "@/lib/flag-change";
import { saveFile } from "@/lib/save-file";
import { withStallLimit } from "@/lib/transfer";

// The writes on a challenge, its notes and its files. The status and the
// assignees are in `useOptimisticChallenge`.

/** Sets the new challenge's detail from the answer; the lists are stale. */
export function useCreateChallenge() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, body }: { slug: string; body: CreateChallengeInput }) => createChallenge(slug, body),
    onSuccess: (answer, { slug }) => applyChallenge(queryClient, slug, answer),
  });
}

/** Sets the detail from the answer; the lists and the history are stale. */
export function useUpdateChallenge() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge, patch }: ChallengeTarget & { patch: UpdateChallengeInput }) =>
      updateChallenge(slug, challenge, patch),
    onSuccess: (answer, { slug }) => applyChallenge(queryClient, slug, answer),
  });
}

/** Removes the detail with its notes, files and history; the lists and the space are stale. */
export function useDeleteChallenge() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge }: ChallengeTarget) => deleteChallenge(slug, challenge),
    onSuccess: (_answer, { slug, challenge }) => {
      queryClient.removeQueries({ queryKey: challengeKeys.detail(slug, challenge) });
      return Promise.all([
        queryClient.invalidateQueries({ queryKey: challengeKeys.lists(slug) }),
        queryClient.invalidateQueries({ queryKey: workspaceKeys.storage(slug) }),
      ]);
    },
  });
}

/** Hides the flag where it is shown. Sets the detail from the answer; the lists and the history are stale. */
export function useUnsolveChallenge() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge }: ChallengeTarget) => unsolveChallenge(slug, challenge),
    onSuccess: (answer, { slug, challenge }) => {
      flagChanged({ slug, challenge });
      return applyChallenge(queryClient, slug, answer);
    },
  });
}

/** Sets the detail from the answer; the lists and the history are stale. */
export function useSetChallengeTags() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge, tagIds }: ChallengeTarget & { tagIds: readonly string[] }) =>
      setChallengeTags(slug, challenge, tagIds),
    onSuccess: (answer, { slug }) => applyChallenge(queryClient, slug, answer),
  });
}

/** Sets the note from the answer; the notes, the challenge, its history and the lists are stale. */
export function useCreateNote() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge, body }: ChallengeTarget & { body: CreateNoteInput }) =>
      createNote(slug, challenge, body),
    onSuccess: (answer, { slug, challenge }) =>
      Promise.all([
        applyNote(queryClient, { slug, challenge }, answer),
        refreshChallenge(queryClient, { slug, challenge }),
      ]),
  });
}

/** Removes the note; the notes, the challenge, its history and the lists are stale. */
export function useDeleteNote() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge, id }: ChallengeTarget & { id: string }) => deleteNote(slug, challenge, id),
    onSuccess: (_answer, { slug, challenge, id }) => {
      queryClient.removeQueries({ queryKey: challengeKeys.note(slug, challenge, id) });
      return Promise.all([
        queryClient.invalidateQueries({ queryKey: challengeKeys.notes(slug, challenge) }),
        refreshChallenge(queryClient, { slug, challenge }),
      ]);
    },
  });
}

/** Sets the note from the answer; the notes are stale. */
export function useSetNoteTags() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge, id, tagIds }: ChallengeTarget & { id: string; tagIds: readonly string[] }) =>
      setNoteTags(slug, challenge, id, tagIds),
    onSuccess: (answer, { slug, challenge }) => applyNote(queryClient, { slug, challenge }, answer),
  });
}

/** The files, the challenge, its history, the lists and the space are stale. */
export function useDeleteAttachment() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, challenge, id }: ChallengeTarget & { id: string }) =>
      deleteAttachment(slug, challenge, id),
    onSuccess: (_answer, { slug, challenge }) => refreshFiles(queryClient, { slug, challenge }),
  });
}

/**
 * Downloads a file, then has the browser save it: a link would show the JSON of
 * a refusal instead. Pending until the last byte. One that stops moving for a
 * minute fails as `transfer_stalled`. The cache does not change, nor hold the file.
 */
export function useDownloadAttachment() {
  return useMutation({
    mutationFn: async ({
      slug,
      challenge,
      file,
    }: ChallengeTarget & { file: Pick<AttachmentResponse, "id" | "filename"> }) => {
      saveFile(await withStallLimit((wire) => downloadAttachment(slug, challenge, file.id, wire)), file.filename);
    },
  });
}
