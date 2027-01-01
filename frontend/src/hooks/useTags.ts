// src/hooks/useTags.ts
import { skipToken, useQuery } from "@tanstack/react-query";

import { categoryKeys, listCategories } from "@/api/categories";
import { listTags, tagKeys } from "@/api/tags";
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
