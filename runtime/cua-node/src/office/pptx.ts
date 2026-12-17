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
  resolveOoxmlTarget,
  textContent,
  unzipOoxml,
  zipOoxml,
  type XmlElement,
} from "./xml.ts";

export interface PptxSlide {
  readonly number: number;
  readonly title: string;
  readonly body: ReadonlyArray<string>;
  readonly tables: ReadonlyArray<ReadonlyArray<ReadonlyArray<string>>>;
  readonly notes: string;
}

export interface PptxReadResult {
  readonly format: "pptx";
  readonly markdown: string;
  readonly slides: ReadonlyArray<PptxSlide>;
}

export interface PptxSlideInput {
  readonly title?: string | undefined;
  readonly body?: string | ReadonlyArray<string> | undefined;
  readonly bullets?: ReadonlyArray<string> | undefined;
  readonly tables?: ReadonlyArray<ReadonlyArray<ReadonlyArray<string>>> | undefined;
  readonly notes?: string | undefined;
}

export interface PptxWriteInput {
  readonly markdown?: string | undefined;
  readonly slides?: ReadonlyArray<PptxSlideInput> | undefined;
  readonly title?: string | undefined;
}

function slideRunText(rEl: XmlElement): string {
  const tEl = firstChild(rEl, "t");
  const text = tEl ? textContent(tEl) : "";
  if (!text) return "";
  const rPr = firstChild(rEl, "rPr");
  const bold = rPr !== undefined && attr(rPr, "b") === "1";
  const italic = rPr !== undefined && attr(rPr, "i") === "1";
  if (bold && italic) return `***${text}***`;
  if (bold) return `**${text}**`;
  if (italic) return `*${text}*`;
  return text;
}

function extractShapeParagraphs(shapeEl: XmlElement): string[] {
  const txBody = firstChild(shapeEl, "txBody");
  if (!txBody) return [];
  const lines: string[] = [];
  for (const pEl of childElements(txBody, "p")) {
    const pPr = firstChild(pEl, "pPr");
    const hasBullet =
      pPr !== undefined &&
      (firstChild(pPr, "buChar") !== undefined || firstChild(pPr, "buAutoNum") !== undefined);
    const ordered = pPr !== undefined && firstChild(pPr, "buAutoNum") !== undefined;
    const lvl = Math.max(0, Number(pPr ? attr(pPr, "lvl") : "0") || 0);

    const parts: string[] = [];
    for (const child of pEl.children) {
      if (!isXmlElement(child)) continue;
      if (child.localName === "r") {
        parts.push(slideRunText(child));
      } else if (child.localName === "fld") {
        const tEl = firstChild(child, "t");
        if (tEl) parts.push(textContent(tEl));
      } else if (child.localName === "br") {
        parts.push("\n");
      }
    }
    const text = parts.join("").trim();
    if (!text) continue;
    if (hasBullet) {
      lines.push(`${"  ".repeat(lvl)}${ordered ? "1." : "-"} ${text}`);
    } else {
      lines.push(text);
    }
  }
  return lines;
}

function shapePlaceholderType(shapeEl: XmlElement): string {
  const nvSpPr = firstChild(shapeEl, "nvSpPr");
  const nvPr = nvSpPr ? firstChild(nvSpPr, "nvPr") : undefined;
  const ph = nvPr ? firstChild(nvPr, "ph") : undefined;
  return (ph ? attr(ph, "type") : "") ?? "";
}

function extractPptxTable(tblEl: XmlElement): string[][] {
  const rows: string[][] = [];
  for (const tr of childElements(tblEl, "tr")) {
    const cells: string[] = [];
    for (const tc of childElements(tr, "tc")) {
      const text = descendants(tc, "p")
        .map((p) =>
          descendants(p, "t")
            .map((t) => textContent(t))
            .join("")
            .trim(),
        )
        .filter(Boolean)
        .join(" ");
      cells.push(text);
    }
    if (cells.length > 0) rows.push(cells);
  }
  return rows;
}

