import { RotateCcwIcon, UploadIcon, XIcon } from "lucide-react";
import { useRef, useState, type DragEvent } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { useUploads, type Uploads } from "@/hooks/useUploads";
import { useWorkspaceStorage } from "@/hooks/useWorkspaces";
import type { ChallengeTarget } from "@/lib/challenge-cache";
import { formatBytes } from "@/lib/format";
import { cn } from "@/lib/utils";
import type { Upload } from "@/stores/uploads";

/** What was dropped, without the folders: a browser gives one as a file it cannot read. */
function filesOf({ items }: DataTransfer): File[] {
  return [...items].flatMap((item) => {
    const file = item.kind === "file" && !item.webkitGetAsEntry()?.isDirectory ? item.getAsFile() : null;
    return file ? [file] : [];
  });
}

/** Where files are added, and those on their way. One that is stored is in the list below. */
export function FileUploads({ target, count }: Readonly<{ target: ChallengeTarget; count: number }>) {
  const { t, i18n } = useTranslation(["challenges"]);
  const { uploads, add, cancel, retry, dismiss } = useUploads(target.slug, target.challenge);
  const storage = useWorkspaceStorage(target.slug).data;
  const input = useRef<HTMLInputElement>(null);
  const [over, setOver] = useState(false);

  const drag = (isOver: boolean) => (event: DragEvent) => {
    // Without it, the browser opens the file in place of the page.
    event.preventDefault();
    setOver(isOver);
  };
  const size = (bytes: number) => formatBytes(bytes, i18n.language);

  return (
    <div className="flex flex-col gap-3">
      <div
        onDragOver={drag(true)}
        onDragLeave={drag(false)}
        onDrop={(event) => {
          drag(false)(event);
          add(filesOf(event.dataTransfer));
        }}
        className={cn(
          "flex flex-col items-center gap-2 rounded-lg border border-dashed border-border-strong p-5 text-center",
          over && "border-ember bg-ember-soft",
        )}
      >
        <input
          ref={input}
          type="file"
          multiple
          className="sr-only"
          tabIndex={-1}
          aria-hidden
          onChange={(event) => {
            add([...(event.target.files ?? [])]);
            // Cleared so the same file can be picked again after a refusal.
            event.target.value = "";
          }}
        />
        <Button variant="secondary" size="sm" onClick={() => input.current?.click()}>
          <UploadIcon aria-hidden />
          {t("challenges:files.choose")}
        </Button>
        <p className="text-xs text-text-muted">{t("challenges:files.drop")}</p>
        {storage ? (
          <p className="text-xs tabular-nums text-text-muted">
            {t("challenges:files.room", {
              count,
              max: storage.files_per_challenge,
              used: size(storage.used_bytes),
              limit: size(storage.limit_bytes),
            })}
          </p>
        ) : null}
      </div>

      <ul className="flex flex-col gap-2">
        {uploads
          .filter(({ status }) => status !== "done")
          .map((upload) => (
            <UploadRow key={upload.id} upload={upload} onCancel={cancel} onRetry={retry} onDismiss={dismiss} />
          ))}
      </ul>
    </div>
  );
}

type RowProps = Readonly<{
  upload: Upload;
  onCancel: Uploads["cancel"];
  onRetry: Uploads["retry"];
  onDismiss: Uploads["dismiss"];
}>;

function UploadRow({ upload, onCancel, onRetry, onDismiss }: RowProps) {
  const { t, i18n } = useTranslation(["challenges", "errors"]);
  const { id, name, size, sent, status, errorCode } = upload;
  const percent = size > 0 ? Math.floor((100 * sent) / size) : 0;
  const isOver = status === "failed" || status === "canceled";
  const reason = errorCode ? t(`errors:api.${errorCode}`) : null;

  return (
    <li className="rounded-md border border-border bg-bg-elev px-3 py-2">
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-text">{name}</span>
        <span className="text-xs tabular-nums text-text-muted">{formatBytes(size, i18n.language)}</span>
        {status === "failed" ? (
          <Button variant="ghost" size="icon-xs" aria-label={t("challenges:files.retry", { name })} onClick={() => onRetry(id)}>
            <RotateCcwIcon aria-hidden />
          </Button>
        ) : null}
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label={t(isOver ? "challenges:files.dismiss" : "challenges:files.cancel", { name })}
          onClick={() => (isOver ? onDismiss(id) : onCancel(id))}
        >
          <XIcon aria-hidden />
        </Button>
      </div>
      {status === "sending" ? (
        <progress
          max={100}
          value={percent}
          aria-label={name}
          className="mt-1.5 block h-1 w-full appearance-none overflow-hidden rounded-full bg-surface-2 accent-ember [&::-moz-progress-bar]:bg-ember [&::-webkit-progress-bar]:bg-surface-2 [&::-webkit-progress-value]:bg-ember"
        />
      ) : null}
      <p className={cn("mt-1 text-xs", status === "failed" ? "text-danger-text" : "text-text-muted")}>
        {t(`challenges:files.status.${status}`, { percent })}
        {reason ? ` ${reason}` : null}
      </p>
    </li>
  );
}
