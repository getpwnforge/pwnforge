import { PlusIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { toast } from "sonner";

import { Button } from "@/components/ui/button";
import { Command, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tag } from "@/components/ui/tag";
import { useCreateTag, useTags } from "@/hooks/useTags";
import { apiErrorKey } from "@/lib/api-error";
import type { TagResponse } from "@/lib/api/types";
import { toggled } from "@/lib/challenge-filters";
import { ROUTES } from "@/lib/routes";

/** As `MAX_TAGS_PER_CHALLENGE` and `MAX_TAGS_PER_NOTE` in the backend. */
const TAGS_MAX = 20;

type Props = Readonly<{
  slug: string;
  tags: readonly TagResponse[];
  canEdit: boolean;
  saving: boolean;
  onSave: (tagIds: string[]) => void;
  /** Each tag leads to the challenges that carry it. Not for a note: the list does not look at theirs. */
  linked?: boolean;
}>;

/** The tags of a challenge or a note: those of the workspace to pick from, or a new one to make. */
export function TagPicker({ slug, tags, canEdit, saving, onSave, linked = false }: Props) {
  const { t } = useTranslation(["challenges", "errors"]);
  const { data: known = [] } = useTags(slug);
  const createTag = useCreateTag();
  const [search, setSearch] = useState("");
  const name = search.trim();
  const ids = tags.map(({ id }) => id);
  const full = ids.length >= TAGS_MAX;
  // The whole set is sent each time: a second click must wait for the answer to the first.
  const busy = saving || createTag.isPending;

  const create = () =>
    createTag.mutate(
      { slug, name },
      {
        onSuccess: (tag) => {
          setSearch("");
          onSave([...ids, tag.id]);
        },
        onError: (error) => toast.error(t(apiErrorKey(error))),
      },
    );

  return (
    <div className="flex flex-wrap items-center gap-1">
      {tags.map((tag) => (
        <Tag key={tag.id} asChild={linked} variant={tag.is_system ? "system" : "custom"} className="max-w-full">
          {linked ? (
            <Link to={ROUTES.challengesWithTag(slug, tag.id)}>
              <span className="truncate">{tag.slug}</span>
            </Link>
          ) : (
            <span className="truncate">{tag.slug}</span>
          )}
        </Tag>
      ))}
      {tags.length === 0 && !canEdit ? (
        <span className="text-sm text-text-muted">{t("challenges:detail.noTags")}</span>
      ) : null}
      {canEdit ? (
        <Popover onOpenChange={() => setSearch("")}>
          <PopoverTrigger asChild>
            <Button variant="ghost" size="sm">
              <PlusIcon aria-hidden />
              {t("challenges:detail.editTags")}
            </Button>
          </PopoverTrigger>
          <PopoverContent align="start" className="w-64 p-0">
            <Command>
              <CommandInput
                value={search}
                onValueChange={setSearch}
                placeholder={t("challenges:detail.searchTag")}
              />
              <CommandList>
                {known.map((tag) => {
                  const checked = ids.includes(tag.id);
                  return (
                    <CommandItem
                      key={tag.id}
                      value={tag.slug}
                      data-checked={checked}
                      disabled={busy || (full && !checked)}
                      onSelect={() => onSave(toggled(ids, tag.id))}
                    >
                      <span className="min-w-0 flex-1 truncate font-mono text-xs">{tag.slug}</span>
                      {checked ? <span className="sr-only">{t("challenges:detail.tagOn")}</span> : null}
                    </CommandItem>
                  );
                })}
                {name && !known.some(({ slug }) => slug === name.toLowerCase()) ? (
                  <CommandItem forceMount value={`new:${name}`} disabled={busy || full} onSelect={create}>
                    <PlusIcon aria-hidden />
                    <span className="truncate">{t("challenges:detail.createTag", { name })}</span>
                  </CommandItem>
                ) : null}
              </CommandList>
            </Command>
            {full ? (
              <p className="border-t border-border px-2 py-1.5 text-xs text-text-muted">
                {t("errors:api.too_many_tags")}
              </p>
            ) : null}
          </PopoverContent>
        </Popover>
      ) : null}
    </div>
  );
}