function extractNotesText(notesXml: string | null): string {
  if (!notesXml) return "";
  const root = parseXml(notesXml);
  if (!root) return "";
  const lines: string[] = [];
  for (const sp of descendants(root, "sp")) {
    const phType = shapePlaceholderType(sp).toLowerCase();
    if (phType === "sldnum" || phType === "hdr" || phType === "ftr" || phType === "dt") {
      continue;
    }
    const texts = extractShapeParagraphs(sp).filter((line) => !/^\d+$/u.test(line.trim()));
    lines.push(...texts);
  }
  return lines.join(" ").trim();
}

function orderedSlidePaths(entries: Record<string, Uint8Array>): string[] {
  const presentationXml = readZipText(entries, "ppt/presentation.xml");
  const presRels = parseRelationships(readZipText(entries, "ppt/_rels/presentation.xml.rels"));
  const ordered: string[] = [];

  if (presentationXml) {
    const root = parseXml(presentationXml);
    const sldIdLst = root ? firstChild(root, "sldIdLst") : undefined;
    if (sldIdLst) {
      for (const sldId of childElements(sldIdLst, "sldId")) {
        const relId = relIdAttr(sldId);
        const rel = relId ? presRels.get(relId) : undefined;
        if (!rel) continue;
        const resolved = resolveOoxmlTarget("ppt/presentation.xml", rel.target);
        if (entries[resolved] !== undefined) ordered.push(resolved);
      }
    }
  }

  if (ordered.length > 0) return ordered;
  return Object.keys(entries)
    .filter((name) => /^ppt\/slides\/slide\d+\.xml$/iu.test(name))
    .sort((a, b) => {
      const na = Number(/slide(\d+)\.xml$/iu.exec(a)?.[1] ?? "0");
      const nb = Number(/slide(\d+)\.xml$/iu.exec(b)?.[1] ?? "0");
      return na - nb;
    });
}

function resolveNotesPath(
  entries: Record<string, Uint8Array>,
  slidePath: string,
  slideNumber: number,
): string | null {
  const slash = slidePath.lastIndexOf("/");
  const dir = slash === -1 ? "" : slidePath.slice(0, slash);
  const file = slash === -1 ? slidePath : slidePath.slice(slash + 1);
  const relsPath = dir ? `${dir}/_rels/${file}.rels` : `_rels/${file}.rels`;
  const slideRels = parseRelationships(readZipText(entries, relsPath));
  for (const rel of slideRels.values()) {
    if (rel.type.toLowerCase().includes("notesslide")) {
      const target = resolveOoxmlTarget(slidePath, rel.target);
      if (entries[target] !== undefined) return target;
    }
  }
  const fallback = `ppt/notesSlides/notesSlide${slideNumber}.xml`;
  return entries[fallback] !== undefined ? fallback : null;
}

