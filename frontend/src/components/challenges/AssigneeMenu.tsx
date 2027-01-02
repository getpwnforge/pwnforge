import { ChevronDownIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useAuth } from "@/hooks/useAuth";
import { useWorkspaceMembers } from "@/hooks/useWorkspaces";
import { displayName } from "@/lib/display-name";

/** A radio item needs a value, and `null` is not one. */
const ANYONE = "all";

type Props = Readonly<{
  slug: string;
  value: string | null;
  onChange: (assignee: string | null) => void;
}>;

export function AssigneeMenu({ slug, value, onChange }: Props) {
  const { t } = useTranslation(["challenges"]);
  const { user } = useAuth();
  const members = useWorkspaceMembers(slug);

  const options = [
    { value: ANYONE, label: t("challenges:filters.all") },
    { value: "me", label: t("challenges:filters.me") },
    { value: "none", label: t("challenges:filters.nobody") },
    ...(members.data ?? [])
      .filter((member) => member.user_id !== user?.id)
      .map((member) => ({ value: member.user_id, label: displayName(member) })),
  ];
  const current = value ?? ANYONE;
  // Someone who left, or my own id in a shared link: still shown, still removable.
  if (members.isSuccess && !options.some((option) => option.value === current)) {
    options.push({ value: current, label: t(current === user?.id ? "challenges:filters.me" : "challenges:filters.formerMember") });
  }
  const label = options.find((option) => option.value === current)?.label;

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm">
          {t("challenges:filters.assignee")}
          {value && label ? <span className="max-w-32 truncate text-text">{label}</span> : null}
          <ChevronDownIcon aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent className="w-56">
        <DropdownMenuRadioGroup value={current} onValueChange={(next) => onChange(next === ANYONE ? null : next)}>
          {options.map((option) => (
            <DropdownMenuRadioItem key={option.value} value={option.value}>
              <span className="truncate">{option.label}</span>
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
