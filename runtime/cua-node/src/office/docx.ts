import {
  formatMarkdownTable,
  parseInline,
  parseMarkdownBlocks,
  stripMarkdownFormatting,
} from "./markdown.ts";
import {
  attr,
  childElements,
  descendants,
  escapeXml,
  firstChild,
  isXmlElement,
  parseRelationships,
  parseXml,
  readZipText,
  relIdAttr,
  textContent,
  unzipOoxml,
  zipOoxml,
  type XmlElement,
} from "./xml.ts";

export interface DocxReadResult {
  readonly format: "docx";
  readonly markdown: string;
  readonly paragraphs: ReadonlyArray<string>;
  readonly tables: ReadonlyArray<ReadonlyArray<ReadonlyArray<string>>>;
}

export interface DocxWriteInput {
  readonly markdown: string;
  readonly title?: string | undefined;
  readonly author?: string | undefined;
}

function parseNumberingFormats(numberingXml: string | null): Map<string, boolean> {
  // Maps numId -> ordered (true for decimal/roman/letter, false for bullet)
  const orderedByNumId = new Map<string, boolean>();
  if (!numberingXml) return orderedByNumId;
  const root = parseXml(numberingXml);
  if (!root) return orderedByNumId;

  const abstractOrdered = new Map<string, boolean>();
  for (const abs of childElements(root, "abstractNum")) {
    const absId = attr(abs, "abstractNumId");
    if (!absId) continue;
    const lvl0 =
      childElements(abs, "lvl").find((lvl) => attr(lvl, "ilvl") === "0") ??
      firstChild(abs, "lvl");
    const numFmt = lvl0 ? firstChild(lvl0, "numFmt") : undefined;
    const val = (numFmt ? attr(numFmt, "val") : "") ?? "";
    abstractOrdered.set(absId, val !== "" && val !== "bullet" && val !== "none");
  }

  for (const num of childElements(root, "num")) {
    const numId = attr(num, "numId");
    const absRef = firstChild(num, "abstractNumId");
    const absId = absRef ? attr(absRef, "val") : undefined;
    if (numId && absId && abstractOrdered.has(absId)) {
      orderedByNumId.set(numId, abstractOrdered.get(absId) === true);
    }
  }
  return orderedByNumId;
}

function isToggleEnabled(rPr: XmlElement | undefined, name: string): boolean {
  if (!rPr) return false;
  const flag = firstChild(rPr, name);
  if (!flag) return false;
  const val = attr(flag, "val");
  return val === undefined || (val !== "0" && val !== "false");
}

function isMonospaceRun(rPr: XmlElement | undefined): boolean {
  if (!rPr) return false;
  const fonts = firstChild(rPr, "rFonts");
  if (!fonts) return false;
  const fontName = (attr(fonts, "ascii") ?? attr(fonts, "hAnsi") ?? "").toLowerCase();
  return (
    fontName.includes("consolas") ||
    fontName.includes("courier") ||
    fontName.includes("mono") ||
    fontName.includes("menlo")
  );
}

function renderRunElement(runEl: XmlElement): string {
  const parts: string[] = [];
  for (const child of runEl.children) {
    if (!isXmlElement(child)) continue;
    if (child.localName === "t") {
      parts.push(textContent(child));
    } else if (child.localName === "tab") {
      parts.push("\t");
    } else if (child.localName === "br" || child.localName === "cr") {
      parts.push("\n");
    }
  }
  const raw = parts.join("");
  if (!raw) return "";
  const rPr = firstChild(runEl, "rPr");
  const bold = isToggleEnabled(rPr, "b");
  const italic = isToggleEnabled(rPr, "i");
  const strike = isToggleEnabled(rPr, "strike");
  const code = isMonospaceRun(rPr);

  if (code && !bold && !italic) return `\`${raw}\``;
  let formatted = raw;
  if (bold && italic) formatted = `***${formatted}***`;
  else if (bold) formatted = `**${formatted}**`;
  else if (italic) formatted = `*${formatted}*`;
  if (strike) formatted = `~~${formatted}~~`;
  return formatted;
}