export function readPptxEntries(entries: Record<string, Uint8Array>): PptxReadResult {
  const slidePaths = orderedSlidePaths(entries);
  if (slidePaths.length === 0) {
    throw new Error("Invalid .pptx archive: no slide XML files found");
  }

  const slides: PptxSlide[] = [];
  const sections: string[] = [];

  for (let index = 0; index < slidePaths.length; index += 1) {
    const slidePath = slidePaths[index];
    if (!slidePath) continue;
    const slideNumber = index + 1;
    const xml = readZipText(entries, slidePath);
    if (!xml) continue;
    const root = parseXml(xml);
    if (!root) continue;

    let title = "";
    const body: string[] = [];
    const tables: string[][][] = [];
    const shapeEntries: Array<{ isTitle: boolean; texts: string[] }> = [];

    for (const sp of descendants(root, "sp")) {
      const phType = shapePlaceholderType(sp).toLowerCase();
      if (phType === "sldnum" || phType === "ftr" || phType === "dt") continue;
      const texts = extractShapeParagraphs(sp);
      if (texts.length === 0) continue;
      shapeEntries.push({
        isTitle: phType === "title" || phType === "ctrtitle",
        texts,
      });
    }

    const explicitTitleIdx = shapeEntries.findIndex((entry) => entry.isTitle);
    const titleIdx = explicitTitleIdx !== -1 ? explicitTitleIdx : 0;
    for (let s = 0; s < shapeEntries.length; s += 1) {
      const entry = shapeEntries[s];
      if (!entry) continue;
      if (s === titleIdx) {
        if (entry.isTitle) {
          title = stripMarkdownFormatting(entry.texts.join(" "));
        } else {
          title = stripMarkdownFormatting(entry.texts[0] ?? "");
          if (entry.texts.length > 1) body.push(...entry.texts.slice(1));
        }
      } else {
        body.push(...entry.texts);
      }
    }

    for (const tbl of descendants(root, "tbl")) {
      const rows = extractPptxTable(tbl);
      if (rows.length > 0) tables.push(rows);
    }

    const notesPath = resolveNotesPath(entries, slidePath, slideNumber);
    const notes = extractNotesText(notesPath ? readZipText(entries, notesPath) : null);

    slides.push({ number: slideNumber, title, body, tables, notes });

    const sectionLines: string[] = [`## Slide ${slideNumber}${title ? `: ${title}` : ""}`];
    if (body.length > 0) {
      sectionLines.push("", body.join("\n"));
    }
    for (const rows of tables) {
      sectionLines.push("", formatMarkdownTable(rows));
    }
    if (notes) {
      sectionLines.push("", `> **Notes:** ${notes}`);
    }
    sections.push(sectionLines.join("\n"));
  }

  return {
    format: "pptx",
    markdown: sections.join("\n\n").replace(/\n{3,}/gu, "\n\n").trim(),
    slides,
  };
}

export function readPptx(bytes: Uint8Array): PptxReadResult {
  return readPptxEntries(unzipOoxml(bytes));
}

interface NormalizedSlide {
  title: string;
  body: Array<{ text: string; bullet: boolean; ordered: boolean; indent: number }>;
  tables: Array<ReadonlyArray<ReadonlyArray<string>>>;
  notes: string;
}

function parseMarkdownSlides(markdown: string): NormalizedSlide[] {
  const blocks = parseMarkdownBlocks(markdown);
  const slides: NormalizedSlide[] = [];
  let current: NormalizedSlide | null = null;

  const ensureSlide = (): NormalizedSlide => {
    if (!current) {
      current = { title: "", body: [], tables: [], notes: "" };
      slides.push(current);
    }
    return current;
  };

  for (const block of blocks) {
    if (block.type === "hr") {
      if (current !== null) current = null;
      continue;
    }
    if (block.type === "heading" && (block.level === 1 || block.level === 2)) {
      if (block.level === 2 && current !== null) {
        current = null;
      }
      const slide = ensureSlide();
      const cleanedTitle = stripMarkdownFormatting(block.text).replace(/^Slide\s+\d+:\s*/iu, "");
      if (!slide.title) {
        slide.title = cleanedTitle;
      } else {
        slide.body.push({ text: block.text, bullet: false, ordered: false, indent: 0 });
      }
      continue;
    }

    const slide = ensureSlide();
    if (block.type === "heading") {
      slide.body.push({ text: `**${stripMarkdownFormatting(block.text)}**`, bullet: false, ordered: false, indent: 0 });
    } else if (block.type === "paragraph") {
      for (const line of block.text.split("\n")) {
        if (line.trim()) {
          slide.body.push({ text: line.trim(), bullet: false, ordered: false, indent: 0 });
        }
      }
    } else if (block.type === "list") {
      for (const item of block.items) {
        slide.body.push({
          text: item.text,
          bullet: !block.ordered,
          ordered: block.ordered,
          indent: item.indent,
        });
      }
    } else if (block.type === "table") {
      slide.tables.push(block.rows);
    } else if (block.type === "code") {
      for (const codeLine of block.code.split("\n")) {
        slide.body.push({ text: codeLine, bullet: false, ordered: false, indent: 0 });
      }
    } else if (block.type === "blockquote") {
      const joined = block.lines.join(" ").trim();
      const notesMatch = /^(?:\*\*Notes:\*\*|Notes:)\s*(.*)$/iu.exec(joined);
      if (notesMatch) {
        const noteText = (notesMatch[1] ?? "").trim();
        slide.notes = slide.notes ? `${slide.notes}\n${noteText}` : noteText;
      } else if (joined) {
        slide.body.push({ text: joined, bullet: false, ordered: false, indent: 0 });
      }
    }
  }

  return slides.length > 0 ? slides : [{ title: "", body: [], tables: [], notes: "" }];
}

