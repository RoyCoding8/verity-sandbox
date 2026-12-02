// ============================================================
// Pure Markdown Block & Inline Parser (Zero React, Zero innerHTML)
// ============================================================

const EXTERNAL_URL_RE = /^https?:\/\//i;

export function isAllowedExternalUrl(url: string): boolean {
  return EXTERNAL_URL_RE.test(url);
}

export type TableAlign = "left" | "center" | "right";
export type HeadingLevel = 1 | 2 | 3 | 4 | 5 | 6;

export interface ListItemNode {
  readonly text: string;
  readonly children: readonly ListBlock[];
}

export interface ListBlock {
  readonly kind: "list";
  readonly ordered: boolean;
  readonly start?: number;
  readonly items: readonly ListItemNode[];
}

export type MarkdownBlock =
  | { readonly kind: "code"; readonly lang: string; readonly code: string }
  | { readonly kind: "heading"; readonly level: HeadingLevel; readonly text: string }
  | { readonly kind: "hr" }
  | {
      readonly kind: "table";
      readonly headers: readonly string[];
      readonly alignments: readonly TableAlign[];
      readonly rows: readonly (readonly string[])[];
    }
  | { readonly kind: "blockquote"; readonly lines: readonly string[] }
  | ListBlock
  | { readonly kind: "paragraph"; readonly text: string };

export type InlineMarkdownNode =
  | { readonly kind: "text"; readonly text: string }
  | { readonly kind: "code"; readonly text: string; readonly offset: number }
  | { readonly kind: "link"; readonly label: string; readonly url: string; readonly offset: number }
  | { readonly kind: "bold"; readonly text: string; readonly offset: number }
  | { readonly kind: "strike"; readonly text: string; readonly offset: number }
  | { readonly kind: "italic"; readonly text: string; readonly offset: number };

const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const HR_RE = /^\s*([-*_])(?:\s*\1){2,}\s*$/;
const HEADING_RE = /^ {0,3}(#{1,6})\s+(.*)$/;
const LIST_ITEM_RE = /^(\s*)([-*+]|\d+\.)\s+(.*)$/;
const TABLE_SEP_RE = /^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)+\|?\s*$/;
const SINGLE_COL_SEP_RE = /^\s*\|\s*:?-+:?\s*\|\s*$/;

interface FenceOpen {
  readonly char: "`" | "~";
  readonly length: number;
  readonly lang: string;
}

function parseFenceOpen(line: string): FenceOpen | null {
  const match = FENCE_OPEN_RE.exec(line);
  if (!match) return null;
  const marker = match[1];
  const info = match[2];
  const char = marker[0] === "~" ? "~" : "`";
  if (char === "`" && info.includes("`")) {
    return null;
  }
  return { char, length: marker.length, lang: info.trim() };
}

function isFenceClose(line: string, fenceChar: "`" | "~", fenceLength: number): boolean {
  const withoutIndent = line.replace(/^ {0,3}/, "");
  let count = 0;
  while (count < withoutIndent.length && withoutIndent[count] === fenceChar) {
    count += 1;
  }
  if (count < fenceLength) return false;
  return /^[ \t]*$/.test(withoutIndent.slice(count));
}

function toHeadingLevel(count: number): HeadingLevel {
  return Math.min(6, Math.max(1, count)) as HeadingLevel;
}

function splitTableRow(line: string): readonly string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith("|")) {
    trimmed = trimmed.slice(1);
  }
  if (trimmed.endsWith("|") && !trimmed.endsWith("\\|")) {
    trimmed = trimmed.slice(0, -1);
  }

  const cells: string[] = [];
  let current = "";
  let codeTicks = 0;

  for (let i = 0; i < trimmed.length; i += 1) {
    const ch = trimmed[i];

    if (ch === "`") {
      let run = 1;
      while (i + run < trimmed.length && trimmed[i + run] === "`") {
        run += 1;
      }
      if (codeTicks === 0) {
        codeTicks = run;
      } else if (codeTicks === run) {
        codeTicks = 0;
      }
      current += trimmed.slice(i, i + run);
      i += run - 1;
      continue;
    }

    if (codeTicks === 0 && ch === "\\" && trimmed[i + 1] === "|") {
      current += "|";
      i += 1;
      continue;
    }

    if (codeTicks === 0 && ch === "|") {
      cells.push(current.trim());
      current = "";
      continue;
    }

    current += ch;
  }

  cells.push(current.trim());
  return cells;
}

function isTableSeparator(line: string): boolean {
  return TABLE_SEP_RE.test(line) || SINGLE_COL_SEP_RE.test(line);
}