function renderParagraphRuns(
  pEl: XmlElement,
  rels: Map<string, { target: string; type: string }>,
): string {
  const parts: string[] = [];
  for (const child of pEl.children) {
    if (!isXmlElement(child)) continue;
    if (child.localName === "r") {
      parts.push(renderRunElement(child));
    } else if (child.localName === "hyperlink") {
      const relId = relIdAttr(child) ?? attr(child, "id");
      const target = relId ? rels.get(relId)?.target : undefined;
      const linkText = childElements(child, "r")
        .map((runEl) =>
          childElements(runEl, "t")
            .map((t) => textContent(t))
            .join(""),
        )
        .join("")
        .trim();
      if (target && linkText) {
        parts.push(`[${linkText}](${target})`);
      } else if (linkText) {
        parts.push(linkText);
      }
    } else if (child.localName === "ins" || child.localName === "sdt") {
      for (const nestedRun of descendants(child, "r")) {
        parts.push(renderRunElement(nestedRun));
      }
    }
  }
  return parts.join("");
}

function renderDocxParagraph(
  pEl: XmlElement,
  rels: Map<string, { target: string; type: string }>,
  numberingFormats: Map<string, boolean>,
): string {
  const pPr = firstChild(pEl, "pPr");
  const pStyle = pPr ? firstChild(pPr, "pStyle") : undefined;
  const styleVal = (pStyle ? attr(pStyle, "val") : "") ?? "";
  const text = renderParagraphRuns(pEl, rels).trim();

  if (/^Title$/iu.test(styleVal)) {
    return text ? `# ${text}` : "";
  }
  const headingMatch = /^Heading(\d)$/iu.exec(styleVal);
  if (headingMatch) {
    const level = Math.min(6, Math.max(1, Number(headingMatch[1])));
    return text ? `${"#".repeat(level)} ${text}` : "";
  }
  const outlineLvl = pPr ? firstChild(pPr, "outlineLvl") : undefined;
  if (outlineLvl) {
    const lvl = Number(attr(outlineLvl, "val"));
    if (Number.isInteger(lvl) && lvl >= 0 && lvl <= 5 && text) {
      return `${"#".repeat(lvl + 1)} ${text}`;
    }
  }

  const numPr = pPr ? firstChild(pPr, "numPr") : undefined;
  const isBulletStyle = /^ListBullet/iu.test(styleVal);
  const isNumberStyle = /^ListNumber/iu.test(styleVal);
  if (numPr || isBulletStyle || isNumberStyle) {
    if (!text) return "";
    const ilvlEl = numPr ? firstChild(numPr, "ilvl") : undefined;
    const ilvl = Math.max(0, Number(ilvlEl ? attr(ilvlEl, "val") : "0") || 0);
    const numIdEl = numPr ? firstChild(numPr, "numId") : undefined;
    const numId = numIdEl ? attr(numIdEl, "val") : undefined;
    const ordered = isNumberStyle || (numId !== undefined && numberingFormats.get(numId) === true);
    return `${"  ".repeat(ilvl)}${ordered ? "1." : "-"} ${text}`;
  }

  if (/Quote/iu.test(styleVal) && text) {
    return `> ${text}`;
  }

  return text;
}

function extractDocxTable(
  tblEl: XmlElement,
  rels: Map<string, { target: string; type: string }>,
): string[][] {
  const rows: string[][] = [];
  for (const tr of childElements(tblEl, "tr")) {
    const cells: string[] = [];
    for (const tc of childElements(tr, "tc")) {
      const cellText = childElements(tc, "p")
        .map((p) => renderParagraphRuns(p, rels).trim())
        .filter(Boolean)
        .join(" ");
      cells.push(cellText);
    }
    if (cells.length > 0) rows.push(cells);
  }
  return rows;
}

function collectDocxBodyBlocks(container: XmlElement, out: XmlElement[]): void {
  for (const child of container.children) {
    if (!isXmlElement(child)) continue;
    if (child.localName === "tbl" || child.localName === "p") {
      out.push(child);
    } else if (child.localName === "sdt") {
      const content = firstChild(child, "sdtContent");
      if (content) collectDocxBodyBlocks(content, out);
    }
  }
}