function normalizeStructuredSlides(inputs: ReadonlyArray<PptxSlideInput>): NormalizedSlide[] {
  if (inputs.length === 0) return [{ title: "", body: [], tables: [], notes: "" }];
  return inputs.map((input) => {
    const body: NormalizedSlide["body"] = [];
    if (typeof input.body === "string" && input.body.trim()) {
      for (const line of input.body.replace(/\r\n/gu, "\n").split("\n")) {
        if (line.trim()) body.push({ text: line.trim(), bullet: false, ordered: false, indent: 0 });
      }
    } else if (Array.isArray(input.body)) {
      for (const line of input.body) {
        if (line.trim()) body.push({ text: line.trim(), bullet: false, ordered: false, indent: 0 });
      }
    }
    if (input.bullets) {
      for (const item of input.bullets) {
        if (item.trim()) body.push({ text: item.trim(), bullet: true, ordered: false, indent: 0 });
      }
    }
    return {
      title: input.title ?? "",
      body,
      tables: input.tables ? [...input.tables] : [],
      notes: input.notes ?? "",
    };
  });
}

function renderDrawingRuns(text: string, fontSizeHundredths: number, defaultBold = false, colorHex?: string): string {
  const spans = parseInline(text);
  const colorXml = colorHex ? `<a:solidFill><a:srgbClr val="${colorHex}"/></a:solidFill>` : "";
  if (spans.length === 0) {
    return `<a:r><a:rPr lang="en-US" sz="${fontSizeHundredths}"${defaultBold ? ' b="1"' : ""}>${colorXml}</a:rPr><a:t></a:t></a:r>`;
  }
  return spans
    .map((span) => {
      const b = defaultBold || span.type === "bold" || span.type === "boldItalic";
      const i = span.type === "italic" || span.type === "boldItalic";
      const fontXml = span.type === "code" ? '<a:latin typeface="Consolas"/>' : "";
      return (
        `<a:r><a:rPr lang="en-US" sz="${fontSizeHundredths}"${b ? ' b="1"' : ""}${i ? ' i="1"' : ""}>` +
        `${colorXml}${fontXml}</a:rPr><a:t>${escapeXml(span.text)}</a:t></a:r>`
      );
    })
    .join("");
}

