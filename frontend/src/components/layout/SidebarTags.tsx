import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { ChevronUpIcon } from "lucide-react";

import { tagVariants } from "@/components/ui/tag-variants";
import { cn } from "@/lib/utils";
import { SidebarGroup, SidebarGroupLabel } from "@/components/ui/sidebar";
import { Tag } from "@/components/ui/tag";
import { useTags } from "@/hooks/useTags";
import { ROUTES } from "@/lib/routes";

const MAX_TAGS = 8;

/**
 * The first tags by name, those of the workspace before those of the instance,
 * which have their own colour. Each leads to the challenges that carry it, and
 * "+N" shows the others in place.
 */
export function SidebarTags({ slug, onNavigate }: Readonly<{ slug: string; onNavigate?: () => void }>) {
  const { t } = useTranslation("nav");
  const { data = [] } = useTags(slug);
  const [expanded, setExpanded] = useState(false);
  if (data.length === 0) return null;
  const sorted = [...data].sort(
    (a, b) => Number(a.is_system) - Number(b.is_system) || a.slug.localeCompare(b.slug),
  );
  const tags = expanded ? sorted : sorted.slice(0, MAX_TAGS);
  const more = sorted.length - MAX_TAGS;

  return (
    <SidebarGroup>
      <SidebarGroupLabel className="uppercase">{t("sections.tags")}</SidebarGroupLabel>
      <ul className="flex max-h-60 flex-wrap gap-1 overflow-y-auto px-2" aria-label={t("sections.tags")}>
        {tags.map((tag) => (
          <li key={tag.id} className="max-w-full">
            <Tag asChild variant={tag.is_system ? "system" : "custom"} className="max-w-full text-xs">
              <Link to={ROUTES.challengesWithTag(slug, tag.id)} onClick={onNavigate}>
                <span className="truncate">{tag.slug}</span>
              </Link>
            </Tag>
          </li>
        ))}
        {more > 0 ? (
          <li className={cn(expanded && "w-full")}>
            <button
              type="button"
              aria-expanded={expanded}
              aria-label={expanded ? undefined : t("moreTags", { count: more })}
              onClick={() => setExpanded(!expanded)}
              className={cn(
                // An action, not a tag: no background once the list is open.
                expanded ? "mt-1 inline-flex items-center gap-1 text-text-muted" : tagVariants(),
                "cursor-pointer text-xs hover:text-text",
              )}
            >
              {expanded ? (
                <>
                  <ChevronUpIcon aria-hidden className="size-3" />
                  {t("lessTags")}
                </>
              ) : (
                `+${more}`
              )}
            </button>
          </li>
        ) : null}
      </ul>
    </SidebarGroup>
  );
}
