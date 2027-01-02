import { PlusIcon, XIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

import { Button } from "@/components/ui/button";
import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { UserAvatar } from "@/components/ui/user-avatar";
import { useAssign, useUnassign } from "@/hooks/useOptimisticChallenge";
import { useWorkspaceMembers } from "@/hooks/useWorkspaces";
import { apiErrorKey } from "@/lib/api-error";
import type { ChallengeAssignee, Person } from "@/lib/api/types";
import type { ChallengeTarget } from "@/lib/challenge-cache";
import { toAvatar } from "@/lib/challenge-display";

type Props = Readonly<{
  target: ChallengeTarget;
  assignees: readonly ChallengeAssignee[];
  canAssign: boolean;
}>;

/** Who works on the challenge. A change shows at once and is taken back if the API refuses it. */
export function AssigneePicker({ target, assignees, canAssign }: Props) {
  const { t } = useTranslation(["challenges", "errors"]);
  const members = useWorkspaceMembers(canAssign ? target.slug : undefined);
  const assign = useAssign();
  const unassign = useUnassign();
  const [open, setOpen] = useState(false);
  const onError = (error: Error) => toast.error(t(apiErrorKey(error)));

  const assigned = new Set(assignees.map(({ user_id }) => user_id));
  // The API assigns no Viewer.
  const others = (members.data ?? []).filter(({ user_id, role }) => role !== "viewer" && !assigned.has(user_id));
  const add = (person: Person) => {
    assign.mutate({ ...target, person }, { onError });
    setOpen(false);
  };

  return (
    <div className="flex flex-col gap-1.5">
      {assignees.length === 0 ? (
        <p className="text-sm text-text-muted">{t("challenges:detail.nobody")}</p>
      ) : (
        <ul className="flex flex-col gap-1">
          {assignees.map((person) => {
            const { name, src } = toAvatar(person);
            return (
              <li key={person.user_id} className="flex items-center gap-2">
                <UserAvatar name={name} src={src} size="sm" />
                <span className="min-w-0 flex-1 truncate text-sm text-text">{name}</span>
                {canAssign ? (
                  <Button
                    variant="ghost"
                    size="icon-xs"
                    aria-label={t("challenges:detail.unassign", { name })}
                    onClick={() => unassign.mutate({ ...target, userId: person.user_id }, { onError })}
                  >
                    <XIcon aria-hidden />
                  </Button>
                ) : null}
              </li>
            );
          })}
        </ul>
      )}
      {canAssign ? (
        <Popover open={open} onOpenChange={setOpen}>
          <PopoverTrigger asChild>
            <Button variant="ghost" size="sm" className="self-start" disabled={others.length === 0}>
              <PlusIcon aria-hidden />
              {t("challenges:detail.assign")}
            </Button>
          </PopoverTrigger>
          <PopoverContent align="start" className="w-64 p-0">
            <Command>
              <CommandInput placeholder={t("challenges:detail.searchMember")} />
              <CommandList>
                <CommandEmpty>{t("challenges:detail.noMember")}</CommandEmpty>
                {others.map((person) => {
                  const { name, src } = toAvatar(person);
                  return (
                    <CommandItem
                      key={person.user_id}
                      value={`${name} ${person.handle}`}
                      onSelect={() => add(person)}
                    >
                      <UserAvatar name={name} src={src} size="sm" />
                      <span className="truncate">{name}</span>
                      <span className="truncate font-mono text-xs text-text-muted">@{person.handle}</span>
                    </CommandItem>
                  );
                })}
              </CommandList>
            </Command>
          </PopoverContent>
        </Popover>
      ) : null}
    </div>
  );
}
