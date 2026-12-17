import { accessSync, constants } from "node:fs";
import { delimiter, isAbsolute, join, resolve } from "node:path";
import { parseInline, parseMarkdownBlocks } from "./markdown.ts";
import { escapeXml } from "./xml.ts";

export interface PdfMarginOptions {
  readonly top?: string | undefined;
  readonly right?: string | undefined;
  readonly bottom?: string | undefined;
  readonly left?: string | undefined;
}

export interface PdfWriteInput {
  readonly markdown?: string | undefined;
  readonly html?: string | undefined;
  readonly title?: string | undefined;
  readonly css?: string | undefined;
  readonly includeDefaultCss?: boolean | undefined;
  readonly executablePath?: string | undefined;
  readonly pageFormat?: string | undefined;
  readonly landscape?: boolean | undefined;
  readonly printBackground?: boolean | undefined;
  readonly margin?: PdfMarginOptions | undefined;
  readonly timeoutMs?: number | undefined;
}

export const DEFAULT_PDF_CSS = `@page {
  size: A4;
  margin: 2.54cm;
}
* { box-sizing: border-box; }
body {
  font-family: Calibri, 'Segoe UI', 'Helvetica Neue', Arial, sans-serif;
  font-size: 11pt;
  line-height: 1.38;
  color: #000;
  margin: 0;
  padding: 0;
}
h1 {
  font-family: Cambria, Georgia, 'Times New Roman', serif;
  font-size: 16pt;
  font-weight: bold;
  color: #365F91;
  margin: 0 0 8pt 0;
  padding-bottom: 4pt;
  border-bottom: 1px solid #4F81BD;
  page-break-after: avoid;
}
h2 {
  font-family: Cambria, Georgia, 'Times New Roman', serif;
  font-size: 13pt;
  font-weight: bold;
  color: #4F81BD;
  margin: 16pt 0 4pt 0;
  page-break-after: avoid;
}
h3 {
  font-family: Cambria, Georgia, 'Times New Roman', serif;
  font-size: 11pt;
  font-weight: bold;
  color: #4F81BD;
  margin: 12pt 0 3pt 0;
  page-break-after: avoid;
}
h4, h5, h6 {
  font-family: Cambria, Georgia, 'Times New Roman', serif;
  font-size: 11pt;
  font-weight: bold;
  font-style: italic;
  color: #4F81BD;
  margin: 10pt 0 2pt 0;
  page-break-after: avoid;
}
p { margin: 0 0 6pt 0; orphans: 2; widows: 2; }
ul, ol { margin: 0 0 6pt 0; padding-left: 24pt; }
li { margin-bottom: 2pt; }
table {
  width: 100%;
  border-collapse: collapse;
  margin: 6pt 0 10pt 0;
  font-size: 10pt;
  page-break-inside: avoid;
}
th, td {
  border: 1px solid #666;
  padding: 4pt 6pt;
  text-align: left;
  vertical-align: top;
}
th { background-color: #D9E2F3; font-weight: bold; }
tbody tr:nth-child(even) { background-color: #F2F2F2; }
code {
  font-family: Consolas, 'Courier New', monospace;
  font-size: 9.5pt;
  background-color: #F5F5F5;
  padding: 1pt 3pt;
  border-radius: 2pt;
}
pre {
  font-family: Consolas, 'Courier New', monospace;
  font-size: 9pt;
  line-height: 1.3;
  background-color: #F8F8F8;
  border: 1px solid #DDD;
  padding: 8pt 10pt;
  margin: 4pt 0 8pt 0;
  white-space: pre-wrap;
  word-wrap: break-word;
  page-break-inside: avoid;
}
pre code { background: none; padding: 0; border-radius: 0; font-size: inherit; }
hr { border: none; border-top: 1px solid #AAA; margin: 12pt 0; }
a { color: #0563C1; text-decoration: none; }
blockquote {
  margin: 6pt 0 6pt 12pt;
  padding: 4pt 10pt;
  border-left: 3pt solid #4F81BD;
  color: #333;
  background-color: #F7F9FC;
}
@media print {
  body { -webkit-print-color-adjust: exact; print-color-adjust: exact; }
  a[href]::after { content: none; }
}`;

function renderInlineHtml(text: string): string {
  return parseInline(text)
    .map((span) => {
      const escaped = escapeXml(span.text);
      if (span.type === "bold") return `<strong>${escaped}</strong>`;
      if (span.type === "italic") return `<em>${escaped}</em>`;
      if (span.type === "boldItalic") return `<strong><em>${escaped}</em></strong>`;
      if (span.type === "code") return `<code>${escaped}</code>`;
      if (span.type === "strike") return `<del>${escaped}</del>`;
      if (span.type === "link") return `<a href="${escapeXml(span.href)}">${escaped}</a>`;
      return escaped;
    })
    .join("");
}

