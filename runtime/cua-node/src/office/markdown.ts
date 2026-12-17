export type InlineSpan =
  | { readonly type: "text"; readonly text: string }
  | { readonly type: "bold"; readonly text: string }
  | { readonly type: "italic"; readonly text: string }
  | { readonly type: "boldItalic"; readonly text: string }
  | { readonly type: "code"; readonly text: string }
  | { readonly type: "strike"; readonly text: string }
  | { readonly type: "link"; readonly text: string; readonly href: string };

export interface ListItem {
  readonly text: string;
  readonly indent: number;
}

export type MarkdownBlock =
  | { readonly type: "heading"; readonly level: 1 | 2 | 3 | 4 | 5 | 6; readonly text: string }
  | { readonly type: "paragraph"; readonly text: string }
  | { readonly type: "table"; readonly rows: ReadonlyArray<ReadonlyArray<string>> }
  | { readonly type: "code"; readonly language: string; readonly code: string }
  | { readonly type: "list"; readonly ordered: boolean; readonly items: ReadonlyArray<ListItem> }
  | { readonly type: "blockquote"; readonly lines: ReadonlyArray<string> }
  | { readonly type: "hr" };

export function isSafeUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed || /[\u0000-\u001f\u007f]/u.test(trimmed)) return false;
  if (trimmed.startsWith("//")) return false;
  if (trimmed.startsWith("#") || trimmed.startsWith("/")) return true;
  const schemeMatch = /^([A-Za-z][A-Za-z0-9+.-]*):/u.exec(trimmed);
  if (!schemeMatch) return true;
  const scheme = (schemeMatch[1] ?? "").toLowerCase();
  return scheme === "http" || scheme === "https" || scheme === "mailto";
}

export function splitTableRow(line: string): string[] {
  const trimmed = line.trim();
  const inner =
    trimmed.startsWith("|") && trimmed.endsWith("|")
      ? trimmed.slice(1, -1)
      : trimmed;
  const cells: string[] = [];
  let current = "";
  for (let i = 0; i < inner.length; i += 1) {
    const ch = inner[i];
    if (ch === "\\" && inner[i + 1] === "|") {
      current += "|";
      i += 1;
    } else if (ch === "|") {
      cells.push(current.trim());
      current = "";
    } else {
      current += ch;
    }
  }
  cells.push(current.trim());
  return cells;
}

export function isTableSeparatorRow(cells: ReadonlyArray<string>): boolean {
  return cells.length > 0 && cells.every((cell) => /^:?-{1,}:?$/u.test(cell.replace(/\s+/gu, "")));
}

function isPipeTableLine(line: string): boolean {
  const trimmed = line.trim();
  return trimmed.length >= 2 && trimmed.startsWith("|") && trimmed.endsWith("|");
}

export function parseMarkdownBlocks(markdown: string): MarkdownBlock[] {
  const lines = markdown.replace(/\r\n/gu, "\n").replace(/\r/gu, "\n").split("\n");
  const blocks: MarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const rawLine = lines[i] ?? "";
    const trimmed = rawLine.trim();

    if (trimmed === "") {
      i += 1;
      continue;
    }

    const fenceMatch = /^(```+|~~~+)\s*([^\s`~]*)/u.exec(trimmed);
    if (fenceMatch) {
      const fence = fenceMatch[1] ?? "```";
      const fenceChar = fence[0] ?? "`";
      const language = fenceMatch[2] ?? "";
      i += 1;
      const codeLines: string[] = [];
      const closePattern = fenceChar === "`" ? /^`+\s*$/u : /^~+\s*$/u;
      while (i < lines.length) {
        const candidate = lines[i] ?? "";
        const closeTrimmed = candidate.trim();
        if (
          closeTrimmed.length >= fence.length &&
          closeTrimmed.startsWith(fenceChar.repeat(fence.length)) &&
          closePattern.test(closeTrimmed)
        ) {
          i += 1;
          break;
        }
        codeLines.push(candidate);
        i += 1;
      }
      blocks.push({ type: "code", language, code: codeLines.join("\n") });
      continue;
    }

    if (/^(?:-{3,}|\*{3,}|_{3,})\s*$/u.test(trimmed)) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    const headingMatch = /^(#{1,6})\s+(.+?)(?:\s+#+)?\s*$/u.exec(trimmed);
    if (headingMatch) {
      const level = Math.min(6, Math.max(1, (headingMatch[1] ?? "#").length)) as
        | 1
        | 2
        | 3
        | 4
        | 5
        | 6;
      blocks.push({ type: "heading", level, text: (headingMatch[2] ?? "").trim() });
      i += 1;
      continue;
    }

    if (isPipeTableLine(rawLine)) {
      const rows: string[][] = [];
      while (i < lines.length && isPipeTableLine(lines[i] ?? "")) {
        const cells = splitTableRow(lines[i] ?? "");
        if (!isTableSeparatorRow(cells)) {
          rows.push(cells);
        }
        i += 1;
      }
      if (rows.length > 0) {
        blocks.push({ type: "table", rows });
      }
      continue;
    }

    if (trimmed.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && (lines[i] ?? "").trim().startsWith(">")) {
        quoteLines.push((lines[i] ?? "").trim().replace(/^>\s?/u, ""));
        i += 1;
      }
      blocks.push({ type: "blockquote", lines: quoteLines });
      continue;
    }

    const bulletMatch = /^(\s*)[-*+]\s+(.*)$/u.exec(rawLine);
    const orderedMatch = /^(\s*)\d+[.)]\s+(.*)$/u.exec(rawLine);
    if (bulletMatch || orderedMatch) {
      const ordered = orderedMatch !== null;
      const items: ListItem[] = [];
      const matcher = ordered ? /^(\s*)\d+[.)]\s+(.*)$/u : /^(\s*)[-*+]\s+(.*)$/u;
      while (i < lines.length) {
        const match = matcher.exec(lines[i] ?? "");
        if (!match) break;
        const spaces = (match[1] ?? "").replace(/\t/gu, "  ").length;
        items.push({ indent: Math.min(3, Math.floor(spaces / 2)), text: (match[2] ?? "").trim() });
        i += 1;
      }
      blocks.push({ type: "list", ordered, items });
      continue;
    }

    const paraLines: string[] = [rawLine.trim()];
    i += 1;
    while (i < lines.length) {
      const next = lines[i] ?? "";
      const nextTrimmed = next.trim();
      if (
        nextTrimmed === "" ||
        /^(?:```+|~~~+|#{1,6}\s|(?:-{3,}|\*{3,}|_{3,})\s*$|>\s?|\s*[-*+]\s+|\s*\d+[.)]\s+)/u.test(
          next,
        ) ||
        isPipeTableLine(next)
      ) {
        break;
      }
      paraLines.push(nextTrimmed);
      i += 1;
    }
    blocks.push({ type: "paragraph", text: paraLines.join("\n") });
  }

  return blocks;
}

