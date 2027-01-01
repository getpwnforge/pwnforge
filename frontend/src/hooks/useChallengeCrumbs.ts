// src/hooks/useChallengeCrumbs.ts
import { useTranslation } from "react-i18next";

import { useCurrentWorkspace } from "@/hooks/useCurrentWorkspace";
import { ROUTES } from "@/lib/routes";

/**
 * The crumbs of the challenge pages, for `PageChrome`: the workspace, the
 * list, and the challenge once it has loaded.
 */
export function useChallengeCrumbs(challenge?: { name: string }): { label: string; to?: string }[] {
  const { t } = useTranslation("challenges");
  const { name, slug } = useCurrentWorkspace();
  const list = { label: t("list.title"), to: ROUTES.challenges(slug) };
  return [
    { label: name, to: ROUTES.workspace(slug) },
    ...(challenge ? [list, { label: challenge.name }] : [{ label: list.label }]),
  ];
}
