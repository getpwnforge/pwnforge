// src/api/tags.ts
import { segment } from "@/api/paths";
import { workspaceKeys } from "@/api/workspaces";
import { api } from "@/lib/api";
import type { TagResponse } from "@/lib/api/types";

export const tagKeys = {
  /** `GET /workspaces/{slug}/tags`. */
  list: (slug: string) => [...workspaceKeys.detail(slug), "tags"] as const,
};

/** The tags of the instance and those of the workspace, the former with `is_system`. */
export async function listTags(slug: string): Promise<TagResponse[]> {
  const { data } = await api.get<TagResponse[]>(`/workspaces/${segment(slug)}/tags`);
  return data;
}
