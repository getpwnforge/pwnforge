// src/hooks/useUploads.ts
import { useCallback } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useShallow } from "zustand/react/shallow";

import { useAttachments } from "@/hooks/useChallenges";
import { useWorkspaceStorage } from "@/hooks/useWorkspaces";
import { addUploads, cancelUpload, dismissUpload, retryUpload, useUploadStore, type Upload } from "@/stores/uploads";

export type Uploads = Readonly<{
  /** Those of this challenge, in the order they were added, the ones that are over included. */
  uploads: readonly Upload[];
  add: (files: readonly File[]) => void;
  /** Stops one that is not over. */
  cancel: (id: string) => void;
  /** Sends one that failed again. */
  retry: (id: string) => void;
  /** Takes one out of the list. */
  dismiss: (id: string) => void;
}>;

/**
 * The files being sent to a challenge, two at a time for the whole tab. They
 * go on when the page is left. At each end, the files, the challenge, its
 * history, the lists and the space are stale.
 */
export function useUploads(slug: string, challenge: string): Uploads {
  const queryClient = useQueryClient();
  // Read ahead, for a file there is no room for to be refused before it is sent.
  useWorkspaceStorage(slug);
  useAttachments(slug, challenge);
  const uploads = useUploadStore(
    useShallow((state) =>
      state.uploads.filter((upload) => upload.slug === slug && upload.challenge === challenge),
    ),
  );
  const add = useCallback(
    (files: readonly File[]) => addUploads({ slug, challenge }, files, queryClient),
    [slug, challenge, queryClient],
  );
  return { uploads, add, cancel: cancelUpload, retry: retryUpload, dismiss: dismissUpload };
}
