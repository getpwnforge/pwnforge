import { ArrowDownUpIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { CHALLENGE_SORTS, SORT_ORDERS, type ChallengeFilters } from "@/lib/challenge-filters";

type Sorting = Pick<ChallengeFilters, "sort" | "order">;

export function SortMenu({ sort, order, onChange }: Readonly<Sorting & { onChange: (patch: Partial<Sorting>) => void }>) {
  const { t } = useTranslation(["challenges"]);

  // The menu gives back a string: look it up rather than cast it.
  const pickSort = (next: string) => {
    const known = CHALLENGE_SORTS.find((value) => value === next);
    if (known) onChange({ sort: known });
  };
  const pickOrder = (next: string) => {
    const known = SORT_ORDERS.find((value) => value === next);
    if (known) onChange({ order: known });
  };

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm">
          <ArrowDownUpIcon aria-hidden />
          {t(`challenges:sort.${sort}`)}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-56">
        <DropdownMenuRadioGroup value={sort} onValueChange={pickSort}>
          {CHALLENGE_SORTS.map((value) => (
            <DropdownMenuRadioItem key={value} value={value}>
              {t(`challenges:sort.${value}`)}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
        <DropdownMenuSeparator />
        <DropdownMenuRadioGroup value={order} onValueChange={pickOrder}>
          {SORT_ORDERS.map((value) => (
            <DropdownMenuRadioItem key={value} value={value}>
              {t(`challenges:sort.${value}`)}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
