import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { describe, expect, it } from "vitest";

import { measure, withinBudget } from "@/lib/markdown-budget";

const lines = (count: number, line: (at: number) => string) =>
  Array.from({ length: count }, (_, at) => line(at)).join("\n");
const fenced = (body: string, info = "") => `\`\`\`${info}\n${body}\n\`\`\``;

/** A sequence that is the same at every run. */
function sequence(seed: number) {
  let state = seed;
  return (below: number) => {
    state = (Math.imul(state, 1_664_525) + 1_013_904_223) >>> 0;
    return (state >>> 8) % below;
  };
}

const hexdump = (count: number) => {
  const next = sequence(1);
  return lines(count, (at) => {
    const bytes = Array.from({ length: 16 }, () => next(256));
    const hex = bytes.map((byte) => byte.toString(16).padStart(2, "0")).join(" ");
    const text = bytes.map((b) => (b > 31 && b < 127 ? String.fromCharCode(b) : ".")).join("");
    return `${(at * 16).toString(16).padStart(8, "0")}  ${hex}  |${text}|`;
  });
};
const GDB = lines(
  200,
  (at) => `gef➤  x/4gx $rsp+${at}
0x7fffffffe0${at.toString(16)}:\t0x0000000000401216\t0x4141414141414141
[+] <main+${at}>  *(&__free_hook) = {0x0, 0x0} // ~[heap] _IO_2_1_stdin_
>>> p (char*) \`system\``,
);
const NMAP = lines(
  500,
  (at) => `${at + 1}/tcp  open  http  Apache httpd 2.4.${at} ((Debian)) |_http-title: [*] <it works>`,
);
const SCRIPT = lines(3_000, (at) => `    buf[${at}] = *ptr_${at} ^ \`k\` if a[i] < b_[j] else "**"`);

describe("what people write during a CTF", () => {
  it.each([
    ["a hexdump", fenced(hexdump(1_200))],
    ["the output of gdb", fenced(GDB)],
    ["the output of nmap", fenced("Starting Nmap 7.95 ( https://nmap.org )\n" + NMAP)],
    ["a script of 3,000 lines", fenced(SCRIPT, "py")],
    ["the same between tildes", `~~~python\n${SCRIPT}\n~~~`],
    ["the same under a step of a list", `1. Leak it\n   ${fenced(SCRIPT, "py").replaceAll("\n", "\n   ")}`],
    ["a list of 3,000 items", lines(3_000, (at) => `- \`0x${at}\` is *not* [here](https://a.example/${at})`)],
    ["a numbered list of 2,000 steps", lines(2_000, (at) => `${at + 1}. Try **${at}** with \`a_b_c\``)],
    ["a table of 500 rows", "| port | state |\n|---|---|\n" + lines(500, (at) => `| ${at} | open |`)],
    ["the output of gdb, without a fence, for a while", GDB.slice(0, 5_000)],
    ["base64 on one line", "QUJD/+".repeat(15_000)],
    ["one code span full of delimiters", `Send \`${"*_[".repeat(5_000)}\` to it`],
  ])("formats %s", (_, text) => {
    expect(withinBudget(text)).toBe(true);
  });
});

describe("what would hold the page", () => {
  const SLOW: [string, string][] = [
    ["nested lists", "- ".repeat(10_000)],
    ["nested quotes", ">".repeat(3_000)],
    ["nested footnotes", "[^a]: ".repeat(21)],
    ["nested emphasis", `${"*a ".repeat(600)}${"a* ".repeat(600)}`],
    ["many blocks of emphasis", `${"*a ".repeat(900)}\n\n`.repeat(30)],
    ["backslashes", "\\1a\n".repeat(20_000)],
    ["many quotes", "> a\n\n".repeat(1_200)],
    ["many lists", "a\n\n- b\n\n".repeat(1_000)],
    ["nested lists, again and again", "- a\n  - b\n".repeat(10_000)],
    ["a quote that goes on without its marker", `> a\n${"b\n".repeat(20_000)}`],
    ["items", "- a\n".repeat(5_500)],
    ["underlined titles", "a\n===\n".repeat(1_600)],
    ["paragraphs", "a\n\n".repeat(6_000)],
    ["lines", "a\n".repeat(50_000)],
    ["a wide table with many rows", `${"|a".repeat(1_000)}|\n${"|-".repeat(1_000)}|\n${"a\n".repeat(1_000)}`],
    ["a long address", `https://a.example/${"&a;".repeat(5_000)}`.replaceAll("&", "?")],
    ["a long word with punctuation", "a+".repeat(50_000)],
  ];

  it.each(SLOW)("refuses %s", (_, text) => {
    expect(withinBudget(text)).toBe(false);
  });

  it("decides in an instant", () => {
    const started = performance.now();
    for (const [, text] of SLOW) withinBudget(text.slice(0, 100_000));
    withinBudget("`".repeat(100_000));
    // Longer than any text, for a time that grows with the square to show.
    withinBudget("`a` ".repeat(300_000));
    withinBudget("```\n".repeat(25_000));
    expect(performance.now() - started).toBeLessThan(2_000);
  });
});

