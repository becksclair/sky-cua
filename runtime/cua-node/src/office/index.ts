import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, extname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { readDocx, readDocxEntries, writeDocx, type DocxReadResult, type DocxWriteInput } from "./docx.ts";
import { DEFAULT_PDF_CSS, markdownToHtml, resolvePdfBrowserExecutable, writePdf, type PdfMarginOptions, type PdfWriteInput } from "./pdf.ts";
import { readPptx, readPptxEntries, writePptx, type PptxReadResult, type PptxSlide, type PptxSlideInput, type PptxWriteInput } from "./pptx.ts";
import { readXlsx, readXlsxEntries, writeXlsx, type XlsxCellInput, type XlsxFormulaCell, type XlsxReadResult, type XlsxSheet, type XlsxSheetInput, type XlsxWriteInput } from "./xlsx.ts";
import { hasZipEntry, isOle2Header, unzipOoxml } from "./xml.ts";

export const OFFICE_TOOLS_VERSION = "0.1.0" as const;
export const SUPPORTED_READ_FORMATS = Object.freeze(["docx", "xlsx", "pptx"] as const);
export const SUPPORTED_WRITE_FORMATS = Object.freeze(["docx", "xlsx", "pptx", "pdf"] as const);

export type OfficeReadFormat = (typeof SUPPORTED_READ_FORMATS)[number];
export type OfficeWriteFormat = (typeof SUPPORTED_WRITE_FORMATS)[number];

const LEGACY_EXTENSIONS = new Set([".doc", ".xls", ".ppt"]);
const DEFAULT_MAX_CHARS = 100_000;

export interface ReadOfficeOptions {
  readonly format?: OfficeReadFormat | undefined;
  readonly maxChars?: number | undefined;
}

export type OfficeReadResult = (DocxReadResult | XlsxReadResult | PptxReadResult) & {
  readonly path?: string | undefined;
  readonly chars: number;
  readonly truncated: boolean;
};

export interface OfficeWriteData {
  readonly sheets?: ReadonlyArray<XlsxSheetInput> | undefined;
  readonly rows?: ReadonlyArray<ReadonlyArray<XlsxCellInput>> | undefined;
  readonly sheetName?: string | undefined;
  readonly slides?: ReadonlyArray<PptxSlideInput> | undefined;
}

export interface WriteOfficeInput {
  readonly format?: OfficeWriteFormat | undefined;
  readonly markdown?: string | undefined;
  readonly data?: OfficeWriteData | undefined;
  readonly html?: string | undefined;
  readonly css?: string | undefined;
  readonly includeDefaultCss?: boolean | undefined;
  readonly title?: string | undefined;
  readonly author?: string | undefined;
  readonly executablePath?: string | undefined;
  readonly pageFormat?: string | undefined;
  readonly landscape?: boolean | undefined;
  readonly printBackground?: boolean | undefined;
  readonly margin?: PdfMarginOptions | undefined;
  readonly timeoutMs?: number | undefined;
}

export interface RenderOfficeBufferInput extends WriteOfficeInput {
  readonly format: OfficeWriteFormat;
}

export interface OfficeWriteResult {
  readonly ok: true;
  readonly path: string;
  readonly format: OfficeWriteFormat;
  readonly bytes: number;
}

function normalizePathInput(input: string | URL): string {
  if (input instanceof URL) return fileURLToPath(input);
  if (input.startsWith("file://")) return fileURLToPath(input);
  return resolve(input);
}

function normalizeBytes(value: Uint8Array | ArrayBuffer): Uint8Array {
  if (value instanceof Uint8Array) return value;
  return new Uint8Array(value);
}

function parseReadFormatFromExtension(ext: string): OfficeReadFormat {
  const lower = ext.toLowerCase();
  if (LEGACY_EXTENSIONS.has(lower)) {
    throw new Error(
      `Legacy Office format (${lower}) is not supported; re-save as ${lower}x (OOXML) first`,
    );
  }
  if (lower === ".docx") return "docx";
  if (lower === ".xlsx") return "xlsx";
  if (lower === ".pptx") return "pptx";
  throw new Error(`Unsupported Office read format: ${ext || "(none)"}. Supported: .docx, .xlsx, .pptx`);
}

function parseKnownWriteFormatFromExtension(ext: string): OfficeWriteFormat | undefined {
  const lower = ext.toLowerCase();
  if (LEGACY_EXTENSIONS.has(lower)) {
    throw new Error(
      `Legacy Office format (${lower}) is not supported; re-save as ${lower}x (OOXML) first`,
    );
  }
  if (lower === ".docx") return "docx";
  if (lower === ".xlsx") return "xlsx";
  if (lower === ".pptx") return "pptx";
  if (lower === ".pdf") return "pdf";
  return undefined;
}

function detectOoxmlFormat(entries: Record<string, Uint8Array>): OfficeReadFormat {
  if (hasZipEntry(entries, "word/document.xml")) return "docx";
  if (hasZipEntry(entries, "xl/workbook.xml")) return "xlsx";
  if (hasZipEntry(entries, "ppt/presentation.xml")) return "pptx";
  throw new Error("Could not detect OOXML format (.docx, .xlsx, or .pptx) from archive contents");
}

function applyTruncation<T extends DocxReadResult | XlsxReadResult | PptxReadResult>(
  result: T,
  maxChars: number,
  filePath?: string,
): OfficeReadResult {
  const chars = result.markdown.length;
  const truncated = Number.isFinite(maxChars) && chars > maxChars;
  const markdown = truncated
    ? `${result.markdown.slice(0, maxChars)}\n\n…(truncated)`
    : result.markdown;
  return {
    ...result,
    markdown,
    chars,
    truncated,
    ...(filePath !== undefined ? { path: filePath } : {}),
  };
}