export function readDocxEntries(entries: Record<string, Uint8Array>): DocxReadResult {
  const docXml = readZipText(entries, "word/document.xml");
  if (!docXml) throw new Error("Invalid .docx archive: missing word/document.xml");

  const root = parseXml(docXml);
  if (!root) throw new Error("Invalid .docx archive: failed to parse word/document.xml");
  const body = firstChild(root, "body") ?? root;

  const rels = parseRelationships(readZipText(entries, "word/_rels/document.xml.rels"));
  const numberingFormats = parseNumberingFormats(readZipText(entries, "word/numbering.xml"));

  const lines: string[] = [];
  const paragraphs: string[] = [];
  const tables: string[][][] = [];
  const blocks: XmlElement[] = [];
  collectDocxBodyBlocks(body, blocks);

  for (const child of blocks) {
    if (child.localName === "tbl") {
      const rows = extractDocxTable(child, rels);
      if (rows.length > 0) {
        tables.push(rows);
        lines.push(formatMarkdownTable(rows));
        lines.push("");
      }
    } else if (child.localName === "p") {
      const line = renderDocxParagraph(child, rels, numberingFormats);
      if (line) {
        paragraphs.push(line);
        lines.push(line);
      } else if (lines.at(-1) !== "") {
        lines.push("");
      }
    }
  }

  const markdown = lines.join("\n").replace(/\n{3,}/gu, "\n\n").trim();
  return { format: "docx", markdown, paragraphs, tables };
}

export function readDocx(bytes: Uint8Array): DocxReadResult {
  return readDocxEntries(unzipOoxml(bytes));
}

interface DocxLinkState {
  nextRelId: number;
  links: Array<{ id: string; target: string }>;
}

function docxRun(text: string, props = ""): string {
  const rPr = props ? `<w:rPr>${props}</w:rPr>` : "";
  return `<w:r>${rPr}<w:t xml:space="preserve">${escapeXml(text)}</w:t></w:r>`;
}

function renderInlineToDocxXml(text: string, linkState: DocxLinkState, forceBold = false): string {
  const spans = parseInline(text);
  let xml = "";
  for (const span of spans) {
    if (span.type === "text") {
      xml += docxRun(span.text, forceBold ? "<w:b/>" : "");
    } else if (span.type === "bold") {
      xml += docxRun(span.text, "<w:b/>");
    } else if (span.type === "italic") {
      xml += docxRun(span.text, forceBold ? "<w:b/><w:i/>" : "<w:i/>");
    } else if (span.type === "boldItalic") {
      xml += docxRun(span.text, "<w:b/><w:i/>");
    } else if (span.type === "strike") {
      xml += docxRun(span.text, forceBold ? "<w:b/><w:strike/>" : "<w:strike/>");
    } else if (span.type === "code") {
      xml += docxRun(
        span.text,
        `${forceBold ? "<w:b/>" : ""}<w:rFonts w:ascii="Consolas" w:hAnsi="Consolas"/><w:shd w:val="clear" w:color="auto" w:fill="F2F2F2"/>`,
      );
    } else if (span.type === "link") {
      const id = `rId${linkState.nextRelId}`;
      linkState.nextRelId += 1;
      linkState.links.push({ id, target: span.href });
      xml += `<w:hyperlink r:id="${id}">${docxRun(span.text, `${forceBold ? "<w:b/>" : ""}<w:color w:val="0563C1"/><w:u w:val="single"/>`)}</w:hyperlink>`;
    }
  }
  return xml;
}

function renderDocxTableXml(
  rows: ReadonlyArray<ReadonlyArray<string>>,
  linkState: DocxLinkState,
): string {
  if (rows.length === 0) return "";
  const cols = Math.max(...rows.map((row) => row.length), 1);
  const totalWidth = 9360;
  const colWidths = Array.from({ length: cols }, (_, ci) => {
    const maxLen = Math.max(
      ...rows.map((row) => stripMarkdownFormatting(row[ci] ?? "").length),
      4,
    );
    return Math.min(3600, Math.max(1000, maxLen * 110));
  });
  const sumWidth = colWidths.reduce((acc, w) => acc + w, 0);
  const scaled = colWidths.map((w) => Math.max(600, Math.floor((w / sumWidth) * totalWidth)));

  let xml = "<w:tbl>";
  xml +=
    '<w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="5000" w:type="pct"/>' +
    '<w:tblBorders>' +
    '<w:top w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/>' +
    '<w:left w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/>' +
    '<w:bottom w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/>' +
    '<w:right w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/>' +
    '<w:insideH w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/>' +
    '<w:insideV w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/>' +
    "</w:tblBorders></w:tblPr>";
  xml += "<w:tblGrid>";
  for (const w of scaled) xml += `<w:gridCol w:w="${w}"/>`;
  xml += "</w:tblGrid>";

  for (let r = 0; r < rows.length; r += 1) {
    const row = rows[r] ?? [];
    const isHeader = r === 0;
    xml += "<w:tr>";
    for (let c = 0; c < cols; c += 1) {
      const cell = row[c] ?? "";
      const width = scaled[c] ?? Math.floor(totalWidth / cols);
      xml += `<w:tc><w:tcPr><w:tcW w:w="${width}" w:type="dxa"/>`;
      if (isHeader) xml += '<w:shd w:val="clear" w:color="auto" w:fill="D9E2F3"/>';
      xml += "</w:tcPr>";
      xml += `<w:p><w:pPr><w:spacing w:after="0"/></w:pPr>${renderInlineToDocxXml(cell, linkState, isHeader)}</w:p>`;
      xml += "</w:tc>";
    }
    xml += "</w:tr>";
  }
  xml += "</w:tbl>";
  return xml;
}

