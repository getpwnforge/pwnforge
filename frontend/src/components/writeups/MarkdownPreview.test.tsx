import { act, render, screen } from "@testing-library/react";
import i18n from "i18next";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MarkdownPreview } from "@/components/writeups/MarkdownPreview";
import * as budget from "@/lib/markdown-budget";
import { isInternal } from "@/lib/markdown-plugins";

const show = (content: string) => render(<MarkdownPreview content={content} />).container;
const PLAIN = "This text is too complex to be formatted, so it is shown as it was written.";

afterEach(() => void vi.restoreAllMocks());

const ALLOWED = new Set(["http:", "https:", "mailto:"]);
const HTML = [
  "<script>alert(1)</script>",
  '<img src=x onerror="alert(1)">',
  '<iframe srcdoc="<script>alert(1)</script>"></iframe>',
  "<svg/onload=alert(1)>",
  'a <b onclick="alert(1)">b</b>',
  "<style>*{display:none}</style>",
  '<form action="/api/v1/auth/logout"><button>x</button></form>',
  '<a href="javascript:alert(1)">x</a>',
  "<details open ontoggle=alert(1)>",
  '<base href="//evil.example/">',
];
const URLS = [
  "javascript:alert(1)",
  "JaVaScRiPt:alert(1)",
  "javascript&#58;alert(1)",
  "java&#9;script:alert(1)",
  "&#1;javascript:alert(1)",
  "vbscript:msgbox(1)",
  "data:text/html,<script>alert(1)</script>",
  "data:text/html;base64,PHNjcmlwdD4=",
  "data:image/svg+xml;base64,PHN2Zz4=",
  "blob:https://a.example/b",
  "file:///etc/passwd",
];

describe("what another member writes", () => {
  it.each(HTML)("shows HTML as text: %s", (html) => {
    const box = show(html);
    const elements = [...box.querySelectorAll("*")];
    expect(
      box.querySelector("script, img, iframe, svg, b, style, form, button, details, base, a"),
    ).toBeNull();
    expect(elements.flatMap((e) => e.getAttributeNames()).filter((n) => n.startsWith("on"))).toEqual([]);
    expect(box.textContent).toContain(html.slice(0, 5));
  });

  it.each(
    URLS.flatMap((url) => [
      `[x](${url})`,
      `[x](<${url}>)`,
      `![x](${url})`,
      `[x][r]\n\n[r]: ${url}`,
      `<${url}>`,
      `[![x](${url})](${url})`,
    ]),
  )("links to no other scheme: %s", (markdown) => {
    for (const element of show(markdown).querySelectorAll("[href], [src]")) {
      const url = element.getAttribute("href") ?? element.getAttribute("src") ?? "";
      expect(ALLOWED).toContain(new URL(url, "https://app.example/").protocol);
    }
  });

  it("keeps the text of a refused link, without a link", () => {
    const box = show("see [this](javascript:alert(1))");
    expect(box).toHaveTextContent("see this");
    expect(box.querySelector("a")).toBeNull();
  });
});

describe("links", () => {
  it.each(["https://a.example", "//evil.example/a", "mailto:a@b.example"])(
    "opens %s in a tab that knows nothing of this one",
    (url) => {
      const link = show(`[x](<${url}>)`).querySelector("a");
      expect(link).toHaveAttribute("rel", "noopener noreferrer nofollow");
      expect(link).toHaveAttribute("target", "_blank");
    },
  );

  it.each(["/w/acme", "#part"])("opens %s here", (url) => {
    expect(show(`[x](${url})`).querySelector("a")).not.toHaveAttribute("target");
  });

  it("reads an address as a browser does", () => {
    for (const url of ["//evil.example", "/\\evil.example", "/\t/evil.example", "\\\\evil.example", "//["]) {
      expect(isInternal(url), url).toBe(false);
    }
    for (const url of ["#part", "/notes?a=//b", "/"]) expect(isInternal(url), url).toBe(true);
  });

  it("keeps the footnotes of two texts apart", () => {
    const { container } = render(
      <>
        <MarkdownPreview content={"a[^1]\n\n[^1]: x"} />
        <MarkdownPreview content={"b[^1]\n\n[^1]: y"} />
      </>,
    );
    const notes = [...container.querySelectorAll("li[id]")].map(({ id }) => id);
    expect(new Set(notes).size).toBe(2);
    for (const back of container.querySelectorAll("li a")) {
      expect(container.querySelector(CSS.escape(back.getAttribute("href")!).replace("\\#", "#"))).not.toBeNull();
    }
  });
});