describe("code", () => {
  it("is not counted", () => {
    expect(measure("a\n```c\n*b\n```\nc `*d*` e").lines).toEqual(["a", "", "", "", "c `xxx` e"]);
    expect(measure("1. a\n   ~~~\n   *b\n   ~~~").lines).toEqual(["1. a", "", "", ""]);
  });

  // In each, the parser may see something else than code.
  it.each([
    ["a fence that never closes", "```\n*a"],
    ["a closing fence shorter than the opening one", "````\n*a\n```"],
    ["a closing fence of the other kind", "```\n*a\n~~~"],
    ["a closing fence followed by text", "```\n*a\n``` b"],
    ["a closing fence too far right", "```\n*a\n    ```"],
    ["backticks after the opening fence", "```a`\n*a\n```"],
    ["a fence inside a comment", "<!--\n\n```\n-->\n*a\n```"],
    ["a fence right after HTML", "<b>\n```\n*a\n```"],
    ["a fence of a list the next line leaves", "- a\n  ```\n*a\n  ```"],
    ["a fence closed further right in a list", "- a\n  ```\n  b\n     ```\n  *a\n  ```"],
    ["a fence that may close one of a list", "- ```\n  ```\n  *a\n  ```"],
    ["a fence inside a comment of a list", "- <!--\n\n  ```\n  -->\n  *a\n  ```"],
    ["a span that starts on the line before", "`a\n`*b*`"],
    ["a span in a cell", "a|b\n-|-\n`a|*b*`|c"],
    ["a span cut by a cell", "a\n:-\n`a|*b*`"],
    ["an escaped backtick", "\\`*a*`"],
    ["a backtick in an address", "https://a.example/`*a*`"],
    ["a backtick in an address without a scheme", "www.a.example/`*a*`"],
    ["a backtick in a link", "[a](`*b*`)"],
    ["a backtick in HTML", "<a b='`'>*c*`"],
  ])("is counted in doubt: %s", (_, text) => {
    expect(measure(text).lines).toEqual(text.split("\n"));
  });

  it("does not hide what follows it", () => {
    for (const text of ["```\na\n```\n", "~~~\na\n~~~\n", "`a`\n", "- ```\n  a\n  ```\n\n"]) {
      expect(withinBudget(text + "- ".repeat(5_000))).toBe(false);
    }
  });
});

interface Found {
  type: string;
  position: Record<"start" | "end", { line: number; column: number }>;
  children?: Found[];
}

/** The nodes the parser finds in the text. */
function parse(text: string): Found[] {
  const found: Found[] = [];
  const collect = (node: Found) => {
    found.push({ type: node.type, position: structuredClone(node.position) });
    node.children?.forEach(collect);
  };
  renderToStaticMarkup(
    createElement(ReactMarkdown, {
      remarkPlugins: [remarkGfm, () => (tree: unknown) => collect(tree as Found)],
      children: text,
    }),
  );
  return found;
}

const PIECES = [
  ..."`,``,```,````,```py,~~~,~~~~,a,b,*,**,_,~,- ,* ,> ,1. ,2. ,1) ,10. ,<!--,-->,<div>,<pre>,<b>".split(","),
  ..."[a]: ,[^a]: ,[^a,],[,](,),|,|-|-|,\\,  ,    ,\t,https://a.b/,www.a.b/,c@d.e,===,---,# ,<".split(","),
  ..."\n,\n,\n,\n\n,\n  ,\n   ,\n    ,\r\n,\n```\n,\n```\n,\n\n  ```\n,\n~~~\n,\n- a\n,\n1. a\n,\n2. b\n".split(","),
];

// The guarantee behind "code is not counted": the parser agrees that it is
// code, whatever surrounds it. Same texts at every run.
it("leaves out nothing the parser reads as text", () => {
  const next = sequence(7);
  let left = 0;
  for (let round = 0; round < 3_000; round++) {
    const text = Array.from({ length: 2 + next(20) }, () => PIECES[next(PIECES.length)]).join("");
    const nodes = parse(text);
    const code = nodes.filter(({ type }) => ["code", "inlineCode", "html", "definition"].includes(type));
    const prose = nodes.filter(({ type }) => ["paragraph", "heading", "tableCell"].includes(type));
    const measured = measure(text);

    text.split(/\r\n|\r|\n/).forEach((line, at) => {
      const changed = [...line].flatMap((char, column) =>
        char.trim() && measured.lines[at][column] !== char ? [column + 1] : [],
      );
      left += changed.length;
      const outside = changed.filter(
        (column) =>
          !code.some(({ position: { start, end } }) => {
            const after = start.line < at + 1 || (start.line === at + 1 && start.column <= column);
            return after && (end.line > at + 1 || (end.line === at + 1 && end.column > column));
          }),
      );
      expect(outside, JSON.stringify(text)).toEqual([]);
      const split = prose.some(({ position: { start, end } }) => start.line <= at && end.line > at);
      expect(Boolean(line.trim()) && measured.starts[at] && split, JSON.stringify(text)).toBe(false);
    });
  }
  expect(left).toBeGreaterThan(1_000);
});