function buildDocxBodyXml(markdown: string, linkState: DocxLinkState): string {
  const blocks = parseMarkdownBlocks(markdown);
  const parts: string[] = [];

  for (const block of blocks) {
    if (block.type === "heading") {
      const level = Math.min(6, Math.max(1, block.level));
      const before = level === 1 ? 360 : level === 2 ? 240 : 160;
      parts.push(
        `<w:p><w:pPr><w:pStyle w:val="Heading${level}"/><w:spacing w:before="${before}" w:after="80"/></w:pPr>${renderInlineToDocxXml(block.text, linkState)}</w:p>`,
      );
    } else if (block.type === "paragraph") {
      const lines = block.text.split("\n");
      const content = lines
        .map((line) => renderInlineToDocxXml(line, linkState))
        .join("<w:r><w:br/></w:r>");
      parts.push(`<w:p><w:pPr><w:spacing w:after="120"/></w:pPr>${content}</w:p>`);
    } else if (block.type === "hr") {
      parts.push(
        '<w:p><w:pPr><w:pBdr><w:bottom w:val="single" w:sz="6" w:space="1" w:color="AAAAAA"/></w:pBdr></w:pPr></w:p>',
      );
    } else if (block.type === "list") {
      const numId = block.ordered ? "2" : "1";
      const style = block.ordered ? "ListNumber" : "ListBullet";
      for (const item of block.items) {
        parts.push(
          `<w:p><w:pPr><w:pStyle w:val="${style}"/><w:numPr><w:ilvl w:val="${item.indent}"/><w:numId w:val="${numId}"/></w:numPr><w:spacing w:after="60"/></w:pPr>${renderInlineToDocxXml(item.text, linkState)}</w:p>`,
        );
      }
    } else if (block.type === "blockquote") {
      for (const line of block.lines) {
        parts.push(
          `<w:p><w:pPr><w:pStyle w:val="Quote"/><w:pBdr><w:left w:val="single" w:sz="18" w:space="8" w:color="4F81BD"/></w:pBdr><w:ind w:left="360"/><w:shd w:val="clear" w:color="auto" w:fill="F7F9FC"/></w:pPr>${renderInlineToDocxXml(line, linkState)}</w:p>`,
        );
      }
    } else if (block.type === "code") {
      for (const codeLine of block.code.split("\n")) {
        parts.push(
          `<w:p><w:pPr><w:spacing w:after="0"/><w:shd w:val="clear" w:color="auto" w:fill="F8F8F8"/></w:pPr>${docxRun(codeLine || " ", '<w:rFonts w:ascii="Consolas" w:hAnsi="Consolas"/><w:sz w:val="19"/>')}</w:p>`,
        );
      }
    } else if (block.type === "table") {
      parts.push(renderDocxTableXml(block.rows, linkState));
    }
  }

  parts.push(
    '<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr>',
  );
  return parts.join("");
}

const DOCX_CONTENT_TYPES = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/>
  <Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>
  <Override PartName="/word/fontTable.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.fontTable+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
  <Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>
</Types>`;

const DOCX_ROOT_RELS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>`;

