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

/** A new tag of the workspace. The API makes a slug of `name`, and keeps only that. */
export async function createTag(slug: string, name: string): Promise<TagResponse> {
  const { data } = await api.post<TagResponse>(`/workspaces/${segment(slug)}/tags`, { name });
  return data;
}

/** Everything that carries the tag shows its new name. */
export async function renameTag(slug: string, id: string, name: string): Promise<TagResponse> {
  const { data } = await api.patch<TagResponse>(`/workspaces/${segment(slug)}/tags/${segment(id)}`, { name });
  return data;
}

/** Takes the tag off everything that carries it. */
export async function deleteTag(slug: string, id: string): Promise<void> {
  await api.delete(`/workspaces/${segment(slug)}/tags/${segment(id)}`);
}
