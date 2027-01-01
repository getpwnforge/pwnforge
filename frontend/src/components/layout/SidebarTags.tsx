import { useTranslation } from "react-i18next";
import { Link } from "react-router";

import { SidebarGroup, SidebarGroupLabel } from "@/components/ui/sidebar";
import { Tag } from "@/components/ui/tag";
import { useTags } from "@/hooks/useTags";
import { ROUTES } from "@/lib/routes";

const MAX_TAGS = 8;

/**
 * The first tags the workspace made, by name: the API does not say how much
 * each is used. Each leads to the challenges that carry it. The tags of the
 * instance are in the filters of the list.
 */
export function SidebarTags({ slug, onNavigate }: Readonly<{ slug: string; onNavigate?: () => void }>) {
  const { t } = useTranslation("nav");
  const { data = [] } = useTags(slug);
  const tags = data
    .filter((tag) => !tag.is_system)
    .sort((a, b) => a.slug.localeCompare(b.slug))
    .slice(0, MAX_TAGS);
  if (tags.length === 0) return null;

  return (
    <SidebarGroup>
      <SidebarGroupLabel className="uppercase">{t("sections.tags")}</SidebarGroupLabel>
      <ul className="flex flex-wrap gap-1 px-2" aria-label={t("sections.tags")}>
        {tags.map((tag) => (
          <li key={tag.id} className="max-w-full">
            <Tag asChild className="max-w-full text-xs">
              <Link to={ROUTES.challengesWithTag(slug, tag.id)} onClick={onNavigate}>
                <span className="truncate">{tag.slug}</span>
              </Link>
            </Tag>
          </li>
        ))}
      </ul>
    </SidebarGroup>
  );
}
