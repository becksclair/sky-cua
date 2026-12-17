import { formatMarkdownTable, parseMarkdownBlocks } from "./markdown.ts";
import {
  attr,
  childElements,
  descendants,
  escapeXml,
  firstChild,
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

export interface XlsxFormulaCell {
  readonly formula: string;
  readonly value?: string | number | boolean | null | undefined;
}

export type XlsxCellInput = string | number | boolean | null | undefined | XlsxFormulaCell;

export interface XlsxSheetInput {
  readonly name: string;
  readonly rows: ReadonlyArray<ReadonlyArray<XlsxCellInput>>;
}

export interface XlsxSheet {
  readonly name: string;
  readonly rows: ReadonlyArray<ReadonlyArray<string | number | boolean | null>>;
}

export interface XlsxReadResult {
  readonly format: "xlsx";
  readonly markdown: string;
  readonly sheets: ReadonlyArray<XlsxSheet>;
}

export interface XlsxWriteInput {
  readonly markdown?: string | undefined;
  readonly sheets?: ReadonlyArray<XlsxSheetInput> | undefined;
  readonly rows?: ReadonlyArray<ReadonlyArray<XlsxCellInput>> | undefined;
  readonly sheetName?: string | undefined;
  readonly title?: string | undefined;
}

const BUILTIN_DATE_FORMAT_IDS = new Set([14, 15, 16, 17, 18, 19, 20, 21, 22, 45, 46, 47]);

function columnLettersToIndex(letters: string): number {
  let result = 0;
  const upper = letters.toUpperCase();
  for (let i = 0; i < upper.length; i += 1) {
    result = result * 26 + (upper.charCodeAt(i) - 64);
  }
  return result - 1;
}

export function columnIndexToLetters(index: number): string {
  let n = index + 1;
  let letters = "";
  while (n > 0) {
    const rem = (n - 1) % 26;
    letters = String.fromCharCode(65 + rem) + letters;
    n = Math.floor((n - 1) / 26);
  }
  return letters;
}

function parseCellRef(ref: string | undefined): { col: number; row: number } | null {
  if (!ref) return null;
  const match = /^([A-Za-z]+)(\d+)$/u.exec(ref);
  if (!match) return null;
  return {
    col: columnLettersToIndex(match[1] ?? "A"),
    row: Number(match[2]) - 1,
  };
}

function extractSpreadsheetStringItem(container: XmlElement): string {
  const parts: string[] = [];
  for (const child of container.children) {
    if (typeof child === "string") continue;
    if (child.localName === "t") {
      parts.push(textContent(child));
    } else if (child.localName === "r") {
      for (const runChild of childElements(child, "t")) {
        parts.push(textContent(runChild));
      }
    }
  }
  return parts.length > 0 ? parts.join("") : textContent(container);
}

function parseSharedStrings(xml: string | null): string[] {
  if (!xml) return [];
  const root = parseXml(xml);
  if (!root) return [];
  const strings: string[] = [];
  for (const si of childElements(root, "si")) {
    strings.push(extractSpreadsheetStringItem(si));
  }
  return strings;
}

function isDateFormatCode(formatCode: string): boolean {
  const stripped = formatCode
    .replace(/"[^"]*"/gu, "")
    .replace(/\[[^\]]*\]/gu, "")
    .replace(/\\./gu, "");
  return /[ymdhis]/iu.test(stripped) && !/[#0?]/u.test(stripped);
}

function parseDateStyleIndices(stylesXml: string | null): Set<number> {
  const dateStyles = new Set<number>();
  if (!stylesXml) return dateStyles;
  const root = parseXml(stylesXml);
  if (!root) return dateStyles;

  const customDateIds = new Set<number>();
  const numFmts = firstChild(root, "numFmts");
  if (numFmts) {
    for (const fmt of childElements(numFmts, "numFmt")) {
      const id = Number(attr(fmt, "numFmtId"));
      const code = attr(fmt, "formatCode") ?? "";
      if (Number.isInteger(id) && isDateFormatCode(code)) {
        customDateIds.add(id);
      }
    }
  }

  const cellXfs = firstChild(root, "cellXfs");
  if (cellXfs) {
    const xfs = childElements(cellXfs, "xf");
    for (let i = 0; i < xfs.length; i += 1) {
      const xf = xfs[i];
      if (!xf) continue;
      const numFmtId = Number(attr(xf, "numFmtId"));
      if (BUILTIN_DATE_FORMAT_IDS.has(numFmtId) || customDateIds.has(numFmtId)) {
        dateStyles.add(i);
      }
    }
  }
  return dateStyles;
}

function excelSerialToIso(serial: number): string {
  // Excel epoch: 1899-12-30 UTC (accounts for Excel's 1900 leap-year bug)
  const ms = Math.round((serial - 25569) * 86400 * 1000);
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return String(serial);
  const iso = date.toISOString();
  return Math.abs(serial - Math.round(serial)) < 1e-6 ? iso.slice(0, 10) : iso;
}

function readWorksheet(
  xml: string,
  sharedStrings: ReadonlyArray<string>,
  dateStyles: ReadonlySet<number>,
): Array<Array<string | number | boolean | null>> {
  const root = parseXml(xml);
  if (!root) return [];
  const sheetData = firstChild(root, "sheetData");
  if (!sheetData) return [];

  const rowMap = new Map<number, Map<number, string | number | boolean | null>>();
  let maxRow = -1;
  let maxCol = -1;
  let fallbackRow = 0;

  for (const rowEl of childElements(sheetData, "row")) {
    const explicitRow = Number(attr(rowEl, "r"));
    const rowIdx = Number.isInteger(explicitRow) && explicitRow > 0 ? explicitRow - 1 : fallbackRow;
    fallbackRow = rowIdx + 1;
    let fallbackCol = 0;

    for (const cellEl of childElements(rowEl, "c")) {
      const parsedRef = parseCellRef(attr(cellEl, "r"));
      const colIdx = parsedRef ? parsedRef.col : fallbackCol;
      fallbackCol = colIdx + 1;

      const cellType = attr(cellEl, "t") ?? "";
      const styleIdx = Number(attr(cellEl, "s"));
      const vEl = firstChild(cellEl, "v");
      const rawValue = vEl ? textContent(vEl) : "";

      let value: string | number | boolean | null = null;
      if (cellType === "s") {
        const idx = Number(rawValue);
        value = Number.isInteger(idx) ? (sharedStrings[idx] ?? "") : "";
      } else if (cellType === "inlineStr") {
        const isEl = firstChild(cellEl, "is");
        value = isEl ? extractSpreadsheetStringItem(isEl) : "";
      } else if (cellType === "b") {
        value = rawValue === "1" || rawValue.toLowerCase() === "true";
      } else if (cellType === "str" || cellType === "e") {
        value = rawValue;
      } else if (rawValue !== "") {
        const num = Number(rawValue);
        if (!Number.isNaN(num)) {
          value = Number.isInteger(styleIdx) && dateStyles.has(styleIdx)
            ? excelSerialToIso(num)
            : num;
        } else {
          value = rawValue;
        }
      }

      if (value !== null) {
        let cells = rowMap.get(rowIdx);
        if (!cells) {
          cells = new Map();
          rowMap.set(rowIdx, cells);
        }
        cells.set(colIdx, value);
        if (rowIdx > maxRow) maxRow = rowIdx;
        if (colIdx > maxCol) maxCol = colIdx;
      }
    }
  }

  if (maxRow < 0 || maxCol < 0) return [];
  const rows: Array<Array<string | number | boolean | null>> = [];
  for (let r = 0; r <= maxRow; r += 1) {
    const cells = rowMap.get(r);
    if (!cells) {
      rows.push(Array<null>(maxCol + 1).fill(null));
      continue;
    }
    const row: Array<string | number | boolean | null> = [];
    for (let c = 0; c <= maxCol; c += 1) {
      row.push(cells.get(c) ?? null);
    }
    rows.push(row);
  }
  return rows;
}

export function readXlsxEntries(entries: Record<string, Uint8Array>): XlsxReadResult {
  const workbookXml = readZipText(entries, "xl/workbook.xml");
  if (!workbookXml) throw new Error("Invalid .xlsx archive: missing xl/workbook.xml");
  const workbookRoot = parseXml(workbookXml);
  if (!workbookRoot) throw new Error("Invalid .xlsx archive: failed to parse xl/workbook.xml");

  const rels = parseRelationships(readZipText(entries, "xl/_rels/workbook.xml.rels"));
  const sharedStrings = parseSharedStrings(readZipText(entries, "xl/sharedStrings.xml"));
  const dateStyles = parseDateStyleIndices(readZipText(entries, "xl/styles.xml"));

  const sheetsEl = firstChild(workbookRoot, "sheets");
  const sheetNodes = sheetsEl ? childElements(sheetsEl, "sheet") : descendants(workbookRoot, "sheet");

  const sheets: XlsxSheet[] = [];
  const sections: string[] = [];

  for (let index = 0; index < sheetNodes.length; index += 1) {
    const sheetNode = sheetNodes[index];
    if (!sheetNode) continue;
    const name = attr(sheetNode, "name") ?? `Sheet${index + 1}`;
    const relId = relIdAttr(sheetNode);
    const rel = relId ? rels.get(relId) : undefined;
    const targetPath = rel
      ? resolveOoxmlTarget("xl/workbook.xml", rel.target)
      : `xl/worksheets/sheet${index + 1}.xml`;
    const sheetXml = readZipText(entries, targetPath);
    if (!sheetXml) continue;

    const rows = readWorksheet(sheetXml, sharedStrings, dateStyles);
    sheets.push({ name, rows });
    if (rows.length > 0) {
      const stringRows = rows.map((row) =>
        row.map((cell) => (cell === null ? "" : String(cell))),
      );
      sections.push(`## ${name}\n\n${formatMarkdownTable(stringRows)}`);
    }
  }

  return { format: "xlsx", markdown: sections.join("\n\n").trim(), sheets };
}

export function readXlsx(bytes: Uint8Array): XlsxReadResult {
  return readXlsxEntries(unzipOoxml(bytes));
}

function sanitizeSheetName(raw: string, usedLower: Set<string>, fallbackIndex: number): string {
  let cleaned = raw
    .replace(/[\\/*?[\]:]/gu, "_")
    .replace(/^'+|'+$/gu, "")
    .trim();
  if (!cleaned) cleaned = `Sheet${fallbackIndex}`;
  if (cleaned.length > 31) cleaned = cleaned.slice(0, 31).trim() || `Sheet${fallbackIndex}`;

  let candidate = cleaned;
  let suffix = 2;
  while (usedLower.has(candidate.toLowerCase())) {
    const tag = ` (${suffix})`;
    candidate = `${cleaned.slice(0, Math.max(1, 31 - tag.length))}${tag}`;
    suffix += 1;
  }
  usedLower.add(candidate.toLowerCase());
  return candidate;
}

function coerceMarkdownCell(cell: string): string | number | boolean {
  const trimmed = cell.trim();
  if (trimmed === "") return "";
  if (/^-?(?:0|[1-9]\d*)(?:\.\d+)?$/u.test(trimmed)) {
    const num = Number(trimmed);
    if (Number.isSafeInteger(num) || (Number.isFinite(num) && trimmed.length <= 15)) {
      return num;
    }
  }
  return trimmed;
}

function extractSheetsFromMarkdown(markdown: string): XlsxSheetInput[] {
  const blocks = parseMarkdownBlocks(markdown);
  const sheets: XlsxSheetInput[] = [];
  let currentHeading = "";
  let tableCount = 0;

  for (const block of blocks) {
    if (block.type === "heading") {
      currentHeading = block.text;
    } else if (block.type === "table") {
      tableCount += 1;
      const rows = block.rows.map((row, rowIndex) =>
        row.map((cell) => (rowIndex === 0 ? cell.trim() : coerceMarkdownCell(cell))),
      );
      sheets.push({ name: currentHeading || `Table ${tableCount}`, rows });
    }
  }

  if (sheets.length === 0) {
    const lines = markdown.replace(/\r\n/gu, "\n").split("\n");
    sheets.push({ name: "Content", rows: lines.map((line) => [line]) });
  }
  return sheets;
}

function isFormulaCell(value: XlsxCellInput): value is XlsxFormulaCell {
  return (
    value !== null &&
    typeof value === "object" &&
    "formula" in value &&
    typeof value.formula === "string"
  );
}

const XLSX_ROOT_RELS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>`;

const XLSX_STYLES = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <fonts count="2">
    <font><sz val="11"/><name val="Calibri"/></font>
    <font><b/><sz val="11"/><name val="Calibri"/></font>
  </fonts>
  <fills count="3">
    <fill><patternFill patternType="none"/></fill>
    <fill><patternFill patternType="gray125"/></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FFD9E2F3"/><bgColor indexed="64"/></patternFill></fill>
  </fills>
  <borders count="1">
    <border><left/><right/><top/><bottom/><diagonal/></border>
  </borders>
  <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
  <cellXfs count="2">
    <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
    <xf numFmtId="0" fontId="1" fillId="2" borderId="0" xfId="0" applyFont="1" applyFill="1"/>
  </cellXfs>
</styleSheet>`;

const XLSX_APP_PROPS = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">
  <Application>sky-cua office-tools</Application>
</Properties>`;

export function writeXlsx(input: XlsxWriteInput): Buffer {
  const rawSheets: ReadonlyArray<XlsxSheetInput> =
    input.sheets !== undefined
      ? input.sheets
      : input.rows !== undefined
        ? [{ name: input.sheetName ?? "Sheet1", rows: input.rows }]
        : extractSheetsFromMarkdown(input.markdown ?? "");

  const effectiveSheets = rawSheets.length > 0 ? rawSheets : [{ name: "Sheet1", rows: [] }];
  const usedNames = new Set<string>();
  const sharedStrings: string[] = [];
  const sharedStringIndex = new Map<string, number>();

  const internString = (text: string): number => {
    const existing = sharedStringIndex.get(text);
    if (existing !== undefined) return existing;
    const idx = sharedStrings.length;
    sharedStrings.push(text);
    sharedStringIndex.set(text, idx);
    return idx;
  };

  const files: Record<string, string> = {};
  const workbookSheetsXml: string[] = [];
  const workbookRelsXml: string[] = [];
  const contentTypeOverrides: string[] = [
    '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>',
    '<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>',
    '<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>',
    '<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>',
    '<Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>',
  ];

  for (let s = 0; s < effectiveSheets.length; s += 1) {
    const sheet = effectiveSheets[s];
    if (!sheet) continue;
    const sheetNumber = s + 1;
    const safeName = sanitizeSheetName(sheet.name, usedNames, sheetNumber);
    const relId = `rId${sheetNumber}`;
    workbookSheetsXml.push(
      `<sheet name="${escapeXml(safeName)}" sheetId="${sheetNumber}" r:id="${relId}"/>`,
    );
    workbookRelsXml.push(
      `<Relationship Id="${relId}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet${sheetNumber}.xml"/>`,
    );
    contentTypeOverrides.push(
      `<Override PartName="/xl/worksheets/sheet${sheetNumber}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>`,
    );

    const rows = sheet.rows;
    const maxCols = rows.reduce((max, row) => Math.max(max, row.length), 0);
    const colWidths = Array<number>(maxCols).fill(8);
    const rowXmlParts: string[] = [];

    for (let r = 0; r < rows.length; r += 1) {
      const row = rows[r] ?? [];
      const rowNum = r + 1;
      const cellXmlParts: string[] = [];
      const styleAttr = r === 0 && rows.length > 1 ? ' s="1"' : "";

      for (let c = 0; c < row.length; c += 1) {
        const cell = row[c];
        if (cell === null || cell === undefined) continue;
        const ref = `${columnIndexToLetters(c)}${rowNum}`;
        if (isFormulaCell(cell)) {
          const formula = cell.formula.startsWith("=") ? cell.formula.slice(1) : cell.formula;
          const cached = cell.value;
          const displayLen = String(cached ?? cell.formula).length;
          colWidths[c] = Math.min(50, Math.max(colWidths[c] ?? 8, displayLen + 2));
          if (typeof cached === "number" && Number.isFinite(cached)) {
            cellXmlParts.push(
              `<c r="${ref}"${styleAttr}><f>${escapeXml(formula)}</f><v>${cached}</v></c>`,
            );
          } else if (typeof cached === "boolean") {
            cellXmlParts.push(
              `<c r="${ref}" t="b"${styleAttr}><f>${escapeXml(formula)}</f><v>${cached ? 1 : 0}</v></c>`,
            );
          } else if (typeof cached === "string") {
            cellXmlParts.push(
              `<c r="${ref}" t="str"${styleAttr}><f>${escapeXml(formula)}</f><v>${escapeXml(cached)}</v></c>`,
            );
          } else {
            cellXmlParts.push(`<c r="${ref}"${styleAttr}><f>${escapeXml(formula)}</f></c>`);
          }
        } else if (typeof cell === "number" && Number.isFinite(cell)) {
          colWidths[c] = Math.min(50, Math.max(colWidths[c] ?? 8, String(cell).length + 2));
          cellXmlParts.push(`<c r="${ref}"${styleAttr}><v>${cell}</v></c>`);
        } else if (typeof cell === "boolean") {
          colWidths[c] = Math.min(50, Math.max(colWidths[c] ?? 8, 7));
          cellXmlParts.push(`<c r="${ref}" t="b"${styleAttr}><v>${cell ? 1 : 0}</v></c>`);
        } else {
          const text = String(cell);
          colWidths[c] = Math.min(50, Math.max(colWidths[c] ?? 8, text.length + 2));
          const idx = internString(text);
          cellXmlParts.push(`<c r="${ref}" t="s"${styleAttr}><v>${idx}</v></c>`);
        }
      }

      if (cellXmlParts.length > 0) {
        rowXmlParts.push(`<row r="${rowNum}">${cellXmlParts.join("")}</row>`);
      }
    }

    const dimension =
      rows.length > 0 && maxCols > 0
        ? `<dimension ref="A1:${columnIndexToLetters(maxCols - 1)}${rows.length}"/>`
        : '<dimension ref="A1"/>';
    const colsXml =
      maxCols > 0
        ? `<cols>${colWidths
            .map(
              (width, index) =>
                `<col min="${index + 1}" max="${index + 1}" width="${width}" customWidth="1"/>`,
            )
            .join("")}</cols>`
        : "";
    files[`xl/worksheets/sheet${sheetNumber}.xml`] =
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
      '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
      dimension +
      colsXml +
      `<sheetData>${rowXmlParts.join("")}</sheetData>` +
      "</worksheet>";
  }

  const styleRelId = `rId${effectiveSheets.length + 1}`;
  const stringsRelId = `rId${effectiveSheets.length + 2}`;
  workbookRelsXml.push(
    `<Relationship Id="${styleRelId}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>`,
    `<Relationship Id="${stringsRelId}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/>`,
  );

  files["[Content_Types].xml"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
    '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
    '<Default Extension="xml" ContentType="application/xml"/>' +
    contentTypeOverrides.join("") +
    "</Types>";
  files["_rels/.rels"] = XLSX_ROOT_RELS;
  files["docProps/app.xml"] = XLSX_APP_PROPS;
  files["docProps/core.xml"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" ' +
    'xmlns:dc="http://purl.org/dc/elements/1.1/">' +
    `<dc:title>${escapeXml(input.title ?? "")}</dc:title>` +
    "<dc:creator>sky-cua</dc:creator>" +
    "</cp:coreProperties>";
  files["xl/workbook.xml"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" ' +
    'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
    `<sheets>${workbookSheetsXml.join("")}</sheets>` +
    "</workbook>";
  files["xl/_rels/workbook.xml.rels"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
    workbookRelsXml.join("") +
    "</Relationships>";
  files["xl/styles.xml"] = XLSX_STYLES;
  files["xl/sharedStrings.xml"] =
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
    `<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="${sharedStrings.length}" uniqueCount="${sharedStrings.length}">` +
    sharedStrings
      .map((value) => `<si><t xml:space="preserve">${escapeXml(value)}</t></si>`)
      .join("") +
    "</sst>";

  return zipOoxml(files);
}