function renderSlideXml(slide: NormalizedSlide): string {
  const shapes: string[] = [];
  let shapeId = 2;
  let yEmu = 457200; // 0.5 in
  const leftEmu = 457200; // 0.5 in
  const widthEmu = 11277600; // 12.333 in

  if (slide.title) {
    const titleHeight = 731520; // 0.8 in
    shapes.push(
      `<p:sp>` +
        `<p:nvSpPr><p:cNvPr id="${shapeId}" name="Title"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>` +
        `<p:spPr><a:xfrm><a:off x="${leftEmu}" y="${yEmu}"/><a:ext cx="${widthEmu}" cy="${titleHeight}"/></a:xfrm></p:spPr>` +
        `<p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle/><a:p>${renderDrawingRuns(slide.title, 2800, true, "1F3864")}</a:p></p:txBody>` +
        `</p:sp>`,
    );
    shapeId += 1;
    yEmu += titleHeight + 182880;
  }

  if (slide.body.length > 0) {
    const bodyHeight = Math.min(4114800, Math.max(914400, slide.body.length * 365760));
    const paragraphsXml = slide.body
      .map((entry) => {
        const bulletXml = entry.ordered
          ? '<a:buAutoNum type="arabicPeriod"/>'
          : entry.bullet
            ? '<a:buChar char="•"/>'
            : "<a:buNone/>";
        const marL = entry.bullet || entry.ordered ? 228600 + entry.indent * 228600 : 0;
        const pPr = `<a:pPr lvl="${entry.indent}" marL="${marL}">${bulletXml}</a:pPr>`;
        return `<a:p>${pPr}${renderDrawingRuns(entry.text, 1600, false, "222222")}</a:p>`;
      })
      .join("");
    shapes.push(
      `<p:sp>` +
        `<p:nvSpPr><p:cNvPr id="${shapeId}" name="Content"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>` +
        `<p:spPr><a:xfrm><a:off x="${leftEmu}" y="${yEmu}"/><a:ext cx="${widthEmu}" cy="${bodyHeight}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr>` +
        `<p:txBody><a:bodyPr wrap="square" anchor="t"/><a:lstStyle/>${paragraphsXml}</p:txBody>` +
        `</p:sp>`,
    );
    shapeId += 1;
    yEmu += bodyHeight + 182880;
  }

  for (const rows of slide.tables) {
    if (rows.length === 0) continue;
    const cols = Math.max(...rows.map((row) => row.length), 1);
    const colWidth = Math.floor(widthEmu / cols);
    const rowHeight = 320040; // ~0.35 in
    const tableHeight = rows.length * rowHeight;
    const gridCols = Array.from({ length: cols }, () => `<a:gridCol w="${colWidth}"/>`).join("");
    const trXml = rows
      .map((row, rowIndex) => {
        const isHeader = rowIndex === 0;
        const cellsXml = Array.from({ length: cols }, (_, c) => {
          const cell = row[c] ?? "";
          const fill = isHeader
            ? '<a:solidFill><a:srgbClr val="D9E2F3"/></a:solidFill>'
            : rowIndex % 2 === 0
              ? '<a:solidFill><a:srgbClr val="F2F2F2"/></a:solidFill>'
              : '<a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>';
          const border =
            '<a:lnL w="6350"><a:solidFill><a:srgbClr val="9DC3E6"/></a:solidFill></a:lnL>' +
            '<a:lnR w="6350"><a:solidFill><a:srgbClr val="9DC3E6"/></a:solidFill></a:lnR>' +
            '<a:lnT w="6350"><a:solidFill><a:srgbClr val="9DC3E6"/></a:solidFill></a:lnT>' +
            '<a:lnB w="6350"><a:solidFill><a:srgbClr val="9DC3E6"/></a:solidFill></a:lnB>';
          return (
            `<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p>${renderDrawingRuns(cell, 1100, isHeader, "111111")}</a:p></a:txBody>` +
            `<a:tcPr marL="76200" marR="76200" marT="45720" marB="45720">${border}${fill}</a:tcPr></a:tc>`
          );
        }).join("");
        return `<a:tr h="${rowHeight}">${cellsXml}</a:tr>`;
      })
      .join("");

    shapes.push(
      `<p:graphicFrame>` +
        `<p:nvGraphicFramePr><p:cNvPr id="${shapeId}" name="Table"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp="1"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr>` +
        `<p:xfrm><a:off x="${leftEmu}" y="${yEmu}"/><a:ext cx="${cols * colWidth}" cy="${tableHeight}"/></p:xfrm>` +
        `<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table">` +
        `<a:tbl><a:tblPr firstRow="1" bandRow="1"/><a:tblGrid>${gridCols}</a:tblGrid>${trXml}</a:tbl>` +
        `</a:graphicData></a:graphic></p:graphicFrame>`,
    );
    shapeId += 1;
    yEmu += tableHeight + 182880;
  }

  return (
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" ' +
    'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" ' +
    'xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">' +
    `<p:cSld><p:spTree>` +
    `<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>` +
    `<p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>` +
    `${shapes.join("")}</p:spTree></p:cSld></p:sld>`
  );
}

