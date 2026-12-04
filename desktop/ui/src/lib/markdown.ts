// ============================================================
// GFM Markdown Renderer (micromark + GFM + strict URI hygiene)
// ============================================================

import { micromark } from "micromark";
import { gfm, gfmHtml } from "micromark-extension-gfm";
import { sanitizeUri } from "micromark-util-sanitize-uri";

const ALLOWED_EXTERNAL_URL_RE = /^https?:\/\//i;
const DANGEROUS_SCHEME_RE = /^(?:javascript|vbscript|data|blob):/i;

export function isAllowedExternalUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed || DANGEROUS_SCHEME_RE.test(trimmed)) return false;
  return ALLOWED_EXTERNAL_URL_RE.test(trimmed);
}

export function sanitizeMarkdownHref(rawHref: string): string | null {
  const decoded = rawHref
    .replace(/&amp;/gi, "&")
    .replace(/&#x([0-9a-f]+);/gi, (_, hex) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, dec) => String.fromCodePoint(parseInt(dec, 10)))
    .replace(/[\u0000-\u001f\u007f\s]+/g, "")
    .trim();
  if (!decoded || DANGEROUS_SCHEME_RE.test(decoded)) return null;
  if (ALLOWED_EXTERNAL_URL_RE.test(decoded)) {
    return sanitizeUri(rawHref.trim());
  }
  return null;
}

export type MarkdownSegment =
  | { readonly kind: "html"; readonly html: string }
  | { readonly kind: "code"; readonly lang: string; readonly code: string };

const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

function parseFenceOpen(line: string): { char: "`" | "~"; length: number; lang: string } | null {
  const match = FENCE_OPEN_RE.exec(line);
  if (!match) return null;
  const marker = match[1];
  const info = match[2];
  const char = marker[0] === "~" ? "~" : "`";
  if (char === "`" && info.includes("`")) return null;
  return { char, length: marker.length, lang: info.trim().split(/\s+/)[0] ?? "" };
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

function sanitizeRenderedLinks(html: string): string {
  return html.replace(/<a\s+([^>]*?)href="([^"]*)"([^>]*)>/gi, (_full, before: string, href: string, after: string) => {
    const safe = sanitizeMarkdownHref(href);
    if (!safe) {
      return `<span class="pi-md-blocked-link">`;
    }
    return `<a ${before}href="${safe}" target="_blank" rel="noopener noreferrer"${after}>`;
  }).replace(/<span class="pi-md-blocked-link">([\s\S]*?)<\/a>/gi, '<span class="pi-md-blocked-link">$1</span>');
}

function wrapRenderedTables(html: string): string {
  return html
    .replace(/<table>/g, '<div class="pi-md-table-wrap"><table class="pi-md-table">')
    .replace(/<\/table>/g, "</table></div>");
}

function renderGfmChunk(markdown: string): string {
  const rawHtml = micromark(markdown, {
    allowDangerousHtml: false,
    extensions: [gfm()],
    htmlExtensions: [gfmHtml()],
  });
  return wrapRenderedTables(sanitizeRenderedLinks(rawHtml));
}

/**
 * Splits fenced code blocks into React-rendered CodeBlock segments (for copy
 * button, syntax highlight guard, and content-visibility) while rendering all
 * prose, tables, lists, task lists, blockquotes, and nested inline GFM via
 * micromark with omitHtml (`allowDangerousHtml: false`) and URI sanitization.
 */
export function parseMarkdownSegments(source: string): readonly MarkdownSegment[] {
  if (!source) return [];
  const normalized = source.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  const segments: MarkdownSegment[] = [];
  let proseLines: string[] = [];

  const flushProse = () => {
    if (proseLines.length === 0) return;
    const chunk = proseLines.join("\n");
    proseLines = [];
    if (chunk.trim().length === 0) return;
    const html = renderGfmChunk(chunk);
    if (html.trim().length > 0) {
      segments.push({ kind: "html", html });
    }
  };

  let i = 0;
  while (i < lines.length) {
    const fence = parseFenceOpen(lines[i]);
    if (fence) {
      flushProse();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !isFenceClose(lines[i], fence.char, fence.length)) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1;
      segments.push({
        kind: "code",
        lang: fence.lang,
        code: codeLines.join("\n"),
      });
      continue;
    }
    proseLines.push(lines[i]);
    i += 1;
  }

  flushProse();
  return segments;
}

/**
 * Strips markdown syntax for collapsed 1-line previews (thinking rows,
 * subagent cards) so raw `**`, `#`, backticks, or link syntax never leak.
 */
export function stripMarkdownToPlainText(markdown: string): string {
  if (!markdown) return "";
  return markdown
    .replace(/\r\n?/g, "\n")
    .replace(/```[\s\S]*?```/g, (block) =>
      block.replace(/^```[^\n]*\n?/, "").replace(/```$/, "")
    )
    .replace(/^ {0,3}#{1,6}\s+/gm, "")
    .replace(/^ {0,3}>\s?/gm, "")
    .replace(/^ {0,3}(?:[-*+]|\d+\.)\s+(?:\[[ xX]\]\s+)?/gm, "")
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/`+([^`]+)`+/g, "$1")
    .replace(/(\*\*|__)(.*?)\1/g, "$2")
    .replace(/~~(.*?)~~/g, "$1")
    .replace(/(^|[\s(])([*_])([^\s*_](?:.*?[^\s*_])?)\2(?=[\s).,!?:;]|$)/g, "$1$3")
    .replace(/\\([\\`*_{}[\]()#+\-.!>~|])/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

/**
 * Splits thinking markdown on line breaks before stripping syntax and joins
 * distinct non-empty lines/headings with ` · ` instead of collapsing `\n\n`
 * into a single space.
 */
export function extractThinkingPreview(markdown: string): string {
  if (!markdown) return "";
  const lines = markdown
    .replace(/\r\n?/g, "\n")
    .replace(/^ {0,3}(?:`{3,}|~{3,})[^\n]*$/gm, "")
    .split("\n");
  const parts: string[] = [];
  for (const rawLine of lines) {
    const cleaned = stripMarkdownToPlainText(rawLine);
    if (!cleaned) continue;
    if (parts[parts.length - 1] !== cleaned) {
      parts.push(cleaned);
    }
  }
  return parts.join(" · ");
}
