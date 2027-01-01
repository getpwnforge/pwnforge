/**
 * Whether a text is worth handing to the Markdown parser.
 *
 * The parser needs a time that grows with the square of some constructs, which
 * the length of a text says nothing of. The text is measured first, in one
 * linear pass, and shown as it is beyond the budget. What code holds is not
 * parsed and costs nothing, so it is not counted, provided it is surely code:
 * where the end of a block is in doubt, everything is counted.
 */

/** The estimated time a text may take, in milliseconds. The costs below were measured on Node. */
const BUDGET = 500;
/** Quotes and lists opened on one line. Beyond, the parser exhausts the stack. */
const MAX_DEPTH = 20;
/** Delimiters in one block, which is also how deep emphasis can nest. */
const MAX_MARKS = 1_000;

const COST = {
  /** By square of the delimiters of a block. */
  marks: 1e-4,
  /** By square of the backslashes of a block. */
  escapes: 1.2e-5,
  line: 0.02,
  block: 0.05,
  /** A list item or a line of a quote, for each level it opens. */
  container: 0.08,
  /** A list or a quote, once. */
  opening: 0.3,
  /** A line that goes on with the text of a list or a quote without its marker. */
  lazy: 0.1,
  underline: 0.3,
  cell: 0.01,
  /** By square of the length of an address. */
  address: 1e-5,
  /** By length of a word, times the punctuation in it. */
  word: 1e-6,
};

const BLANK = /^[ \t]*$/;
const FENCE = /^( {0,3})(`{3,}(?=[^`]*$)|~{3,})/;
/** HTML that only its own end closes, blank lines or not. */
const ENDLESS_HTML = /^ {0,3}<(?:[!?]|script|pre|style|textarea)/i;
const HTML = /^ {0,3}</;
/** Outside code, what may take a backtick for itself: an address, a link, HTML, an escape, a cell. */
const TAKES_BACKTICKS = /[<|\\[\]@]|:\/\/|www\./i;