export function parseInline(text: string): InlineSpan[] {
  const spans: InlineSpan[] = [];
  let plain = "";
  let i = 0;

  const flushPlain = () => {
    if (plain.length > 0) {
      spans.push({ type: "text", text: plain });
      plain = "";
    }
  };

  while (i < text.length) {
    const ch = text[i] ?? "";

    if (ch === "\\" && i + 1 < text.length && /[\\`*_{}[\]()#+\-.!|~]/u.test(text[i + 1] ?? "")) {
      plain += text[i + 1] ?? "";
      i += 2;
      continue;
    }

    if (ch === "`") {
      const end = text.indexOf("`", i + 1);
      if (end !== -1) {
        flushPlain();
        spans.push({ type: "code", text: text.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }

    if (ch === "[") {
      const closeBracket = text.indexOf("]", i + 1);
      if (closeBracket !== -1 && text[closeBracket + 1] === "(") {
        const closeParen = text.indexOf(")", closeBracket + 2);
        if (closeParen !== -1) {
          const label = text.slice(i + 1, closeBracket);
          const href = text.slice(closeBracket + 2, closeParen).trim();
          flushPlain();
          if (isSafeUrl(href)) {
            spans.push({ type: "link", text: label || href, href });
          } else {
            spans.push({ type: "text", text: label || href });
          }
          i = closeParen + 1;
          continue;
        }
      }
    }

    if (text.startsWith("***", i)) {
      const end = text.indexOf("***", i + 3);
      if (end !== -1 && end > i + 3) {
        flushPlain();
        spans.push({ type: "boldItalic", text: text.slice(i + 3, end) });
        i = end + 3;
        continue;
      }
    }

    if (text.startsWith("**", i)) {
      const end = text.indexOf("**", i + 2);
      if (end !== -1 && end > i + 2) {
        flushPlain();
        spans.push({ type: "bold", text: text.slice(i + 2, end) });
        i = end + 2;
        continue;
      }
    }

    if (text.startsWith("~~", i)) {
      const end = text.indexOf("~~", i + 2);
      if (end !== -1 && end > i + 2) {
        flushPlain();
        spans.push({ type: "strike", text: text.slice(i + 2, end) });
        i = end + 2;
        continue;
      }
    }

    if (ch === "*" && text[i + 1] !== "*") {
      const end = text.indexOf("*", i + 1);
      if (end !== -1 && end > i + 1 && text[end + 1] !== "*") {
        flushPlain();
        spans.push({ type: "italic", text: text.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }

    plain += ch;
    i += 1;
  }

  flushPlain();
  return spans;
}

export function stripMarkdownFormatting(text: string): string {
  return parseInline(text)
    .map((span) => span.text)
    .join("");
}

export function formatMarkdownTable(rows: ReadonlyArray<ReadonlyArray<string>>): string {
  if (rows.length === 0) return "";
  const cols = Math.max(...rows.map((row) => row.length), 1);
  return rows
    .map((row, rowIndex) => {
      const padded: string[] = [];
      for (let c = 0; c < cols; c += 1) {
        const cell = row[c] ?? "";
        padded.push(cell.replace(/\|/gu, "\\|").replace(/\r?\n/gu, " "));
      }
      const line = `| ${padded.join(" | ")} |`;
      return rowIndex === 0 ? `${line}\n|${" --- |".repeat(cols)}` : line;
    })
    .join("\n");
}
