/** What the Markdown of a note or a statement may link to and load. */

/** The part of a hast node these plugins read. */
interface Node {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  children?: Node[];
}

/** Stands for this site, to read an address as a browser would. */
const SITE = "https://app.invalid";
const SCHEMES = new Set(["http:", "https:", "mailto:"]);

/** The address, or null if a link may not lead there. Paths and anchors are fine. */
export function safeUrl(url: string): string | null {
  try {
    return SCHEMES.has(new URL(url, SITE).protocol) ? url : null;
  } catch {
    return null;
  }
}

/**
 * Whether a link stays in the app: a path or an anchor. `//host` leads to
 * another site, as does `/\host`, or a tab between the two slashes.
 */
export const isInternal = (url: string) =>
  /^[#/]/.test(url) && URL.canParse(url, SITE) && new URL(url, SITE).origin === SITE;

/**
 * Turns each image into a link, those of this site included: loading one tells
 * its host who reads the text, and when. Inside a link, its description is
 * enough. Phase 5 may let the attachments of the workspace through.
 */
export function rehypeImagesAsLinks() {
  const visit = (node: Node, inLink: boolean) => {
    for (const child of node.children ?? []) {
      if (child.tagName !== "img") {
        visit(child, inLink || child.tagName === "a");
        continue;
      }
      const { src, alt } = child.properties ?? {};
      const label: Node = { type: "text", value: String(alt || src || "") };
      child.tagName = inLink || !src ? "span" : "a";
      child.properties = inLink || !src ? {} : { href: src };
      child.children = [label];
    }
  };
  return (tree: Node) => visit(tree, false);
}

/** The highlighter takes up to a second for one block of this many characters. */
const MAX_COLORED = 15_000;

const textOf = (node: Node): string => node.value ?? (node.children ?? []).map(textOf).join("");

/**
 * Leaves the code blocks without colours once they would take too long. The
 * time grows with the square of a block, so small blocks are always coloured.
 * Goes before rehype-highlight.
 */
export function rehypeLimitColors() {
  return (tree: Node) => {
    let left = MAX_COLORED ** 2;
    const visit = (node: Node) => {
      for (const child of node.children ?? []) {
        if (node.tagName !== "pre" || child.tagName !== "code") {
          visit(child);
          continue;
        }
        const cost = textOf(child).length ** 2;
        if (cost > left) child.properties = { className: ["no-highlight"] };
        else left -= cost;
      }
    };
    visit(tree);
  };
}
