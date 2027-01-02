import { PencilIcon, PlusIcon, SearchIcon, Trash2Icon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { toast } from "sonner";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { FormError } from "@/components/common/FormError";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { Skeleton } from "@/components/ui/skeleton";
import { Tag } from "@/components/ui/tag";
import { useChallengeRights } from "@/hooks/useChallengeRights";
import { useCreateTag, useDeleteTag, useRenameTag, useTags } from "@/hooks/useTags";
import { apiErrorKey } from "@/lib/api-error";
import type { TagResponse, WorkspaceResponse } from "@/lib/api/types";
import { ROUTES } from "@/lib/routes";

/** The tags of the workspace: a Member makes them, an Admin renames and deletes them. */
export function WorkspaceTagsSection({ workspace }: Readonly<{ workspace: WorkspaceResponse }>) {
  const { t } = useTranslation(["workspaces"]);
  const { slug } = workspace;
  const rights = useChallengeRights(workspace);
  const list = useTags(slug);
  const [search, setSearch] = useState("");
  const tags = list.data ?? [];
  const shown = tags.filter((tag) => tag.slug.includes(search.trim().toLowerCase()));

  return (
    <div className="flex flex-col gap-5">
      <p className="text-sm text-text-muted">{t("workspaces:settings.tags.intro")}</p>
      {rights.createTag.allowed ? <NewTag slug={slug} /> : null}
      {list.isError ? <FormError error={list.error} /> : null}
      {list.isPending ? <Skeleton aria-busy className="h-40" /> : null}

      {tags.length > 0 ? (
        <section aria-labelledby="ws-tags-title" className="rounded-lg border border-border bg-bg-elev">
          <div className="flex flex-wrap items-center gap-2 border-b border-border px-3.5 py-2.5">
            <h2 id="ws-tags-title" className="flex-1 text-sm font-semibold text-text">
              {t("workspaces:settings.tags.title")}
              <span className="ml-1.5 font-normal tabular-nums text-text-muted">{tags.length}</span>
            </h2>
            <InputGroup className="w-full sm:max-w-56">
              <InputGroupAddon>
                <SearchIcon aria-hidden />
              </InputGroupAddon>
              <InputGroupInput
                type="search"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder={t("workspaces:settings.tags.search")}
                aria-label={t("workspaces:settings.tags.search")}
              />
            </InputGroup>
          </div>
          <ul className="divide-y divide-border">
            {shown.map((tag) => (
              <TagRow key={tag.id} slug={slug} tag={tag} canChange={rights.tag(tag).allowed} />
            ))}
          </ul>
          {shown.length === 0 ? (
            <p className="py-6 text-center text-sm text-text-muted">{t("workspaces:settings.tags.noMatch")}</p>
          ) : null}
        </section>
      ) : null}
      {list.isSuccess && tags.length === 0 ? (
        <p className="text-sm text-text-muted">{t("workspaces:settings.tags.empty")}</p>
      ) : null}
    </div>
  );
}

function NewTag({ slug }: Readonly<{ slug: string }>) {
  const { t } = useTranslation(["workspaces"]);
  const create = useCreateTag();
  const [name, setName] = useState("");

  return (
    <form
      noValidate
      className="flex flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        create.mutate(
          { slug, name },
          {
            // The API may have written it another way: say which.
            onSuccess: (tag) => {
              setName("");
              toast.success(t("workspaces:settings.tags.created", { tag: tag.slug }));
            },
          },
        );
      }}
    >
      {create.error ? <FormError error={create.error} /> : null}
      <div className="flex gap-2">
        <Input
          autoComplete="off"
          value={name}
          onChange={(event) => setName(event.target.value)}
          placeholder={t("workspaces:settings.tags.newPlaceholder")}
          aria-label={t("workspaces:settings.tags.new")}
          className="max-w-64"
        />
        <Button type="submit" variant="secondary" disabled={create.isPending || name.trim() === ""}>
          <PlusIcon aria-hidden />
          {t("workspaces:settings.tags.new")}
        </Button>
      </div>
    </form>
  );
}

type RowProps = Readonly<{ slug: string; tag: TagResponse; canChange: boolean }>;

function TagRow({ slug, tag, canChange }: RowProps) {
  const { t } = useTranslation(["workspaces", "common", "errors"]);
  const [renaming, setRenaming] = useState(false);
  const remove = useDeleteTag();

  if (renaming) return <RenameRow slug={slug} tag={tag} onClose={() => setRenaming(false)} />;
  return (
    <li className="flex min-h-11 items-center gap-2 px-3.5 py-1.5">
      <Tag asChild variant={tag.is_system ? "system" : "custom"} className="max-w-full min-w-0">
        <Link to={ROUTES.challengesWithTag(slug, tag.id)}>
          <span className="truncate">{tag.slug}</span>
        </Link>
      </Tag>
      <div className="flex-1" />
      {canChange ? (
        <>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t("workspaces:settings.tags.rename", { tag: tag.slug })}
            onClick={() => setRenaming(true)}
          >
            <PencilIcon aria-hidden />
          </Button>
          <ConfirmDialog
            trigger={
              <Button
                variant="ghost"
                size="icon-sm"
                disabled={remove.isPending}
                aria-label={t("workspaces:settings.tags.delete", { tag: tag.slug })}
              >
                <Trash2Icon aria-hidden />
              </Button>
            }
            title={t("workspaces:settings.tags.deleteTitle", { tag: tag.slug })}
            description={t("workspaces:settings.tags.deleteText")}
            confirmLabel={t("common:actions.delete")}
            danger
            onConfirm={() =>
              remove.mutate({ slug, id: tag.id }, { onError: (error) => toast.error(t(apiErrorKey(error))) })
            }
          />
        </>
      ) : null}
    </li>
  );
}

function RenameRow({ slug, tag, onClose }: Readonly<{ slug: string; tag: TagResponse; onClose: () => void }>) {
  const { t } = useTranslation(["workspaces", "common"]);
  const rename = useRenameTag();
  const [name, setName] = useState(tag.slug);

  return (
    <li className="px-3.5 py-1.5">
      <form
        noValidate
        className="flex flex-col gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          void rename.mutateAsync({ slug, id: tag.id, name }).then(
            (renamed) => {
              toast.success(t("workspaces:settings.tags.renamed", { tag: renamed.slug }));
              onClose();
            },
            () => undefined, // `rename.error` says why.
          );
        }}
      >
        {rename.error ? <FormError error={rename.error} /> : null}
        <div className="flex items-center gap-2">
          <Input
            autoFocus
            autoComplete="off"
            value={name}
            onChange={(event) => setName(event.target.value)}
            onKeyDown={(event) => { if (event.key === "Escape") onClose(); }}
            aria-label={t("workspaces:settings.tags.rename", { tag: tag.slug })}
            className="max-w-64 font-mono"
          />
          <Button type="submit" size="sm" disabled={rename.isPending || name.trim() === ""}>
            {t("common:actions.save")}
          </Button>
          <Button type="button" variant="ghost" size="sm" onClick={onClose}>
            {t("common:actions.cancel")}
          </Button>
        </div>
      </form>
    </li>
  );
}
