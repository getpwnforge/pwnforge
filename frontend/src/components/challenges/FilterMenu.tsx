import { ChevronDownIcon } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { toggled } from "@/lib/challenge-filters";

// Checking a box keeps the menu open, so several can be checked in a row.
const stayOpen = (event: Event) => event.preventDefault();

type Props<T extends string> = Readonly<{
  label: string;
  options: readonly { value: T; label: string }[];
  selected: readonly T[];
  onChange: (next: T[]) => void;
  /** The most the API takes: past it, only what is checked can change. */
  max?: number;
}>;

/** One filter with several choices: status, difficulty, tags. */
export function FilterMenu<T extends string>({ label, options, selected, onChange, max = Infinity }: Props<T>) {
  const full = selected.length >= max;

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm" disabled={options.length === 0}>
          {label}
          {selected.length > 0 ? <Badge>{selected.length}</Badge> : null}
          <ChevronDownIcon aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent className="w-56">
        {options.map((option) => {
          const checked = selected.includes(option.value);
          return (
            <DropdownMenuCheckboxItem
              key={option.value}
              checked={checked}
              disabled={full && !checked}
              onCheckedChange={() => onChange(toggled(selected, option.value))}
              onSelect={stayOpen}
            >
              <span className="truncate">{option.label}</span>
            </DropdownMenuCheckboxItem>
          );
        })}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
