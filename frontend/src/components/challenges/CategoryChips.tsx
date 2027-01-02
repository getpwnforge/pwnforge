import { useTranslation } from "react-i18next";

import { Toggle } from "@/components/ui/toggle";
import { useCategories } from "@/hooks/useTags";
import type { CategoryCounts } from "@/lib/api/types";
import { categoryColor } from "@/lib/challenge-display";
import { toggled } from "@/lib/challenge-filters";

// A pill, inverted when it is on. The pairs with hover keep the Toggle's own hover colours out.
const CHIP =
  "rounded-full border-border bg-surface px-3 text-xs text-text-muted aria-pressed:bg-text data-[state=on]:bg-text data-[state=on]:text-bg data-[state=on]:hover:bg-text/90 data-[state=on]:hover:text-bg";

type Props = Readonly<{
  /** Of the whole workspace, whatever the filters. Absent until the list has loaded. */
  counts: readonly CategoryCounts[] | undefined;
  selected: readonly string[];
  onChange: (categories: string[]) => void;
}>;

export function CategoryChips({ counts, selected, onChange }: Props) {
  const { t } = useTranslation(["challenges"]);
  const { data: categories = [] } = useCategories();
  const byCategory = new Map(counts?.map((count) => [count.category, count]));
  const total = counts?.reduce((sum, count) => sum + count.total, 0);
  const known = categories.map(({ slug }) => slug);
  const slugs = [
    ...known.filter((slug) => !counts || byCategory.has(slug) || selected.includes(slug)),
    // In the address but not on this instance: still there to be taken out.
    ...selected.filter((slug) => !known.includes(slug)),
  ];

  return (
    <fieldset className="flex flex-wrap gap-1.5">
      <legend className="sr-only">{t("challenges:filters.category")}</legend>
      <Toggle
        variant="outline"
        size="sm"
        className={CHIP}
        pressed={selected.length === 0}
        onPressedChange={() => onChange([])}
      >
        {t("challenges:filters.allFeminine")}
        {total === undefined ? null : <span className="tabular-nums opacity-70">{total}</span>}
      </Toggle>
      {slugs.map((slug) => {
        const count = byCategory.get(slug);
        const color = categoryColor(categories, slug);
        return (
          <Toggle
            key={slug}
            variant="outline"
            size="sm"
            className={CHIP}
            pressed={selected.includes(slug)}
            onPressedChange={() => onChange(toggled(selected, slug))}
          >
            {color ? (
              <span aria-hidden className="size-1.5 rounded-full" style={{ background: `var(--color-ws-${color})` }} />
            ) : null}
            {t(`challenges:categories.${slug}`, { defaultValue: slug })}
            {count ? (
              <span className="tabular-nums opacity-70">
                {count.solved}/{count.total}
              </span>
            ) : null}
          </Toggle>
        );
      })}
    </fieldset>
  );
}