function renderNotesSlideXml(notes: string): string {
  const paragraphs = notes
    .replace(/\r\n/gu, "\n")
    .split("\n")
    .map((line) => `<a:p><a:r><a:rPr lang="en-US" sz="1200"/><a:t>${escapeXml(line)}</a:t></a:r></a:p>`)
    .join("");
  return (
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" ' +
    'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" ' +
    'xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">' +
    '<p:cSld><p:spTree>' +
    '<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>' +
    '<p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>' +
    '<p:sp><p:nvSpPr><p:cNvPr id="2" name="Notes Placeholder"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr>' +
    '<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>' +
    `${paragraphs}</p:txBody></p:sp></p:spTree></p:cSld></p:notes>`
  );
}

const PPTX_ROOT_RELS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>`;

const PPTX_THEME = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="SkyCuaTheme">
  <a:themeElements>
    <a:clrScheme name="Office">
      <a:dk1><a:srgbClr val="000000"/></a:dk1><a:lt1><a:srgbClr val="FFFFFF"/></a:lt1>
      <a:dk2><a:srgbClr val="1F3864"/></a:dk2><a:lt2><a:srgbClr val="E7E6E6"/></a:lt2>
      <a:accent1><a:srgbClr val="4472C4"/></a:accent1><a:accent2><a:srgbClr val="ED7D31"/></a:accent2>
      <a:accent3><a:srgbClr val="A5A5A5"/></a:accent3><a:accent4><a:srgbClr val="FFC000"/></a:accent4>
      <a:accent5><a:srgbClr val="5B9BD5"/></a:accent5><a:accent6><a:srgbClr val="70AD47"/></a:accent6>
      <a:hlink><a:srgbClr val="0563C1"/></a:hlink><a:folHlink><a:srgbClr val="954F72"/></a:folHlink>
    </a:clrScheme>
    <a:fontScheme name="Office">
      <a:majorFont><a:latin typeface="Calibri Light"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>
      <a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont>
    </a:fontScheme>
    <a:fmtScheme name="Office">
      <a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst>
      <a:lnStyleLst><a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst>
      <a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst>
      <a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst>
    </a:fmtScheme>
  </a:themeElements>
</a:theme>`;

const PPTX_SLIDE_MASTER = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
  <p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
  <p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>
</p:sldMaster>`;

const PPTX_SLIDE_MASTER_RELS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/>
</Relationships>`;

const PPTX_SLIDE_LAYOUT = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank">
  <p:cSld name="Blank"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
</p:sldLayout>`;

const PPTX_SLIDE_LAYOUT_RELS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/>
</Relationships>`;

const PPTX_NOTES_MASTER = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:notesMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld>
  <p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
</p:notesMaster>`;

const PPTX_NOTES_MASTER_RELS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/>
</Relationships>`;

