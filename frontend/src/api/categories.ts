// src/api/categories.ts
import { api } from "@/lib/api";
import type { CategoryResponse } from "@/lib/api/types";

export const categoryKeys = {
  /** `GET /categories`: the same for every workspace. */
  list: () => ["categories"] as const,
};

/** The categories a challenge may have, with the colour of each. */
export async function listCategories(): Promise<CategoryResponse[]> {
  const { data } = await api.get<CategoryResponse[]>("/categories");
  return data;
}