function parseTableAlignments(line: string): readonly TableAlign[] {
  return splitTableRow(line).map((cell) => {
    const starts = cell.startsWith(":");
    const ends = cell.endsWith(":");
    if (starts && ends) return "center";
    if (ends) return "right";
    return "left";
  });
}

function parseListBlock(
  lines: readonly string[],
  startIndex: number,
  baseIndent: number
): { readonly block: ListBlock; readonly nextIndex: number } {
  const firstMatch = LIST_ITEM_RE.exec(lines[startIndex]);
  const ordered = firstMatch ? /^\d+\.$/.test(firstMatch[2]) : false;
  const parsedStart = ordered && firstMatch ? Number.parseInt(firstMatch[2], 10) : 1;
  const start = ordered && Number.isFinite(parsedStart) && parsedStart !== 1 ? parsedStart : undefined;
  const items: ListItemNode[] = [];
  let i = startIndex;

  while (i < lines.length) {
    const match = LIST_ITEM_RE.exec(lines[i]);
    if (!match) break;

    const indent = match[1].replace(/\t/g, "  ").length;
    const itemOrdered = /^\d+\.$/.test(match[2]);

    if (indent < baseIndent) break;
    if (indent > baseIndent) {
      if (items.length === 0) break;
      const nested = parseListBlock(lines, i, indent);
      const last = items[items.length - 1];
      items[items.length - 1] = {
        text: last.text,
        children: [...last.children, nested.block],
      };
      i = nested.nextIndex;
      continue;
    }

    if (itemOrdered !== ordered) break;

    items.push({ text: match[3], children: [] });
    i += 1;
  }

  return {
    block: { kind: "list", ordered, start, items },
    nextIndex: i,
  };
}

function isBlockStart(lines: readonly string[], index: number): boolean {
  const line = lines[index];
  if (line.trim() === "") return true;
  if (parseFenceOpen(line) !== null) return true;
  if (HEADING_RE.test(line)) return true;
  if (HR_RE.test(line)) return true;
  if (line.startsWith(">")) return true;
  if (LIST_ITEM_RE.test(line)) return true;
  if (
    line.includes("|") &&
    index + 1 < lines.length &&
    isTableSeparator(lines[index + 1])
  ) {
    return true;
  }
  return false;
}

export function parseMarkdownBlocks(source: string): readonly MarkdownBlock[] {
  const lines = source.replace(/\r\n/g, "\n").split("\n");
  const blocks: MarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    if (line.trim() === "") {
      i += 1;
      continue;
    }

    const fenceOpen = parseFenceOpen(line);
    if (fenceOpen !== null) {
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !isFenceClose(lines[i], fenceOpen.char, fenceOpen.length)) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length && isFenceClose(lines[i], fenceOpen.char, fenceOpen.length)) {
        i += 1;
      }
      blocks.push({ kind: "code", lang: fenceOpen.lang, code: codeLines.join("\n") });
      continue;
    }

    if (HR_RE.test(line)) {
      blocks.push({ kind: "hr" });
      i += 1;
      continue;
    }

    const headingMatch = HEADING_RE.exec(line);
    if (headingMatch) {
      const level = toHeadingLevel(headingMatch[1].length);
      blocks.push({ kind: "heading", level, text: headingMatch[2] });
      i += 1;
      continue;
    }

    if (
      line.includes("|") &&
      i + 1 < lines.length &&
      isTableSeparator(lines[i + 1])
    ) {
      const headers = splitTableRow(line);
      const alignments = parseTableAlignments(lines[i + 1]);
      const rows: (readonly string[])[] = [];
      i += 2;
      while (i < lines.length && lines[i].trim() !== "" && lines[i].includes("|")) {
        rows.push(splitTableRow(lines[i]));
        i += 1;
      }
      blocks.push({ kind: "table", headers, alignments, rows });
      continue;
    }

    if (line.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].startsWith(">")) {
        quoteLines.push(lines[i].replace(/^>\s?/, ""));
        i += 1;
      }
      blocks.push({ kind: "blockquote", lines: quoteLines });
      continue;
    }

    const listMatch = LIST_ITEM_RE.exec(line);
    if (listMatch) {
      const indent = listMatch[1].replace(/\t/g, "  ").length;
      const parsed = parseListBlock(lines, i, indent);
      blocks.push(parsed.block);
      i = parsed.nextIndex;
      continue;
    }

    const paraLines: string[] = [];
    while (i < lines.length && !isBlockStart(lines, i)) {
      paraLines.push(lines[i]);
      i += 1;
    }
    if (paraLines.length > 0) {
      blocks.push({ kind: "paragraph", text: paraLines.join("\n") });
    } else {
      i += 1;
    }
  }

  return blocks;
}

