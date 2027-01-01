// src/hooks/useTags.ts
import { skipToken, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";

import { categoryKeys, listCategories } from "@/api/categories";
import { challengeKeys } from "@/api/challenges";
import { createTag, deleteTag, listTags, renameTag, tagKeys } from "@/api/tags";
import { useMutation } from "@/hooks/useMutation";
import { retryUnlessNotFound } from "@/lib/query-client";

/** The tags a challenge or a note of the workspace may have. */
export function useTags(slug: string | undefined) {
  return useQuery({
    queryKey: tagKeys.list(slug ?? ""),
    queryFn: slug ? () => listTags(slug) : skipToken,
    retry: retryUnlessNotFound,
  });
}

/** The categories of the instance. Nobody edits them: an hour is soon enough to ask again. */
export function useCategories() {
  return useQuery({
    queryKey: categoryKeys.list(),
    queryFn: listCategories,
    staleTime: 60 * 60_000,
  });
}

/** The tags of the workspace are stale. */
export function useCreateTag() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, name }: { slug: string; name: string }) => createTag(slug, name),
    onSuccess: (_answer, { slug }) => queryClient.invalidateQueries({ queryKey: tagKeys.list(slug) }),
  });
}

/** The tags, and every challenge and note of the workspace, which carry them. */
function refreshTagged(queryClient: QueryClient, slug: string) {
  return Promise.all([
    queryClient.invalidateQueries({ queryKey: tagKeys.list(slug) }),
    queryClient.invalidateQueries({ queryKey: challengeKeys.all(slug) }),
  ]);
}

/** The tags, the challenges and the notes of the workspace are stale. */
export function useRenameTag() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, id, name }: { slug: string; id: string; name: string }) => renameTag(slug, id, name),
    onSuccess: (_answer, { slug }) => refreshTagged(queryClient, slug),
  });
}

/** The tags, the challenges and the notes of the workspace are stale. */
export function useDeleteTag() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ slug, id }: { slug: string; id: string }) => deleteTag(slug, id),
    onSuccess: (_answer, { slug }) => refreshTagged(queryClient, slug),
  });
}