const DOCX_STYLES = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/><w:szCs w:val="22"/></w:rPr></w:rPrDefault>
    <w:pPrDefault><w:pPr><w:spacing w:after="120" w:line="276" w:lineRule="auto"/></w:pPr></w:pPrDefault>
  </w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:b/><w:color w:val="365F91"/><w:sz w:val="32"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="1"/></w:pPr><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:b/><w:color w:val="4F81BD"/><w:sz w:val="26"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="2"/></w:pPr><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:b/><w:color w:val="4F81BD"/><w:sz w:val="24"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading4"><w:name w:val="heading 4"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="3"/></w:pPr><w:rPr><w:rFonts w:ascii="Cambria" w:hAnsi="Cambria"/><w:b/><w:i/><w:color w:val="4F81BD"/><w:sz w:val="22"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading5"><w:name w:val="heading 5"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="4"/></w:pPr><w:rPr><w:b/><w:color w:val="4F81BD"/><w:sz w:val="22"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading6"><w:name w:val="heading 6"/><w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="5"/></w:pPr><w:rPr><w:i/><w:color w:val="4F81BD"/><w:sz w:val="22"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="ListBullet"><w:name w:val="List Bullet"/><w:basedOn w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="ListNumber"><w:name w:val="List Number"/><w:basedOn w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="Quote"><w:name w:val="Quote"/><w:basedOn w:val="Normal"/><w:rPr><w:i/><w:color w:val="333333"/></w:rPr></w:style>
  <w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style>
</w:styles>`;

const DOCX_NUMBERING = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="&#x2022;"/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="o"/><w:pPr><w:ind w:left="1440" w:hanging="360"/></w:pPr></w:lvl>
    <w:lvl w:ilvl="2"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="-"/><w:pPr><w:ind w:left="2160" w:hanging="360"/></w:pPr></w:lvl>
    <w:lvl w:ilvl="3"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="-"/><w:pPr><w:ind w:left="2880" w:hanging="360"/></w:pPr></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="2">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%2."/><w:pPr><w:ind w:left="1440" w:hanging="360"/></w:pPr></w:lvl>
    <w:lvl w:ilvl="2"><w:start w:val="1"/><w:numFmt w:val="lowerRoman"/><w:lvlText w:val="%3."/><w:pPr><w:ind w:left="2160" w:hanging="360"/></w:pPr></w:lvl>
    <w:lvl w:ilvl="3"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%4."/><w:pPr><w:ind w:left="2880" w:hanging="360"/></w:pPr></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
  <w:num w:numId="2"><w:abstractNumId w:val="2"/></w:num>
</w:numbering>`;

const DOCX_SETTINGS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:zoom w:percent="100"/>
</w:settings>`;

const DOCX_FONT_TABLE = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:font w:name="Calibri"/>
  <w:font w:name="Cambria"/>
  <w:font w:name="Consolas"/>
</w:fonts>`;

const DOCX_APP_PROPS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">
  <Application>sky-cua office-tools</Application>
</Properties>`;

export function writeDocx(input: DocxWriteInput): Buffer {
  const linkState: DocxLinkState = { nextRelId: 5, links: [] };
  const bodyXml = buildDocxBodyXml(input.markdown, linkState);
  const documentXml =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" ' +
    'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
    `<w:body>${bodyXml}</w:body></w:document>`;

  const relEntries = [
    '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>',
    '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>',
    '<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>',
    '<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/fontTable" Target="fontTable.xml"/>',
    ...linkState.links.map(
      (link) =>
        `<Relationship Id="${link.id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="${escapeXml(link.target)}" TargetMode="External"/>`,
    ),
  ];
  const documentRels =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
    relEntries.join("") +
    "</Relationships>";

  const coreProps =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" ' +
    'xmlns:dc="http://purl.org/dc/elements/1.1/">' +
    `<dc:title>${escapeXml(input.title ?? "")}</dc:title>` +
    `<dc:creator>${escapeXml(input.author ?? "sky-cua")}</dc:creator>` +
    "</cp:coreProperties>";

  return zipOoxml({
    "[Content_Types].xml": DOCX_CONTENT_TYPES,
    "_rels/.rels": DOCX_ROOT_RELS,
    "docProps/core.xml": coreProps,
    "docProps/app.xml": DOCX_APP_PROPS,
    "word/document.xml": documentXml,
    "word/_rels/document.xml.rels": documentRels,
    "word/styles.xml": DOCX_STYLES,
    "word/numbering.xml": DOCX_NUMBERING,
    "word/settings.xml": DOCX_SETTINGS,
    "word/fontTable.xml": DOCX_FONT_TABLE,
  });
}