/** What opens a quote, a list item or a footnote. */
const CONTAINER = /[ \t]*(?:>|(?:[-+*]|\d{1,9}[.)])(?=[ \t]|$)|\[\^[^\]\s]+\]:)/y;
const MARKS = /[*_~[\]`<&]/g;
const BULLET = /^ {0,3}[-+*] \S/;
const ORDERED = /^(\d{1,9})([.)]) \S/;
const UNDERLINE = /^[ \t>]*(?:=+|-+)[ \t]*$/;

export interface Measured {
  /** The lines, with an `x` for each character of code and nothing for a line of a code block. */
  lines: string[];
  /** The lines where the parser surely starts afresh, whatever the line before held. */
  starts: boolean[];
}

/** The line that closes the code block opened on line `open`, or -1 if that is in doubt. */
function closingLine(lines: string[], open: number, indent: string, fence: string): number {
  const closes = new RegExp(`^( {0,3})\\${fence[0]}{${fence.length},}[ \\t]*$`);
  const almost = new RegExp(`^[ \\t]*\\${fence[0]}{${fence.length},}[ \\t]*$`);
  for (let at = open + 1; at < lines.length; at++) {
    const line = lines[at];
    // An indented block may belong to a list, which a line further left ends,
    // or to none, and then it goes on.
    if (indent && !BLANK.test(line) && !line.startsWith(indent)) return -1;
    if (closes.test(line)) return at;
    if (indent && almost.test(line)) return -1;
  }
  return -1;
}

/** The markers at the start of the line, outermost first, white space before each included. */
function containersOf(line: string): string[] {
  const found: string[] = [];
  CONTAINER.lastIndex = 0;
  for (let match = CONTAINER.exec(line); match; match = CONTAINER.exec(line)) found.push(match[0]);
  return found;
}

/** Whether the line may open a code block or HTML inside a list or a quote. */
const mayNest = (line: string) =>
  /```|~~~/.test(line) || /^[ \t]*</.test(line.slice(containersOf(line).join("").length));

/** Empties the code blocks. Returns the line from which nothing is sure any more. */
function emptyBlocks(lines: string[]): number {
  // A block may be open in a list or a quote, until a line starts at the margin.
  let unsure = false;
  // HTML may be open, until a blank line.
  let html = false;
  let at = 0;
  while (at < lines.length) {
    const line = lines[at];
    if (ENDLESS_HTML.test(line)) return at;
    unsure &&= /^\s/.test(line) || BLANK.test(line);
    const [, indent, fence] = FENCE.exec(line) ?? [];
    if (fence) {
      // `unsure` is false at the margin, so this only refuses an indented fence.
      const close = html || unsure ? -1 : closingLine(lines, at, indent, fence);
      if (close < 0) return at;
      lines.fill("", at, close + 1);
      at = close;
    } else {
      html = !BLANK.test(line) && (html || HTML.test(line));
      unsure ||= mayNest(line);
    }
    at++;
  }
  return at;
}

/** The line with its code replaced, or null if a backtick on it may pair with one elsewhere. */
function replaceInline(line: string): string | null {
  const runs = [...line.matchAll(/`+/g)];
  let outside = "";
  let result = "";
  let from = 0;
  let open = 0;
  while (open < runs.length) {
    const { 0: fence, index: start } = runs[open];
    let close = open + 1;
    while (close < runs.length && runs[close][0].length !== fence.length) close++;
    if (close === runs.length) return null;
    const end = runs[close].index;
    outside += `${line.slice(from, start)} `;
    result += line.slice(from, start) + fence + "x".repeat(end - start - fence.length) + fence;
    from = end + fence.length;
    open = close + 1;
  }
  outside += line.slice(from);
  return TAKES_BACKTICKS.test(outside) || line.includes("|") ? null : result + line.slice(from);
}

/** Replaces the code inside the text of one block, unless one of its lines is in doubt. */
function replaceInBlock(lines: string[], from: number, to: number) {
  const replaced = lines.slice(from, to).map(replaceInline);
  for (const line of replaced) if (line === null) return;
  replaced.forEach((line, at) => (lines[from + at] = line!));
}

/** Exported for its tests: `withinBudget` is the function to call. */
export function measure(text: string): Measured {
  const lines = text.replace(/^\uFEFF/, "").split(/\r\n|\r|\n/);
  const sure = emptyBlocks(lines);
  let from = 0;
  // A block that goes on where nothing is sure is counted whole.
  for (let at = 0; at <= sure; at++) {
    if (at < lines.length && !BLANK.test(lines[at])) continue;
    replaceInBlock(lines, from, at);
    from = at + 1;
  }

  let list: string | undefined;
  const starts = lines.map((line) => {
    const [, number, delimiter] = ORDERED.exec(line) ?? [];
    // Only "1." may end a paragraph; another number has to follow an item.
    list = number === "1" || delimiter === list ? delimiter : undefined;
    return BLANK.test(line) || BULLET.test(line) || list !== undefined;
  });
  return { lines, starts };
}

const count = (line: string, pattern: RegExp) => line.match(pattern)?.length ?? 0;
const sum = (costs: number[]) => costs.reduce((total, cost) => total + cost, 0);

/** How many times each block holds the pattern. */
function countByBlock({ lines, starts }: Measured, pattern: RegExp): number[] {
  const counts = [0];
  lines.forEach((line, at) => {
    if (starts[at]) counts.push(0);
    counts[counts.length - 1] += count(line, pattern);
  });
  return counts;
}

/** The cells of each block, were it a table: every row gets as many as its widest. */
function cellsOf(lines: string[]): number[] {
  const cells = [0];
  let rows = 0;
  let widest = 0;
  for (const line of lines) {
    if (BLANK.test(line)) {
      cells.push(0);
      rows = widest = 0;
      continue;
    }
    widest = Math.max(widest, count(line, /\|/g));
    cells[cells.length - 1] = widest * ++rows;
  }
  return cells;
}

interface Container {
  /** The character that ends the marker: another one means another list. */
  marker: string;
  indent: number;
  /** The column where its text starts: a line further left ends it. Every line of a quote has its marker. */
  content: number;
}

/** What the quotes and the lists cost. Opening one costs more than going on with it. */
function containerCost(lines: string[], depths: string[][]): number {
  let last: Container | undefined;
  let blankBefore = true;
  let lazy = false;
  let cost = 0;
  lines.forEach((line, at) => {
    const [first, ...nested] = depths[at];
    if (BLANK.test(line)) {
      lazy = false;
    } else if (first === undefined) {
      const column = line.startsWith("\t") ? 4 : line.search(/\S/);
      if (last && column < last.content) {
        // The list may go on from here, or be over: the next item counts as a new list.
        lazy = !blankBefore;
        last = undefined;
      }
      if (lazy) cost += COST.lazy;
    } else {
      const marker = first.at(-1)!;
      const indent = first.search(/\S/);
      const afresh = marker === ">" && blankBefore;
      if (afresh || last?.marker !== marker || indent > last.indent) cost += COST.opening;
      cost += COST.container * (1 + nested.length);
      last = { marker, indent, content: marker === ">" ? Infinity : first.length + 1 };
      lazy = false;
    }
    blankBefore = BLANK.test(line);
  });
  return cost;
}

function lineCost(line: string): number {
  const addresses = (line.match(/\S{200,}/g) ?? []).filter((run) => /:\/\/|www\.|@/i.test(run));
  const words = line.match(/[-.+\w]{200,}/g) ?? [];
  return (
    COST.line +
    (UNDERLINE.test(line) ? COST.underline : 0) +
    sum(addresses.map((run) => COST.address * run.length ** 2)) +
    sum(words.map((word) => COST.word * word.length * count(word, /[-.+]/g)))
  );
}

/** Whether the text is parsed in reasonable time. */
export function withinBudget(text: string): boolean {
  const measured = measure(text);
  const { lines } = measured;
  const depths = lines.map(containersOf);
  const marks = countByBlock(measured, MARKS);
  const cells = cellsOf(lines);
  if (depths.some(({ length }) => length > MAX_DEPTH)) return false;
  if (marks.some((total) => total > MAX_MARKS)) return false;

  const spent =
    sum(marks.map((total) => COST.marks * total ** 2)) +
    sum(countByBlock(measured, /\\/g).map((total) => COST.escapes * total ** 2)) +
    sum(cells.map((total) => total && COST.cell * total)) +
    COST.block * cells.length +
    containerCost(lines, depths) +
    sum(lines.map(lineCost));
  return spent <= BUDGET;
}