interface ParsedInlineLink {
  readonly label: string;
  readonly url: string;
  readonly endIndex: number;
}

function tryParseInlineLink(text: string, start: number): ParsedInlineLink | null {
  if (text[start] !== "[") return null;
  let closeBracket = -1;
  for (let i = start + 1; i < text.length; i += 1) {
    if (text[i] === "\\" && i + 1 < text.length) {
      i += 1;
      continue;
    }
    if (text[i] === "\n") return null;
    if (text[i] === "]") {
      closeBracket = i;
      break;
    }
  }
  if (closeBracket === -1 || text[closeBracket + 1] !== "(") return null;

  const label = text.slice(start + 1, closeBracket);
  if (label.length === 0) return null;

  let depth = 1;
  let endParen = -1;
  for (let i = closeBracket + 2; i < text.length; i += 1) {
    const ch = text[i];
    if (/\s/.test(ch)) return null;
    if (ch === "(") {
      depth += 1;
    } else if (ch === ")") {
      depth -= 1;
      if (depth === 0) {
        endParen = i;
        break;
      }
    }
  }
  if (endParen === -1) return null;

  const url = text.slice(closeBracket + 2, endParen);
  if (!isAllowedExternalUrl(url)) return null;

  return { label, url, endIndex: endParen + 1 };
}

function findClosingDelimiter(
  text: string,
  from: number,
  delimiter: "**" | "~~" | "*"
): number {
  const len = delimiter.length;
  for (let i = from; i <= text.length - len; i += 1) {
    if (text.startsWith(delimiter, i)) {
      if (delimiter === "*" && (text[i + 1] === "*" || text[i - 1] === "*")) {
        continue;
      }
      if (i > from && !/\s/.test(text[i - 1])) {
        return i;
      }
    }
  }
  return -1;
}

export function parseInlineMarkdown(text: string): readonly InlineMarkdownNode[] {
  const nodes: InlineMarkdownNode[] = [];
  let plainBuffer = "";
  let i = 0;

  const flushPlain = () => {
    if (plainBuffer.length > 0) {
      nodes.push({ kind: "text", text: plainBuffer });
      plainBuffer = "";
    }
  };

  while (i < text.length) {
    const ch = text[i];

    if (ch === "`") {
      let tickCount = 1;
      while (i + tickCount < text.length && text[i + tickCount] === "`") {
        tickCount += 1;
      }
      const closer = "`".repeat(tickCount);
      let closeIdx = text.indexOf(closer, i + tickCount);
      while (
        closeIdx !== -1 &&
        (text[closeIdx - 1] === "`" || text[closeIdx + tickCount] === "`")
      ) {
        closeIdx = text.indexOf(closer, closeIdx + 1);
      }
      if (closeIdx !== -1 && closeIdx > i + tickCount) {
        flushPlain();
        nodes.push({ kind: "code", text: text.slice(i + tickCount, closeIdx), offset: i });
        i = closeIdx + tickCount;
        continue;
      }
    }

    if (ch === "[") {
      const link = tryParseInlineLink(text, i);
      if (link !== null) {
        flushPlain();
        nodes.push({ kind: "link", label: link.label, url: link.url, offset: i });
        i = link.endIndex;
        continue;
      }
    }

    if (ch === "*" && text[i + 1] === "*" && i + 2 < text.length && !/\s/.test(text[i + 2])) {
      const closeIdx = findClosingDelimiter(text, i + 2, "**");
      if (closeIdx !== -1) {
        flushPlain();
        nodes.push({ kind: "bold", text: text.slice(i + 2, closeIdx), offset: i });
        i = closeIdx + 2;
        continue;
      }
    }

    if (ch === "~" && text[i + 1] === "~" && i + 2 < text.length && !/\s/.test(text[i + 2])) {
      const closeIdx = findClosingDelimiter(text, i + 2, "~~");
      if (closeIdx !== -1) {
        flushPlain();
        nodes.push({ kind: "strike", text: text.slice(i + 2, closeIdx), offset: i });
        i = closeIdx + 2;
        continue;
      }
    }

    if (
      ch === "*" &&
      text[i + 1] !== "*" &&
      i + 1 < text.length &&
      !/\s/.test(text[i + 1])
    ) {
      const closeIdx = findClosingDelimiter(text, i + 1, "*");
      if (closeIdx !== -1) {
        flushPlain();
        nodes.push({ kind: "italic", text: text.slice(i + 1, closeIdx), offset: i });
        i = closeIdx + 1;
        continue;
      }
    }

    plainBuffer += ch;
    i += 1;
  }

  flushPlain();
  return nodes;
}