export async function readOffice(
  input: string | URL | Uint8Array | ArrayBuffer,
  options: ReadOfficeOptions = {},
): Promise<OfficeReadResult> {
  let bytes: Uint8Array;
  let filePath: string | undefined;
  let format = options.format;

  if (typeof input === "string" || input instanceof URL) {
    filePath = normalizePathInput(input);
    const ext = extname(filePath);
    if (format === undefined) {
      format = parseReadFormatFromExtension(ext);
    } else if (LEGACY_EXTENSIONS.has(ext.toLowerCase())) {
      throw new Error(
        `Legacy Office format (${ext.toLowerCase()}) is not supported; re-save as ${ext.toLowerCase()}x (OOXML) first`,
      );
    }
    bytes = await readFile(filePath);
  } else {
    bytes = normalizeBytes(input);
  }

  if (isOle2Header(bytes)) {
    throw new Error(
      "Legacy binary Office format (OLE2) is not supported; re-save as OOXML (.docx, .xlsx, or .pptx)",
    );
  }

  const entries = unzipOoxml(bytes);
  const resolvedFormat = format ?? detectOoxmlFormat(entries);
  const maxChars = options.maxChars ?? DEFAULT_MAX_CHARS;

  if (resolvedFormat === "docx") {
    return applyTruncation(readDocxEntries(entries), maxChars, filePath);
  }
  if (resolvedFormat === "xlsx") {
    return applyTruncation(readXlsxEntries(entries), maxChars, filePath);
  }
  if (resolvedFormat === "pptx") {
    return applyTruncation(readPptxEntries(entries), maxChars, filePath);
  }
  throw new Error(`Unsupported Office read format: ${String(resolvedFormat)}`);
}

export async function renderOfficeBuffer(input: RenderOfficeBufferInput): Promise<Buffer> {
  const { format } = input;
  if (format === "docx") {
    if (typeof input.markdown !== "string") {
      throw new Error("DOCX generation requires a markdown string");
    }
    return writeDocx({
      markdown: input.markdown,
      title: input.title,
      author: input.author,
    });
  }

  if (format === "xlsx") {
    const sheets = input.data?.sheets;
    const rows = input.data?.rows;
    if (sheets === undefined && rows === undefined && typeof input.markdown !== "string") {
      throw new Error("XLSX generation requires markdown or data.sheets / data.rows");
    }
    return writeXlsx({
      markdown: input.markdown,
      sheets,
      rows,
      sheetName: input.data?.sheetName,
      title: input.title,
    });
  }

  if (format === "pptx") {
    const slides = input.data?.slides;
    if (slides === undefined && typeof input.markdown !== "string") {
      throw new Error("PPTX generation requires markdown or data.slides");
    }
    return writePptx({
      markdown: input.markdown,
      slides,
      title: input.title,
    });
  }

  if (format === "pdf") {
    if (typeof input.markdown !== "string" && typeof input.html !== "string") {
      throw new Error("PDF generation requires markdown or html");
    }
    return writePdf({
      markdown: input.markdown,
      html: input.html,
      title: input.title,
      css: input.css,
      includeDefaultCss: input.includeDefaultCss,
      executablePath: input.executablePath,
      pageFormat: input.pageFormat,
      landscape: input.landscape,
      printBackground: input.printBackground,
      margin: input.margin,
      timeoutMs: input.timeoutMs,
    });
  }

  throw new Error(`Unsupported Office write format: ${String(format)}`);
}

export async function writeOffice(
  destPath: string | URL,
  input: WriteOfficeInput,
): Promise<OfficeWriteResult> {
  const resolvedPath = normalizePathInput(destPath);
  const ext = extname(resolvedPath);
  const inferred = ext ? parseKnownWriteFormatFromExtension(ext) : undefined;
  const format = input.format ?? inferred;
  if (!format) {
    if (ext) {
      throw new Error(
        `Unsupported Office write format: ${ext}. Supported: .docx, .xlsx, .pptx, .pdf`,
      );
    }
    throw new Error(
      `Could not infer Office format from path (${resolvedPath}); use .docx, .xlsx, .pptx, or .pdf, or specify format`,
    );
  }
  if (inferred !== undefined && inferred !== format) {
    throw new Error(
      `Output path extension (${ext}) does not match requested format (${format})`,
    );
  }

  const buffer = await renderOfficeBuffer({ ...input, format });
  await mkdir(dirname(resolvedPath), { recursive: true });
  await writeFile(resolvedPath, buffer);
  return {
    ok: true,
    path: resolvedPath,
    format,
    bytes: buffer.byteLength,
  };
}

export {
  DEFAULT_PDF_CSS,
  markdownToHtml,
  readDocx,
  readPptx,
  readXlsx,
  resolvePdfBrowserExecutable,
  writeDocx,
  writePdf,
  writePptx,
  writeXlsx,
};
export type {
  DocxReadResult,
  DocxWriteInput,
  PdfMarginOptions,
  PdfWriteInput,
  PptxReadResult,
  PptxSlide,
  PptxSlideInput,
  PptxWriteInput,
  XlsxCellInput,
  XlsxFormulaCell,
  XlsxReadResult,
  XlsxSheet,
  XlsxSheetInput,
  XlsxWriteInput,
};
