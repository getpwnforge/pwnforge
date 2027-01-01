import { memo, useId, useMemo } from "react";
import { useTranslation } from "react-i18next";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeHighlight from "rehype-highlight";

import { ErrorBoundary } from "@/components/common/ErrorBoundary";
import { withinBudget } from "@/lib/markdown-budget";
import { isInternal, rehypeImagesAsLinks, rehypeLimitColors, safeUrl } from "@/lib/markdown-plugins";
import "highlight.js/styles/github-dark.css";

const REMARK_PLUGINS = [remarkGfm];
const REHYPE_PLUGINS = [rehypeImagesAsLinks, rehypeLimitColors, rehypeHighlight];

const MD_COMPONENTS: Components = {
  // Without an address, the link was refused: its text remains.
  a: ({ href, id, children }) =>
    href ? (
      <a
        href={href}
        id={id}
        {...(!isInternal(href) && { target: "_blank", rel: "noopener noreferrer nofollow" })}
        className="text-ember hover:underline"
      >
        {children}
      </a>
    ) : (
      <span>{children}</span>
    ),

  input: ({ checked, type }) =>
    type === "checkbox" ? (
      <input type="checkbox" checked={checked} readOnly className="mr-2 accent-ember" />
    ) : null,

  table: ({ children }) => (
    <div className="overflow-x-auto">
      <table className="w-full border-collapse text-sm">{children}</table>
    </div>
  ),
};

function PlainText({ content }: Readonly<{ content: string }>) {
  const { t } = useTranslation("common");
  return (
    <div className="md-preview">
      <p className="text-text-muted">{t("markdown.plain")}</p>
      <pre className="break-words whitespace-pre-wrap">{content}</pre>
    </div>
  );
}

/**
 * The Markdown of a note or of a statement, and the only component to display
 * any: the text comes from another member. HTML is shown as text, images as
 * links, and a text that would take too long to format as it was written.
 *
 * Memoised because the formatting is the costly part: a page that renders
 * again does not format the same text again.
 */
export const MarkdownPreview = memo(function MarkdownPreview({
  content,
}: Readonly<{ content: string }>) {
  // Two notes of a page may both have a footnote 1.
  const prefix = `${useId()}-`;
  const formatted = useMemo(
    () =>
      withinBudget(content) ? (
        <div className="md-preview">
          <ReactMarkdown
            remarkPlugins={REMARK_PLUGINS}
            rehypePlugins={REHYPE_PLUGINS}
            remarkRehypeOptions={{ clobberPrefix: prefix }}
            urlTransform={safeUrl}
            components={MD_COMPONENTS}
          >
            {content}
          </ReactMarkdown>
        </div>
      ) : null,
    [content, prefix],
  );
  const plain = <PlainText content={content} />;

  return formatted ? (
    <ErrorBoundary fallback={plain} resetKey={content}>
      {formatted}
    </ErrorBoundary>
  ) : (
    plain
  );
});