export function markdownToHtml(
  markdown: string,
  options: {
    readonly title?: string | undefined;
    readonly css?: string | undefined;
    readonly includeDefaultCss?: boolean | undefined;
  } = {},
): string {
  const blocks = parseMarkdownBlocks(markdown);
  const parts: string[] = [];

  for (const block of blocks) {
    if (block.type === "heading") {
      parts.push(`<h${block.level}>${renderInlineHtml(block.text)}</h${block.level}>`);
    } else if (block.type === "paragraph") {
      const htmlLines = block.text
        .split("\n")
        .map((line) => renderInlineHtml(line))
        .join("<br>");
      parts.push(`<p>${htmlLines}</p>`);
    } else if (block.type === "hr") {
      parts.push("<hr>");
    } else if (block.type === "code") {
      parts.push(`<pre><code>${escapeXml(block.code)}</code></pre>`);
    } else if (block.type === "blockquote") {
      const inner = block.lines.map((line) => `<p>${renderInlineHtml(line)}</p>`).join("");
      parts.push(`<blockquote>${inner}</blockquote>`);
    } else if (block.type === "list") {
      const tag = block.ordered ? "ol" : "ul";
      const items = block.items
        .map((item) => {
          const style = item.indent > 0 ? ` style="margin-left:${item.indent * 16}pt"` : "";
          return `<li${style}>${renderInlineHtml(item.text)}</li>`;
        })
        .join("");
      parts.push(`<${tag}>${items}</${tag}>`);
    } else if (block.type === "table") {
      const header = block.rows[0] ?? [];
      const cols = Math.max(...block.rows.map((row) => row.length), 1);
      const thead =
        "<thead><tr>" +
        Array.from({ length: cols }, (_, c) => `<th>${renderInlineHtml(header[c] ?? "")}</th>`).join("") +
        "</tr></thead>";
      const tbodyRows = block.rows
        .slice(1)
        .map(
          (row) =>
            "<tr>" +
            Array.from({ length: cols }, (_, c) => `<td>${renderInlineHtml(row[c] ?? "")}</td>`).join("") +
            "</tr>",
        )
        .join("");
      parts.push(`<table>${thead}<tbody>${tbodyRows}</tbody></table>`);
    }
  }

  const cssParts: string[] = [];
  if (options.includeDefaultCss !== false) cssParts.push(DEFAULT_PDF_CSS);
  if (options.css) cssParts.push(options.css);
  const titleTag = options.title ? `<title>${escapeXml(options.title)}</title>\n` : "";

  return (
    `<!DOCTYPE html>\n<html lang="en">\n<head>\n<meta charset="utf-8">\n${titleTag}` +
    `<style>\n${cssParts.join("\n")}\n</style>\n</head>\n<body>\n${parts.join("\n")}\n</body>\n</html>`
  );
}