export function writePptx(input: PptxWriteInput): Buffer {
  const slides =
    input.slides !== undefined
      ? normalizeStructuredSlides(input.slides)
      : parseMarkdownSlides(input.markdown ?? "");

  const files: Record<string, string> = {
    "_rels/.rels": PPTX_ROOT_RELS,
    "docProps/app.xml":
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
      '<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">' +
      `<Application>sky-cua office-tools</Application><Slides>${slides.length}</Slides></Properties>`,
    "docProps/core.xml":
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
      '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" ' +
      'xmlns:dc="http://purl.org/dc/elements/1.1/">' +
      `<dc:title>${escapeXml(input.title ?? slides[0]?.title ?? "")}</dc:title>` +
      "<dc:creator>sky-cua</dc:creator></cp:coreProperties>",
    "ppt/theme/theme1.xml": PPTX_THEME,
    "ppt/slideMasters/slideMaster1.xml": PPTX_SLIDE_MASTER,
    "ppt/slideMasters/_rels/slideMaster1.xml.rels": PPTX_SLIDE_MASTER_RELS,
    "ppt/slideLayouts/slideLayout1.xml": PPTX_SLIDE_LAYOUT,
    "ppt/slideLayouts/_rels/slideLayout1.xml.rels": PPTX_SLIDE_LAYOUT_RELS,
  };

  const contentTypes: string[] = [
    '<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>',
    '<Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/>',
    '<Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>',
    '<Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>',
    '<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>',
    '<Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>',
  ];

  const presRels: string[] = [
    '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>',
    '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>',
  ];
  const sldIdEntries: string[] = [];
  let nextPresRelId = 3;
  const hasNotes = slides.some((slide) => slide.notes.length > 0);
  let notesMasterRelId: string | null = null;
  if (hasNotes) {
    notesMasterRelId = `rId${nextPresRelId}`;
    nextPresRelId += 1;
    presRels.push(
      `<Relationship Id="${notesMasterRelId}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster" Target="notesMasters/notesMaster1.xml"/>`,
    );
    files["ppt/notesMasters/notesMaster1.xml"] = PPTX_NOTES_MASTER;
    files["ppt/notesMasters/_rels/notesMaster1.xml.rels"] = PPTX_NOTES_MASTER_RELS;
    contentTypes.push(
      '<Override PartName="/ppt/notesMasters/notesMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.notesMaster+xml"/>',
    );
  }

  for (let i = 0; i < slides.length; i += 1) {
    const slide = slides[i];
    if (!slide) continue;
    const num = i + 1;
    const relId = `rId${nextPresRelId}`;
    nextPresRelId += 1;
    presRels.push(
      `<Relationship Id="${relId}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide${num}.xml"/>`,
    );
    sldIdEntries.push(`<p:sldId id="${256 + i}" r:id="${relId}"/>`);
    contentTypes.push(
      `<Override PartName="/ppt/slides/slide${num}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>`,
    );

    files[`ppt/slides/slide${num}.xml`] = renderSlideXml(slide);
    const slideRels = [
      '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>',
    ];
    if (slide.notes) {
      slideRels.push(
        `<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide${num}.xml"/>`,
      );
      files[`ppt/notesSlides/notesSlide${num}.xml`] = renderNotesSlideXml(slide.notes);
      files[`ppt/notesSlides/_rels/notesSlide${num}.xml.rels`] =
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster" Target="../notesMasters/notesMaster1.xml"/>' +
        `<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="../slides/slide${num}.xml"/>` +
        "</Relationships>";
      contentTypes.push(
        `<Override PartName="/ppt/notesSlides/notesSlide${num}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml"/>`,
      );
    }
    files[`ppt/slides/_rels/slide${num}.xml.rels`] =
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
      slideRels.join("") +
      "</Relationships>";
  }

  files["ppt/presentation.xml"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" ' +
    'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" ' +
    'xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">' +
    '<p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>' +
    (notesMasterRelId
      ? `<p:notesMasterIdLst><p:notesMasterId r:id="${notesMasterRelId}"/></p:notesMasterIdLst>`
      : "") +
    `<p:sldIdLst>${sldIdEntries.join("")}</p:sldIdLst>` +
    '<p:sldSz cx="12192000" cy="6858000"/>' +
    '<p:notesSz cx="6858000" cy="9144000"/>' +
    "</p:presentation>";

  files["ppt/_rels/presentation.xml.rels"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
    presRels.join("") +
    "</Relationships>";

  files["[Content_Types].xml"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
    '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
    '<Default Extension="xml" ContentType="application/xml"/>' +
    contentTypes.join("") +
    "</Types>";

  return zipOoxml(files);
}
