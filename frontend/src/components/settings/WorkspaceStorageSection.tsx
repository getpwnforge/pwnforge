import { useTranslation } from "react-i18next";

import { FormError } from "@/components/common/FormError";
import { SettingRow } from "@/components/settings/settings-layout";
import { Skeleton } from "@/components/ui/skeleton";
import { useWorkspaceStorage } from "@/hooks/useWorkspaces";
import { formatBytes } from "@/lib/format";
import { cn } from "@/lib/utils";

/** From there, the bar warns. */
const NEARLY_FULL = 0.9;

/** What the files of the challenges take, out of what the instance allows. */
export function WorkspaceStorageSection({ slug }: Readonly<{ slug: string }>) {
  const { t, i18n } = useTranslation(["workspaces"]);
  const storage = useWorkspaceStorage(slug);
  if (storage.isPending) return <Skeleton aria-busy className="h-28" />;
  if (!storage.data) return <FormError error={storage.error} />;

  const { used_bytes: used, limit_bytes: limit, files_per_challenge: files } = storage.data;
  const share = limit > 0 ? Math.min(1, used / limit) : 1;
  const size = (bytes: number) => formatBytes(bytes, i18n.language);

  return (
    <div className="flex flex-col gap-5">
      <section aria-labelledby="ws-storage-title" className="rounded-lg border border-border bg-bg-elev p-4">
        <h2 id="ws-storage-title" className="text-sm font-semibold text-text">
          {t("workspaces:settings.storage.used")}
        </h2>
        <p className="mt-2 text-sm tabular-nums text-text-muted">
          {t("workspaces:settings.storage.amount", {
            used: size(used),
            limit: size(limit),
            percent: new Intl.NumberFormat(i18n.language, { style: "percent", maximumFractionDigits: 1 }).format(share),
          })}
        </p>
        {/* Decoration: the line above says the same. */}
        <div aria-hidden className="mt-2 h-1.5 overflow-hidden rounded-full bg-surface-2">
          <div
            className={cn("h-full rounded-full", share >= NEARLY_FULL ? "bg-warning" : "bg-ember")}
            style={{ width: `${share * 100}%` }}
          />
        </div>
      </section>
      <SettingRow label={t("workspaces:settings.storage.perChallenge")} hint={t("workspaces:settings.storage.setBy")}>
        <span className="text-sm tabular-nums text-text">{files}</span>
      </SettingRow>
    </div>
  );
}