function isExecutable(path: string): boolean {
  try {
    accessSync(path, constants.R_OK | constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

const DARWIN_BROWSER_CANDIDATES: ReadonlyArray<string> = [
  "/Applications/Brave Origin.app/Contents/MacOS/Brave Origin",
  "/Applications/Brave Origin Nightly.app/Contents/MacOS/Brave Origin Nightly",
  "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
  "/Applications/Brave Browser Beta.app/Contents/MacOS/Brave Browser Beta",
  "/Applications/Brave Browser Nightly.app/Contents/MacOS/Brave Browser Nightly",
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/Applications/Chromium.app/Contents/MacOS/Chromium",
  "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];

const LINUX_BROWSER_CANDIDATES: ReadonlyArray<string> = [
  "/opt/brave-origin-bin/brave",
  "/opt/google/chrome/chrome",
  "/usr/bin/brave-origin",
  "/usr/bin/brave-browser",
  "/usr/bin/brave",
  "/usr/bin/google-chrome-stable",
  "/usr/bin/google-chrome",
  "/usr/bin/chromium",
  "/usr/bin/chromium-browser",
  "/usr/bin/microsoft-edge",
];

const PATH_BROWSER_NAMES: ReadonlyArray<string> = [
  "brave-origin",
  "brave-browser",
  "brave",
  "google-chrome-stable",
  "google-chrome",
  "chromium",
  "chromium-browser",
  "microsoft-edge",
];

interface NodeReplGlobalShape {
  readonly runtime?: {
    readonly browser?: {
      readonly executablePath?: string | null;
    };
  };
  readonly env?: Readonly<Record<string, string | undefined>>;
}

export function resolvePdfBrowserExecutable(explicitPath?: string): string | null {
  if (explicitPath) {
    const resolved = resolve(explicitPath);
    if (!isExecutable(resolved)) {
      throw new Error(`Configured PDF browser executable is not executable: ${explicitPath}`);
    }
    return resolved;
  }

  const nodeReplGlobal = (globalThis as { nodeRepl?: NodeReplGlobalShape }).nodeRepl;
  const runtimePath = nodeReplGlobal?.runtime?.browser?.executablePath;
  if (typeof runtimePath === "string" && runtimePath.length > 0 && isExecutable(runtimePath)) {
    return runtimePath;
  }

  const envSources: Array<Readonly<Record<string, string | undefined>>> = [];
  if (nodeReplGlobal?.env) envSources.push(nodeReplGlobal.env);
  if (typeof process !== "undefined" && process.env) envSources.push(process.env);

  for (const env of envSources) {
    for (const key of ["CUA_NODE_CHROMIUM_EXECUTABLE", "CHROME_PATH", "CHROMIUM_PATH"]) {
      const candidate = env[key]?.trim();
      if (candidate && isAbsolute(candidate) && isExecutable(candidate)) {
        return candidate;
      }
    }
  }

  const platform = typeof process !== "undefined" ? process.platform : "";
  const candidates =
    platform === "darwin" ? DARWIN_BROWSER_CANDIDATES : LINUX_BROWSER_CANDIDATES;
  for (const candidate of candidates) {
    if (isExecutable(candidate)) return candidate;
  }

  const pathEnv = typeof process !== "undefined" ? (process.env.PATH ?? "") : "";
  for (const dir of pathEnv.split(delimiter)) {
    if (!dir) continue;
    for (const name of PATH_BROWSER_NAMES) {
      const candidate = join(dir, name);
      if (isExecutable(candidate)) return candidate;
    }
  }

  return null;
}

interface PlaywrightModule {
  chromium: {
    launch(options: Record<string, unknown>): Promise<{
      newPage(): Promise<{
        route(
          pattern: string,
          handler: (route: {
            request(): { url(): string };
            continue(): Promise<void>;
            abort(): Promise<void>;
          }) => Promise<void>,
        ): Promise<void>;
        setContent(html: string, options?: Record<string, unknown>): Promise<void>;
        pdf(options?: Record<string, unknown>): Promise<Uint8Array>;
      }>;
      close(): Promise<void>;
    }>;
  };
}

export async function writePdf(input: PdfWriteInput): Promise<Buffer> {
  const html =
    input.html !== undefined
      ? input.html
      : markdownToHtml(input.markdown ?? "", {
          title: input.title,
          css: input.css,
          includeDefaultCss: input.includeDefaultCss,
        });

  const executablePath = resolvePdfBrowserExecutable(input.executablePath);
  if (!executablePath) {
    throw new Error(
      "No Chromium-family browser executable found for PDF generation. Set CUA_NODE_CHROMIUM_EXECUTABLE or pass executablePath.",
    );
  }

  const playwrightSpecifier: string = "playwright";
  const playwright = (await import(playwrightSpecifier)) as unknown as PlaywrightModule;
  const timeout = input.timeoutMs ?? 60_000;
  const browser = await playwright.chromium.launch({
    executablePath,
    headless: true,
    timeout,
    args: [
      "--disable-background-networking",
      "--disable-component-update",
      "--disable-default-apps",
      "--disable-dev-shm-usage",
      "--disable-gpu",
      "--disable-sync",
      "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost",
      "--no-first-run",
      "--no-sandbox",
    ],
  });

  try {
    const page = await browser.newPage();
    await page.route("**/*", async (route) => {
      const url = route.request().url();
      if (url === "about:blank" || url.startsWith("data:")) {
        await route.continue();
      } else {
        await route.abort();
      }
    });
    await page.setContent(html, { waitUntil: "load", timeout });
    const pdfOptions: Record<string, unknown> = {
      format: input.pageFormat ?? "A4",
      landscape: input.landscape ?? false,
      printBackground: input.printBackground ?? true,
      preferCSSPageSize: false,
      margin: input.margin ?? {
        top: "2.54cm",
        right: "2.54cm",
        bottom: "2.54cm",
        left: "2.54cm",
      },
    };
    const bytes = await page.pdf(pdfOptions);
    return Buffer.from(bytes);
  } finally {
    await browser.close();
  }
}
