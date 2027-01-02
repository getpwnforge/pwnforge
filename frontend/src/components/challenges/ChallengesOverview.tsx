import { useTranslation } from "react-i18next";
import { Link } from "react-router";

import { useCategories } from "@/hooks/useTags";
import type { CategoryCounts, ChallengeCounts, ChallengeStatus } from "@/lib/api/types";
import { categoryColor, totalOf } from "@/lib/challenge-display";
import { ROUTES } from "@/lib/routes";

/** What a team looks at first, then what is left. */
const STATUSES = ["solved", "in_progress", "blocked", "todo"] as const satisfies readonly ChallengeStatus[];

const TILE = "rounded-lg border border-border bg-bg-elev outline-none hover:border-border-strong focus-visible:ring-2 focus-visible:ring-ring";

type Props = Readonly<{
  slug: string;
  counts: ChallengeCounts;
  categoryCounts: readonly CategoryCounts[];
}>;

/** Where the workspace stands. Each figure leads to the challenges it counts. */
export function ChallengesOverview({ slug, counts, categoryCounts }: Props) {
  const { t } = useTranslation(["workspaces", "challenges"]);
  const { data: categories = [] } = useCategories();
  const total = totalOf(counts);
  const challenges = ROUTES.challenges(slug);
  // In the order of the instance. One it does not list comes last.
  const rank = (name: string) => {
    const at = categories.findIndex((category) => category.slug === name);
    return at === -1 ? categories.length : at;
  };
  const rows = [...categoryCounts].sort((a, b) => rank(a.category) - rank(b.category));

  return (
    <div className="flex flex-col gap-4">
      <div className="grid grid-cols-2 gap-4 lg:grid-cols-4">
        {STATUSES.map((status) => (
          <Link key={status} to={{ pathname: challenges, search: `?status=${status}` }} className={`${TILE} p-4`}>
            <span className="text-xs text-text-muted">{t(`workspaces:dashboard.status.${status}`)}</span>
            <span className="mt-1 block text-stat font-semibold tabular-nums text-text">
              {counts[status]}
              {status === "solved" ? <span className="ml-1.5 text-sm font-normal text-text-muted">/ {total}</span> : null}
            </span>
            {status === "solved" ? <Bar share={counts.solved / total} color="var(--color-success)" /> : null}
          </Link>
        ))}
      </div>

      <section aria-labelledby="ws-progress-title" className="rounded-lg border border-border bg-bg-elev p-4">
        <h2 id="ws-progress-title" className="text-sm font-semibold text-text">
          {t("workspaces:dashboard.byCategory")}
        </h2>
        <ul className="mt-3 grid gap-x-8 gap-y-1 sm:grid-cols-2">
          {rows.map(({ category, solved, total: all }) => {
            const color = categoryColor(categories, category);
            return (
              <li key={category}>
                <Link
                  to={{ pathname: challenges, search: `?category=${encodeURIComponent(category)}` }}
                  className="-mx-2 block rounded-md px-2 py-1.5 outline-none hover:bg-surface focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <span className="flex justify-between text-xs">
                    <span className="text-text">{t(`challenges:categories.${category}`, { defaultValue: category })}</span>
                    <span className="tabular-nums text-text-muted">
                      {solved}/{all}
                    </span>
                  </span>
                  <Bar share={solved / all} color={color ? `var(--color-ws-${color})` : "var(--color-text-muted)"} />
                </Link>
              </li>
            );
          })}
        </ul>
      </section>
    </div>
  );
}

/** Decoration: the figures beside it say the same. */
function Bar({ share, color }: Readonly<{ share: number; color: string }>) {
  return (
    <span aria-hidden className="mt-1.5 block h-1 overflow-hidden rounded-full bg-surface-2">
      <span className="block h-full rounded-full" style={{ width: `${share * 100}%`, background: color }} />
    </span>
  );
}