describe("images", () => {
  it.each(["https://evil.example/p.png", "/api/v1/users/1/avatar", "p.png"])(
    "shows a link in place of %s",
    (url) => {
      const box = show(`![the map](${url})`);
      expect(box.querySelector("img, picture, source")).toBeNull();
      expect(screen.getByRole("link", { name: "the map" })).toHaveAttribute("href", url);
    },
  );

  it("names an image without a description by its address", () => {
    show("![](https://a.example/p.png)");
    expect(screen.getByRole("link", { name: "https://a.example/p.png" })).toBeVisible();
  });

  it("keeps the link around an image, and only that one", () => {
    const box = show("[![the map](https://a.example/p.png)](https://a.example/)");
    expect(box.querySelectorAll("a")).toHaveLength(1);
    expect(screen.getByRole("link", { name: "the map" })).toHaveAttribute("href", "https://a.example/");
  });
});

describe("a text too costly to format", () => {
  it("is shown as it was written, and says so", () => {
    const text = "- ".repeat(500) + "x";
    expect(show(text).querySelector("pre")).toHaveTextContent(text);
    expect(screen.getByText(PLAIN)).toBeVisible();
  });

  it("is shown as it was written when the renderer fails", () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    vi.spyOn(budget, "withinBudget").mockReturnValue(true);
    expect(show(`${">".repeat(3_000)} x`).querySelector("pre")).not.toBeNull();
    expect(screen.getByText(PLAIN)).toBeVisible();
  });

  it("is formatted again once it is corrected", () => {
    const { container, rerender } = render(<MarkdownPreview content={"- ".repeat(500)} />);
    rerender(<MarkdownPreview content="**a**" />);
    expect(container.querySelector("strong")).not.toBeNull();
    expect(screen.queryByText(PLAIN)).not.toBeInTheDocument();
  });
});

describe("colours", () => {
  const block = (length: number) => `\`\`\`c\n${"int a;".repeat(length / 6)}\n\`\`\``;

  it("colours the code of a usual length", () => {
    expect(show(block(6_000)).querySelector(".hljs-type, .hljs-keyword")).not.toBeNull();
  });

  // A word repeated without punctuation is the worst case of the highlighter.
  it("leaves a very long block without colours, as code", () => {
    const started = performance.now();
    const box = show(`\`\`\`c\n${"a ".repeat(45_000)}\n\`\`\``);
    expect(performance.now() - started).toBeLessThan(1_500);
    expect(box.querySelector("pre code")).not.toBeNull();
    expect(box.querySelector("[class*=hljs]")).toBeNull();
    expect(screen.queryByText(PLAIN)).not.toBeInTheDocument();
  });

  it("counts all the blocks of a text together", () => {
    const box = show(Array.from({ length: 10 }, () => block(9_000)).join("\n\n"));
    expect(box.querySelectorAll("pre")).toHaveLength(10);
    expect(box.querySelectorAll("code.hljs")).toHaveLength(2);
  });
});

it("does not format the same text twice", async () => {
  const check = vi.spyOn(budget, "withinBudget");
  let renderAgain = () => {};
  function Page() {
    const [count, setCount] = useState(0);
    renderAgain = () => setCount(count + 1);
    return (
      <>
        <output>{count}</output>
        <MarkdownPreview content="**a**" />
      </>
    );
  }
  const { container } = render(<Page />);
  const before = container.querySelector("strong");
  const calls = check.mock.calls.length;

  act(() => renderAgain());
  await act(() => i18n.changeLanguage("fr"));
  expect(screen.getByRole("status")).toHaveTextContent("1");
  expect(check).toHaveBeenCalledTimes(calls);
  expect(container.querySelector("strong")).toBe(before);
  await act(() => i18n.changeLanguage("en"));
});

// Another component that displays Markdown, or HTML, would have none of the above.
it("is the only way to display what a member writes", () => {
  const sources = import.meta.glob<string>("/src/**/*.{ts,tsx}", {
    query: "?raw",
    import: "default",
    eager: true,
  });
  const risky = Object.entries(sources)
    .filter(([path]) => !path.includes(".test."))
    .filter(([, source]) => /from "react-markdown"|dangerouslySetInnerHTML|\.(?:inner|outer)HTML|insertAdjacentHTML/.test(source))
    .map(([path]) => path);
  // The legal documents come from the operator of the instance, and the style
  // of a chart from this code.
  expect(risky).toEqual([
    "/src/components/legal/LegalDocument.tsx",
    "/src/components/ui/chart.tsx",
    "/src/components/writeups/MarkdownPreview.tsx",
  ]);
});
