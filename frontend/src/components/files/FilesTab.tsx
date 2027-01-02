import { DownloadIcon, FileIcon, Trash2Icon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

import { CopyButton } from "@/components/challenges/CopyButton";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { FormError } from "@/components/common/FormError";
import { FileUploads } from "@/components/files/FileUploads";
import { Button } from "@/components/ui/button";
import { RelativeTime } from "@/components/ui/relative-time";
import { Skeleton } from "@/components/ui/skeleton";
import { Spinner } from "@/components/ui/spinner";
import type { useChallengeRights } from "@/hooks/useChallengeRights";
import { useAttachments } from "@/hooks/useChallenges";
import { useDeleteAttachment, useDownloadAttachment } from "@/hooks/useChallengeWrites";
import { apiErrorKey } from "@/lib/api-error";
import type { AttachmentResponse } from "@/lib/api/types";
import type { ChallengeTarget } from "@/lib/challenge-cache";
import { displayName } from "@/lib/display-name";
import { formatBytes } from "@/lib/format";

type Props = Readonly<{
  target: ChallengeTarget;
  canAdd: boolean;
  fileRights: ReturnType<typeof useChallengeRights>["file"];
}>;

export function FilesTab({ target, canAdd, fileRights }: Props) {
  const { t } = useTranslation(["challenges"]);
  const list = useAttachments(target.slug, target.challenge);
  const files = list.data ?? [];

  return (
    <div className="flex flex-col gap-3">
      {canAdd ? <FileUploads target={target} count={files.length} /> : null}
      {list.isError ? <FormError error={list.error} /> : null}
      {list.isPending ? <Skeleton aria-busy className="h-16" /> : null}
      <ul className="flex flex-col gap-2">
        {files.map((file) => (
          <FileRow key={file.id} target={target} file={file} canRemove={fileRights(file).remove.allowed} />
        ))}
      </ul>
      {list.isSuccess && files.length === 0 ? (
        <p className="py-4 text-center text-sm text-text-muted">{t("challenges:files.empty")}</p>
      ) : null}
    </div>
  );
}

type RowProps = Readonly<{ target: ChallengeTarget; file: AttachmentResponse; canRemove: boolean }>;

/** A component for each: its download is pending for itself alone. */
function FileRow({ target, file, canRemove }: RowProps) {
  const { t, i18n } = useTranslation(["challenges", "common", "errors"]);
  const download = useDownloadAttachment();
  const remove = useDeleteAttachment();
  const onError = (error: Error) => toast.error(t(apiErrorKey(error)));
  const { filename: name, uploader } = file;

  return (
    <li className="flex items-start gap-3 rounded-md border border-border bg-bg-elev p-3">
      <FileIcon aria-hidden className="mt-0.5 size-4 shrink-0 text-text-muted" />
      <div className="min-w-0 flex-1">
        {/* Isolated: a name may hold characters that turn the text around. */}
        <bdi className="block font-mono text-sm wrap-anywhere text-text">{name}</bdi>
        <p className="mt-0.5 text-xs text-text-muted">
          {formatBytes(file.size_bytes, i18n.language)}
          {" · "}
          {uploader ? displayName(uploader) : t("challenges:files.uploaderGone")}
          {" · "}
          <RelativeTime timestamp={file.created_at} />
        </p>
        <div className="mt-1 flex items-center gap-1">
          <code title={file.sha256} className="min-w-0 truncate text-xs text-text-muted">
            sha256 {file.sha256}
          </code>
          <CopyButton value={file.sha256} label={t("challenges:files.copyHash")} />
        </div>
      </div>
      <Button
        variant="ghost"
        size="icon-sm"
        disabled={download.isPending}
        aria-label={t("challenges:files.download", { name })}
        onClick={() => download.mutate({ ...target, file }, { onError })}
      >
        {download.isPending ? <Spinner /> : <DownloadIcon aria-hidden />}
      </Button>
      {canRemove ? (
        <ConfirmDialog
          trigger={
            <Button
              variant="ghost"
              size="icon-sm"
              disabled={remove.isPending}
              aria-label={t("challenges:files.remove.open", { name })}
            >
              <Trash2Icon aria-hidden />
            </Button>
          }
          title={t("challenges:files.remove.title")}
          description={t("challenges:files.remove.text", { name })}
          confirmLabel={t("common:actions.delete")}
          danger
          onConfirm={() => remove.mutate({ ...target, id: file.id }, { onError })}
        />
      ) : null}
    </li>
  );
}
