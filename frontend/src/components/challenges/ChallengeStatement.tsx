import { ExternalLinkIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { CopyButton } from "@/components/challenges/CopyButton";
import { MarkdownPreview } from "@/components/writeups/MarkdownPreview";
import type { ChallengeResponse } from "@/lib/api/types";
import { safeUrl } from "@/lib/markdown-plugins";

const LABEL = "text-nav font-medium tracking-nav text-text-muted uppercase";

/** What the event says of the challenge: its statement, how to connect, its page. */
export function ChallengeStatement({ challenge }: Readonly<{ challenge: ChallengeResponse }>) {
  const { t } = useTranslation(["challenges"]);
  const { description, connection_info: connection } = challenge;
  // The API only takes http(s). Checked again: a member typed it, and it goes into a link.
  const url = challenge.external_url ? safeUrl(challenge.external_url) : null;

  return (
    <section aria-labelledby="challenge-statement-title" className="rounded-lg border border-border bg-bg-elev p-4">
      <h2 id="challenge-statement-title" className={LABEL}>
        {t("challenges:detail.statement")}
      </h2>
      <div className="mt-2 min-w-0 wrap-anywhere">
        {description ? (
          <MarkdownPreview content={description} />
        ) : (
          <p className="text-sm text-text-muted">{t("challenges:detail.noStatement")}</p>
        )}
      </div>

      {connection ? (
        <div className="mt-4 border-t border-border pt-3">
          <div className="flex items-center justify-between gap-2">
            <h3 className={LABEL}>{t("challenges:form.connectionInfo")}</h3>
            <CopyButton value={connection} />
          </div>
          <pre className="mt-1 rounded-md bg-surface px-3 py-2 font-mono text-sm wrap-anywhere whitespace-pre-wrap text-text">
            {connection}
          </pre>
        </div>
      ) : null}

      {url ? (
        <a
          href={url}
          target="_blank"
          rel="noopener noreferrer nofollow"
          className="mt-3 inline-flex max-w-full items-center gap-1.5 text-sm text-ember-text hover:underline"
        >
          <span className="truncate">{url}</span>
          <ExternalLinkIcon aria-hidden className="size-3.5 shrink-0" />
          <span className="sr-only">{t("challenges:detail.newTab")}</span>
        </a>
      ) : null}
    </section>
  );
}
