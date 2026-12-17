import { strict as assert } from "node:assert";
import { access, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, test } from "bun:test";

import {
  DEFAULT_PDF_CSS,
  markdownToHtml,
  readDocx,
  readOffice,
  readPptx,
  readXlsx,
  writeDocx,
  writeOffice,
  writePptx,
  writeXlsx,
} from "../src/office/index.ts";
import {
  isSafeUrl,
  isTableSeparatorRow,
  parseInline,
  parseMarkdownBlocks,
  splitTableRow,
} from "../src/office/markdown.ts";
import {
  attr,
  childElements,
  decodeXmlEntities,
  descendants,
  escapeXml,
  firstChild,
  isOle2Header,
  parseRelationships,
  parseXml,
  readZipText,
  resolveOoxmlTarget,
  textContent,
  unzipOoxml,
  zipOoxml,
} from "../src/office/xml.ts";
import { columnIndexToLetters } from "../src/office/xlsx.ts";

const tempDirs: string[] = [];

async function makeTempDir(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "cua-office-tools-"));
  tempDirs.push(dir);
  return dir;
}

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const copy = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(copy).set(bytes);
  return copy;
}

function textEntry(entries: Record<string, Uint8Array>, path: string): string {
  const text = readZipText(entries, path);
  assert.ok(text !== null, `expected zip entry ${path}`);
  return text;
}

afterEach(async () => {
  await Promise.all(
    tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })),
  );
});

test("decodeXmlEntities decodes named, decimal, and hex entities", () => {
  assert.equal(
    decodeXmlEntities("&amp; &lt; &gt; &quot; &apos; &nbsp;"),
    "& < > \" ' \u00a0",
  );
  assert.equal(
    decodeXmlEntities("line&#10;break&#x2014;emoji&#x1F600;"),
    "line\nbreak\u2014emoji\u{1F600}",
  );
  assert.equal(decodeXmlEntities("plain text"), "plain text");
  assert.equal(
    decodeXmlEntities("&unknown; &#x110000; &#99999999; &#xZZ;"),
    "&unknown; &#x110000; &#99999999; &#xZZ;",
  );
});

test("escapeXml escapes markup and strips XML 1.0 illegal control characters", () => {
  assert.equal(
    escapeXml("<tag attr=\"x\" data='y'>a & b</tag>"),
    "&lt;tag attr=&quot;x&quot; data=&apos;y&apos;&gt;a &amp; b&lt;/tag&gt;",
  );
  const dirty = [
    "a",
    "\u0000",
    "b",
    "\u0001",
    "c",
    "\u0008",
    "d",
    "\u000b",
    "\u000c",
    "e",
    "\u000e",
    "\u001f",
    "f",
    "\t",
    "\n",
    "\r",
    "g",
    "\ufffe",
    "h",
    "\uffff",
    "i",
  ].join("");
  assert.equal(escapeXml(dirty), "abcdef\t\n\rghi");
});

test("parseXml handles declarations, comments, CDATA, namespaces, attributes, and self-closing tags", () => {
  const xml = [
    "\ufeff<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
    "<!-- comment with <tag> inside -->",
    '<w:root xmlns:w="urn:w" xmlns:r="urn:r" single=\'a > b\' double="c > d" r:id="rId7">',
    "<w:empty/>",
    "<![CDATA[<raw&text>]]>",
    "<w:p>Hello &amp; &#x2014; world<w:r>!</w:r></w:p>",
    "</w:root>",
  ].join("");

  const root = parseXml(xml);
  assert.ok(root);
  assert.equal(root.name, "w:root");
  assert.equal(root.localName, "root");
  assert.equal(root.attrs.single, "a > b");
  assert.equal(root.attrs.double, "c > d");
  assert.equal(attr(root, "id"), "rId7");

  const elements = childElements(root);
  assert.deepEqual(
    elements.map((element) => element.name),
    ["w:empty", "w:p"],
  );
  const empty = firstChild(root, "empty");
  assert.ok(empty);
  assert.equal(Object.keys(empty.attrs).length, 0);

  const cdata = root.children.filter(
    (child): child is string => typeof child === "string",
  );
  assert.deepEqual(cdata, ["<raw&text>"]);

  const paragraph = firstChild(root, "p");
  assert.ok(paragraph);
  assert.equal(textContent(paragraph), "Hello & \u2014 world!");
  assert.equal(descendants(root, "r").length, 1);

  assert.equal(parseXml("just text"), null);
  assert.equal(parseXml("<!-- only a comment -->"), null);
});

test("resolveOoxmlTarget resolves relative, sibling, absolute, and clamps traversal", () => {
  assert.equal(
    resolveOoxmlTarget("word/document.xml", "../slides/slide1.xml"),
    "slides/slide1.xml",
  );
  assert.equal(
    resolveOoxmlTarget("ppt/slides/slide1.xml", "../notesSlides/notesSlide1.xml"),
    "ppt/notesSlides/notesSlide1.xml",
  );
  assert.equal(
    resolveOoxmlTarget("xl/workbook.xml", "worksheets/sheet1.xml"),
    "xl/worksheets/sheet1.xml",
  );
  assert.equal(
    resolveOoxmlTarget("xl/workbook.xml", "/xl/worksheets/sheet1.xml"),
    "xl/worksheets/sheet1.xml",
  );
  assert.equal(
    resolveOoxmlTarget("word/document.xml", "../../../../etc/passwd"),
    "etc/passwd",
  );
  assert.equal(
    resolveOoxmlTarget("word/document.xml", "..\\media\\image1.png"),
    "media/image1.png",
  );
});

test("unzipOoxml rejects OLE2 headers and non-ZIP input", () => {
  const ole2 = new Uint8Array([0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]);
  assert.equal(isOle2Header(ole2), true);
  assert.equal(isOle2Header(new Uint8Array([0x50, 0x4b, 0x03, 0x04])), false);
  assert.equal(isOle2Header(new Uint8Array([0xd0, 0xcf])), false);

  assert.throws(
    () => unzipOoxml(ole2),
    /Legacy binary Office format \(OLE2\) is not supported/,
  );
  assert.throws(
    () => unzipOoxml(new TextEncoder().encode("not a zip")),
    /not a valid OOXML ZIP archive/,
  );
  assert.throws(
    () => unzipOoxml(new Uint8Array([0x50, 0x4b])),
    /not a valid OOXML ZIP archive/,
  );
  assert.throws(
    () => unzipOoxml(new Uint8Array(0)),
    /not a valid OOXML ZIP archive/,
  );

  const entries = unzipOoxml(
    zipOoxml({
      "word/document.xml": "<w:document/>",
      "xl\\workbook.xml": "workbook",
    }),
  );
  assert.equal(readZipText(entries, "word/document.xml"), "<w:document/>");
  assert.equal(readZipText(entries, "xl/workbook.xml"), "workbook");
  assert.equal(readZipText(entries, "missing.xml"), null);
});

test("parseMarkdownBlocks parses headings 1-6, paragraphs, horizontal rules, and blockquotes", () => {
  const markdown = [
    "# H1",
    "",
    "## H2",
    "",
    "### H3",
    "",
    "#### H4",
    "",
    "##### H5",
    "",
    "###### H6",
    "",
    "first line",
    "second line",
    "",
    "---",
    "",
    "***",
    "",
    "___",
    "",
    "> quoted one",
    "> quoted two",
  ].join("\n");

  assert.deepEqual(parseMarkdownBlocks(markdown), [
    { type: "heading", level: 1, text: "H1" },
    { type: "heading", level: 2, text: "H2" },
    { type: "heading", level: 3, text: "H3" },
    { type: "heading", level: 4, text: "H4" },
    { type: "heading", level: 5, text: "H5" },
    { type: "heading", level: 6, text: "H6" },
    { type: "paragraph", text: "first line\nsecond line" },
    { type: "hr" },
    { type: "hr" },
    { type: "hr" },
    { type: "blockquote", lines: ["quoted one", "quoted two"] },
  ]);
});

test("parseMarkdownBlocks parses backtick and tilde fenced code blocks and markdownToHtml renders them", () => {
  const markdown = [
    "```ts",
    "const a = 1;",
    "```",
    "",
    "~~~js",
    "console.log(a);",
    "~~~",
  ].join("\n");

  assert.deepEqual(parseMarkdownBlocks(markdown), [
    { type: "code", language: "ts", code: "const a = 1;" },
    { type: "code", language: "js", code: "console.log(a);" },
  ]);

  const html = markdownToHtml("```ts\nconst x = 1 < 2;\n```", {
    includeDefaultCss: false,
  });
  assert.ok(html.includes("<pre><code>const x = 1 &lt; 2;</code></pre>"));
});

test("parseMarkdownBlocks parses GFM pipe tables with escaped pipes and separator rows", () => {
  const markdown = [
    "| Name | Expression | Empty |",
    "| :--- | ---: | :---: |",
    "| Alice | A \\| B |  |",
    "| Bob | 2 | x |",
  ].join("\n");

  assert.deepEqual(parseMarkdownBlocks(markdown), [
    {
      type: "table",
      rows: [
        ["Name", "Expression", "Empty"],
        ["Alice", "A | B", ""],
        ["Bob", "2", "x"],
      ],
    },
  ]);

  assert.deepEqual(splitTableRow("| a \\| b | c |"), ["a | b", "c"]);
  assert.equal(isTableSeparatorRow([":---", "---:", ":---:"]), true);
  assert.equal(isTableSeparatorRow(["---", "text"]), false);
});

test("parseMarkdownBlocks parses nested bullet and ordered lists with indentation", () => {
  const markdown = [
    "- root",
    "  - child",
    "    - grandchild",
    "  * sibling",
    "",
    "1. first",
    "2. second",
    "   1. nested ordered",
    "3) paren ordered",
  ].join("\n");

  assert.deepEqual(parseMarkdownBlocks(markdown), [
    {
      type: "list",
      ordered: false,
      items: [
        { indent: 0, text: "root" },
        { indent: 1, text: "child" },
        { indent: 2, text: "grandchild" },
        { indent: 1, text: "sibling" },
      ],
    },
    {
      type: "list",
      ordered: true,
      items: [
        { indent: 0, text: "first" },
        { indent: 0, text: "second" },
        { indent: 1, text: "nested ordered" },
        { indent: 0, text: "paren ordered" },
      ],
    },
  ]);
});

test("parseInline parses bold, italic, bold-italic, code, strike, and links", () => {
  assert.deepEqual(
    parseInline(
      "**bold** and *italic* and ***both*** and `code` and ~~strike~~ and [label](https://example.com)",
    ),
    [
      { type: "bold", text: "bold" },
      { type: "text", text: " and " },
      { type: "italic", text: "italic" },
      { type: "text", text: " and " },
      { type: "boldItalic", text: "both" },
      { type: "text", text: " and " },
      { type: "code", text: "code" },
      { type: "text", text: " and " },
      { type: "strike", text: "strike" },
      { type: "text", text: " and " },
      { type: "link", text: "label", href: "https://example.com" },
    ],
  );
});

test("markdownToHtml escapes script HTML and attribute-breaking text", () => {
  const html = markdownToHtml(
    "Hello <script>alert(1)</script>\n\n**<img src=x onerror=alert(1)>**",
    { title: "<Title & Co>", includeDefaultCss: false },
  );
  assert.ok(!html.includes("<script"));
  assert.ok(html.includes("&lt;script&gt;alert(1)&lt;/script&gt;"));
  assert.ok(!html.includes("<img"));
  assert.ok(html.includes("<strong>&lt;img src=x onerror=alert(1)&gt;</strong>"));
  assert.ok(html.includes("<title>&lt;Title &amp; Co&gt;</title>"));
});

test("markdownToHtml and isSafeUrl sanitize unsafe URL schemes", () => {
  const safe = markdownToHtml(
    "[https](https://example.com/a?b=1&c=2) [http](http://example.com) [mail](mailto:person@example.com) [anchor](#section)",
    { includeDefaultCss: false },
  );
  assert.ok(safe.includes('<a href="https://example.com/a?b=1&amp;c=2">https</a>'));
  assert.ok(safe.includes('<a href="http://example.com">http</a>'));
  assert.ok(safe.includes('<a href="mailto:person@example.com">mail</a>'));
  assert.ok(safe.includes('<a href="#section">anchor</a>'));

  for (const markdown of [
    "[js](javascript:alert(1))",
    "[file](file:///etc/passwd)",
    "[data](data:text/html;base64,PHNjcmlwdD4=)",
  ]) {
    const html = markdownToHtml(markdown, { includeDefaultCss: false });
    assert.ok(!html.includes("<a"), `unsafe link rendered as anchor: ${markdown}`);
    assert.ok(!html.includes("href="), `unsafe link kept href: ${markdown}`);
  }
  const jsHtml = markdownToHtml("[js](javascript:alert(1))", {
    includeDefaultCss: false,
  });
  assert.ok(jsHtml.includes("js"));
  assert.ok(!jsHtml.includes("javascript:"));
  assert.equal(
    parseInline("[js](javascript:alert(1))").every((span) => span.type === "text"),
    true,
  );

  assert.equal(isSafeUrl("https://example.com"), true);
  assert.equal(isSafeUrl("http://example.com"), true);
  assert.equal(isSafeUrl("mailto:person@example.com"), true);
  assert.equal(isSafeUrl("#section"), true);
  assert.equal(isSafeUrl("/relative"), true);
  assert.equal(isSafeUrl("javascript:alert(1)"), false);
  assert.equal(isSafeUrl("file:///etc/passwd"), false);
  assert.equal(isSafeUrl("data:text/html,<script>"), false);
  assert.equal(isSafeUrl("   "), false);
});

test("markdownToHtml renders headings, paragraphs, lists, blockquotes, and tables", () => {
  const markdown = [
    "# Heading",
    "",
    "Paragraph **bold** *italic* ***both*** `code` ~~strike~~ [link](https://example.com)",
    "",
    "line one",
    "line two",
    "",
    "- one",
    "  - nested",
    "",
    "1. first",
    "2. second",
    "",
    "> quote",
    "",
    "---",
    "",
    "| A | B |",
    "| --- | --- |",
    "| 1 | 2 |",
  ].join("\n");

  const html = markdownToHtml(markdown, { includeDefaultCss: false });
  assert.ok(html.includes("<h1>Heading</h1>"));
  assert.ok(
    html.includes(
      '<p>Paragraph <strong>bold</strong> <em>italic</em> <strong><em>both</em></strong> <code>code</code> <del>strike</del> <a href="https://example.com">link</a></p>',
    ),
  );
  assert.ok(html.includes("<p>line one<br>line two</p>"));
  assert.ok(
    html.includes(
      '<ul><li>one</li><li style="margin-left:16pt">nested</li></ul>',
    ),
  );
  assert.ok(html.includes("<ol><li>first</li><li>second</li></ol>"));
  assert.ok(html.includes("<blockquote><p>quote</p></blockquote>"));
  assert.ok(html.includes("<hr>"));
  assert.ok(
    html.includes(
      "<table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody></table>",
    ),
  );
});

test("writeDocx / readDocx round-trips headings, inline formatting, links, and blockquotes", () => {
  const markdown = [
    "# H1",
    "",
    "## H2",
    "",
    "### H3",
    "",
    "#### H4",
    "",
    "##### H5",
    "",
    "###### H6",
    "",
    "**bold** *italic* ***both*** `code` ~~strike~~ [link](https://example.com/path?a=1&b=2)",
    "",
    "> quoted line",
  ].join("\n");

  const bytes = writeDocx({ markdown, title: "Doc", author: "Tester" });
  const result = readDocx(bytes);
  assert.equal(result.format, "docx");
  const expected = [
    "# H1",
    "## H2",
    "### H3",
    "#### H4",
    "##### H5",
    "###### H6",
    "**bold** *italic* ***both*** `code` ~~strike~~ [link](https://example.com/path?a=1&b=2)",
    "> quoted line",
  ].join("\n");
  assert.equal(result.markdown, expected);
  assert.deepEqual(result.paragraphs, expected.split("\n"));
  assert.deepEqual(result.tables, []);

  const entries = unzipOoxml(bytes);
  const documentXml = textEntry(entries, "word/document.xml");
  const relsXml = textEntry(entries, "word/_rels/document.xml.rels");
  assert.ok(documentXml.includes('<w:hyperlink r:id="rId5">'));
  assert.ok(relsXml.includes("relationships/hyperlink"));
  assert.ok(relsXml.includes('Target="https://example.com/path?a=1&amp;b=2"'));
  assert.ok(relsXml.includes('TargetMode="External"'));
  assert.equal(
    parseRelationships(relsXml).get("rId5")?.target,
    "https://example.com/path?a=1&b=2",
  );
});

test("writeDocx / readDocx round-trips bullet and numbered lists using numbering.xml", () => {
  const markdown = [
    "- bullet one",
    "- bullet two",
    "  - nested bullet",
    "",
    "1. first",
    "2. second",
    "   1. nested ordered",
  ].join("\n");

  const bytes = writeDocx({ markdown });
  const result = readDocx(bytes);
  assert.equal(
    result.markdown,
    [
      "- bullet one",
      "- bullet two",
      "  - nested bullet",
      "1. first",
      "1. second",
      "  1. nested ordered",
    ].join("\n"),
  );

  const entries = unzipOoxml(bytes);
  const numberingXml = textEntry(entries, "word/numbering.xml");
  assert.ok(numberingXml.includes('<w:numFmt w:val="bullet"/>'));
  assert.ok(numberingXml.includes('<w:numFmt w:val="decimal"/>'));
  const documentXml = textEntry(entries, "word/document.xml");
  assert.ok(documentXml.includes('<w:numId w:val="1"/>'));
  assert.ok(documentXml.includes('<w:numId w:val="2"/>'));
  assert.ok(documentXml.includes('<w:ilvl w:val="1"/>'));
});

test("writeDocx / readDocx renders horizontal rules and round-trips tables", () => {
  const markdown = [
    "Before",
    "",
    "---",
    "",
    "| Name | Note |",
    "| --- | --- |",
    "| Alice | A \\| B |",
    "| Bob | plain |",
  ].join("\n");

  const bytes = writeDocx({ markdown });
  const result = readDocx(bytes);
  assert.deepEqual(result.tables, [
    [
      ["**Name**", "**Note**"],
      ["Alice", "A | B"],
      ["Bob", "plain"],
    ],
  ]);
  assert.equal(
    result.markdown,
    [
      "Before",
      "",
      "| **Name** | **Note** |",
      "| --- | --- |",
      "| Alice | A \\| B |",
      "| Bob | plain |",
    ].join("\n"),
  );

  const documentXml = textEntry(unzipOoxml(bytes), "word/document.xml");
  assert.ok(documentXml.includes("<w:pBdr>"));
  assert.ok(documentXml.includes("<w:tbl>"));
  assert.ok(documentXml.includes("<w:tblGrid>"));
});

test("writeDocx / readDocx round-trips fenced code block content", () => {
  const markdown = [
    "```js",
    "const value = 1;",
    "console.log(value);",
    "```",
  ].join("\n");

  const bytes = writeDocx({ markdown });
  const result = readDocx(bytes);
  assert.equal(
    result.markdown,
    ["`const value = 1;`", "`console.log(value);`"].join("\n"),
  );
  assert.deepEqual(result.paragraphs, [
    "`const value = 1;`",
    "`console.log(value);`",
  ]);

  const documentXml = textEntry(unzipOoxml(bytes), "word/document.xml");
  assert.ok(documentXml.includes('w:ascii="Consolas"'));
  assert.ok(documentXml.includes('w:fill="F8F8F8"'));
});

test("writeOffice and readOffice round-trip DOCX through Unicode paths and file URLs", async () => {
  const dir = await makeTempDir();
  const dest = join(dir, "资料-café", "résumé-文档.docx");
  const written = await writeOffice(dest, {
    markdown: "# 标题\n\nUnicode **内容**",
  });
  assert.equal(written.ok, true);
  assert.equal(written.format, "docx");
  assert.equal(written.path, resolve(dest));
  assert.ok(written.bytes > 0);
  const fileBytes = await readFile(dest);
  assert.equal(written.bytes, fileBytes.byteLength);

  for (const input of [dest, pathToFileURL(dest).toString(), pathToFileURL(dest)]) {
    const result = await readOffice(input);
    assert.equal(result.format, "docx");
    assert.equal(result.markdown, "# 标题\nUnicode **内容**");
    assert.equal(result.path, resolve(dest));
    assert.equal(result.truncated, false);
  }

  const urlDest = join(dir, "输出-é", "笔记.docx");
  const writtenFromUrl = await writeOffice(pathToFileURL(urlDest), {
    format: "docx",
    markdown: "## 文档\n\n内容",
  });
  assert.equal(writtenFromUrl.ok, true);
  assert.equal(writtenFromUrl.path, resolve(urlDest));
  assert.equal(writtenFromUrl.format, "docx");
  const urlRead = await readOffice(pathToFileURL(urlDest).toString());
  assert.equal(urlRead.markdown, "## 文档\n内容");
  assert.equal(urlRead.path, resolve(urlDest));
});

test("writeXlsx / readXlsx extracts titled Markdown tables and coerces cells", () => {
  const markdown = [
    "# Sales",
    "",
    "| Item | Qty | Price | Note |",
    "| --- | --- | --- | --- |",
    "| Apple | 12 | 1.5 | fresh |",
    "| 007 | -3 |  |  |",
    "",
    "## Inventory",
    "",
    "| SKU | Count |",
    "| --- | --- |",
    "| A-1 | 4 |",
  ].join("\n");

  const result = readXlsx(writeXlsx({ markdown }));
  assert.equal(result.format, "xlsx");
  assert.deepEqual(result.sheets, [
    {
      name: "Sales",
      rows: [
        ["Item", "Qty", "Price", "Note"],
        ["Apple", 12, 1.5, "fresh"],
        ["007", -3, "", ""],
      ],
    },
    {
      name: "Inventory",
      rows: [
        ["SKU", "Count"],
        ["A-1", 4],
      ],
    },
  ]);
  assert.ok(result.markdown.startsWith("## Sales\n\n| Item | Qty | Price | Note |"));
  assert.ok(result.markdown.includes("## Inventory\n\n| SKU | Count |"));
});

test("writeXlsx falls back to a Content sheet when Markdown has no tables", () => {
  const result = readXlsx(
    writeXlsx({ markdown: "Line one\nLine two\n\nLine four" }),
  );
  assert.deepEqual(result.sheets, [
    {
      name: "Content",
      rows: [["Line one"], ["Line two"], [""], ["Line four"]],
    },
  ]);
  assert.ok(result.markdown.startsWith("## Content"));
});

test("writeXlsx / readXlsx round-trips structured sheets with formulas, sparse cells, and wide columns", () => {
  const bytes = writeXlsx({
    sheets: [
      {
        name: "Mixed",
        rows: [
          ["number", "boolean", "text", "empty", "formula", "extra"],
          [42, true, "hello", null, { formula: "SUM(B2:B3)", value: 30 }, "x"],
          [],
          [-3.5, false, "world", undefined, { formula: "=1+1", value: 2 }, "y"],
        ],
      },
      {
        name: "Wide",
        rows: [Array.from({ length: 28 }, (_, index) => index)],
      },
    ],
  });

  const result = readXlsx(bytes);
  assert.deepEqual(result.sheets, [
    {
      name: "Mixed",
      rows: [
        ["number", "boolean", "text", "empty", "formula", "extra"],
        [42, true, "hello", null, 30, "x"],
        [null, null, null, null, null, null],
        [-3.5, false, "world", null, 2, "y"],
      ],
    },
    {
      name: "Wide",
      rows: [Array.from({ length: 28 }, (_, index) => index)],
    },
  ]);

  const entries = unzipOoxml(bytes);
  const mixedXml = textEntry(entries, "xl/worksheets/sheet1.xml");
  assert.ok(mixedXml.includes("<f>SUM(B2:B3)</f><v>30</v>"));
  assert.ok(mixedXml.includes("<f>1+1</f><v>2</v>"));
  assert.ok(mixedXml.includes('r="F2"'));
  const wideXml = textEntry(entries, "xl/worksheets/sheet2.xml");
  assert.ok(wideXml.includes('r="AA1"'));
  assert.ok(wideXml.includes('r="AB1"'));
  assert.ok(wideXml.includes('<dimension ref="A1:AB1"/>'));
  assert.ok(result.markdown.includes("## Mixed"));
  assert.ok(result.markdown.includes("## Wide"));
});

test("columnIndexToLetters maps indices past Z to multi-letter columns", () => {
  assert.equal(columnIndexToLetters(0), "A");
  assert.equal(columnIndexToLetters(25), "Z");
  assert.equal(columnIndexToLetters(26), "AA");
  assert.equal(columnIndexToLetters(27), "AB");
  assert.equal(columnIndexToLetters(51), "AZ");
  assert.equal(columnIndexToLetters(52), "BA");
  assert.equal(columnIndexToLetters(701), "ZZ");
  assert.equal(columnIndexToLetters(702), "AAA");
});

test("writeXlsx sanitizes sheet names and deduplicates case-insensitively", () => {
  const names = [
    "A\\B/C*D?E[F]:G",
    "'Quoted Name'",
    "A".repeat(40),
    "Report",
    "Report",
    "report",
    "   ",
    "A".repeat(40),
  ];
  const result = readXlsx(
    writeXlsx({ sheets: names.map((name) => ({ name, rows: [[1]] })) }),
  );
  const sheetNames = result.sheets.map((sheet) => sheet.name);
  assert.deepEqual(sheetNames, [
    "A_B_C_D_E_F__G",
    "Quoted Name",
    "A".repeat(31),
    "Report",
    "Report (2)",
    "report (3)",
    "Sheet7",
    `${"A".repeat(27)} (2)`,
  ]);
  assert.equal(
    sheetNames.every((name) => name.length <= 31),
    true,
  );
});

test("readXlsx formats numeric cells as dates for built-in and custom date styles", () => {
  const bytes = zipOoxml({
    "xl/workbook.xml":
      '<?xml version="1.0"?>' +
      '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" ' +
      'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
      '<sheets><sheet name="Dates" sheetId="1" r:id="rId1"/></sheets></workbook>',
    "xl/_rels/workbook.xml.rels":
      '<?xml version="1.0"?>' +
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
      '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>' +
      "</Relationships>",
    "xl/styles.xml":
      '<?xml version="1.0"?>' +
      '<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
      '<numFmts count="2">' +
      '<numFmt numFmtId="164" formatCode="yyyy-mm-dd"/>' +
      '<numFmt numFmtId="165" formatCode="0.00%"/>' +
      "</numFmts>" +
      '<cellXfs count="4">' +
      '<xf numFmtId="14"/><xf numFmtId="164"/><xf numFmtId="3"/><xf numFmtId="165"/>' +
      "</cellXfs></styleSheet>",
    "xl/worksheets/sheet1.xml":
      '<?xml version="1.0"?>' +
      '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
      '<sheetData><row r="1">' +
      '<c r="A1" s="0"><v>25569</v></c>' +
      '<c r="B1" s="1"><v>25569.5</v></c>' +
      '<c r="C1" s="2"><v>12345</v></c>' +
      '<c r="D1" s="3"><v>0.5</v></c>' +
      '<c r="E1" t="inlineStr"><is><t>hello</t></is></c>' +
      "</row></sheetData></worksheet>",
  });

  const result = readXlsx(bytes);
  assert.deepEqual(result.sheets, [
    {
      name: "Dates",
      rows: [
        [
          "1970-01-01",
          "1970-01-01T12:00:00.000Z",
          12345,
          0.5,
          "hello",
        ],
      ],
    },
  ]);
  assert.ok(result.markdown.includes("## Dates"));
  assert.ok(result.markdown.includes("| 1970-01-01 | 1970-01-01T12:00:00.000Z |"));
});

test("readXlsx ignores <rPh> phonetic runs in shared strings and inline strings", () => {
  const bytes = zipOoxml({
    "xl/workbook.xml":
      '<?xml version="1.0"?>' +
      '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" ' +
      'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
      '<sheets><sheet name="CJK" sheetId="1" r:id="rId1"/></sheets></workbook>',
    "xl/_rels/workbook.xml.rels":
      '<?xml version="1.0"?>' +
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
      '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>' +
      "</Relationships>",
    "xl/sharedStrings.xml":
      '<?xml version="1.0"?>' +
      '<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
      '<si><t>東京</t><rPh sb="0" eb="2"><t>トウキョウ</t></rPh></si>' +
      '<si><r><t>大阪</t></r><r><t>市</t></r><rPh sb="0" eb="2"><t>オオサカ</t></rPh></si>' +
      "</sst>",
    "xl/worksheets/sheet1.xml":
      '<?xml version="1.0"?>' +
      '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
      '<sheetData><row r="1">' +
      '<c r="A1" t="s"><v>0</v></c>' +
      '<c r="B1" t="s"><v>1</v></c>' +
      '<c r="C1" t="inlineStr"><is><t>京都</t><rPh sb="0" eb="2"><t>キョウト</t></rPh></is></c>' +
      "</row></sheetData></worksheet>",
  });

  const result = readXlsx(bytes);
  assert.deepEqual(result.sheets, [
    {
      name: "CJK",
      rows: [["東京", "大阪市", "京都"]],
    },
  ]);
});

test("writePptx / readPptx splits Markdown slides with bullets, formatting, tables, and notes", () => {
  const markdown = [
    "# Intro",
    "",
    "- First bullet",
    "- Second bullet",
    "",
    "1. One",
    "2. Two",
    "",
    "**Bold** and *italic* text",
    "",
    "| Name | Value |",
    "| --- | --- |",
    "| A | 1 |",
    "",
    "> **Notes:** Speaker note here",
    "",
    "---",
    "",
    "## Next Slide",
    "",
    "Some body",
    "",
    "> **Notes:** Second note",
  ].join("\n");

  const result = readPptx(writePptx({ markdown }));
  assert.equal(result.format, "pptx");
  assert.deepEqual(result.slides, [
    {
      number: 1,
      title: "Intro",
      body: [
        "- First bullet",
        "- Second bullet",
        "1. One",
        "1. Two",
        "**Bold** and *italic* text",
      ],
      tables: [
        [
          ["Name", "Value"],
          ["A", "1"],
        ],
      ],
      notes: "Speaker note here",
    },
    {
      number: 2,
      title: "Next Slide",
      body: ["Some body"],
      tables: [],
      notes: "Second note",
    },
  ]);
  assert.ok(result.markdown.includes("## Slide 1: Intro"));
  assert.ok(result.markdown.includes("> **Notes:** Speaker note here"));
  assert.ok(result.markdown.includes("## Slide 2: Next Slide"));
  assert.ok(result.markdown.includes("> **Notes:** Second note"));
});

test("writePptx / readPptx round-trips structured slides and writes slide/notes relationships", () => {
  const bytes = writePptx({
    title: "Deck",
    slides: [
      {
        title: "One",
        body: "Body line",
        bullets: ["b1", "b2"],
        tables: [
          [
            ["H1", "H2"],
            ["c1", "c2"],
          ],
        ],
        notes: "note one",
      },
      { title: "Two", bullets: ["only"], notes: "" },
    ],
  });

  const result = readPptx(bytes);
  assert.deepEqual(result.slides, [
    {
      number: 1,
      title: "One",
      body: ["Body line", "- b1", "- b2"],
      tables: [
        [
          ["H1", "H2"],
          ["c1", "c2"],
        ],
      ],
      notes: "note one",
    },
    {
      number: 2,
      title: "Two",
      body: ["- only"],
      tables: [],
      notes: "",
    },
  ]);

  const entries = unzipOoxml(bytes);
  const presentationXml = textEntry(entries, "ppt/presentation.xml");
  const presentationRels = parseRelationships(
    textEntry(entries, "ppt/_rels/presentation.xml.rels"),
  );
  const slideEntry1 = '<p:sldId id="256" r:id="rId4"/>';
  const slideEntry2 = '<p:sldId id="257" r:id="rId5"/>';
  assert.ok(presentationXml.includes(slideEntry1));
  assert.ok(presentationXml.includes(slideEntry2));
  assert.ok(presentationXml.indexOf(slideEntry1) < presentationXml.indexOf(slideEntry2));
  assert.ok(presentationXml.includes('<p:notesMasterId r:id="rId3"/>'));
  assert.equal(presentationRels.get("rId3")?.target, "notesMasters/notesMaster1.xml");
  assert.equal(presentationRels.get("rId4")?.target, "slides/slide1.xml");
  assert.equal(presentationRels.get("rId5")?.target, "slides/slide2.xml");

  const slide1Rels = parseRelationships(
    textEntry(entries, "ppt/slides/_rels/slide1.xml.rels"),
  );
  const slide2Rels = parseRelationships(
    textEntry(entries, "ppt/slides/_rels/slide2.xml.rels"),
  );
  const slide1NotesRel = [...slide1Rels.values()].find((rel) =>
    rel.type.toLowerCase().includes("notesslide"),
  );
  assert.equal(slide1NotesRel?.target, "../notesSlides/notesSlide1.xml");
  assert.notEqual(entries["ppt/notesSlides/notesSlide1.xml"], undefined);
  assert.ok(
    textEntry(entries, "ppt/notesSlides/notesSlide1.xml").includes("note one"),
  );
  assert.equal(
    [...slide2Rels.values()].some((rel) =>
      rel.type.toLowerCase().includes("notesslide"),
    ),
    false,
  );
  assert.equal(entries["ppt/notesSlides/notesSlide2.xml"], undefined);
});

test("readPptx follows presentation.xml slide order rather than slide filenames", () => {
  const slideXml = (title: string): string =>
    '<?xml version="1.0"?>' +
    '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" ' +
    'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">' +
    "<p:cSld><p:spTree><p:sp>" +
    '<p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>' +
    `<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>${title}</a:t></a:r></a:p></p:txBody>` +
    "</p:sp></p:spTree></p:cSld></p:sld>";

  const bytes = zipOoxml({
    "ppt/presentation.xml":
      '<?xml version="1.0"?>' +
      '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" ' +
      'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
      '<p:sldIdLst><p:sldId id="256" r:id="rId2"/><p:sldId id="257" r:id="rId1"/></p:sldIdLst>' +
      "</p:presentation>",
    "ppt/_rels/presentation.xml.rels":
      '<?xml version="1.0"?>' +
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
      '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>' +
      '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/>' +
      "</Relationships>",
    "ppt/slides/slide1.xml": slideXml("File One"),
    "ppt/slides/slide2.xml": slideXml("File Two"),
  });

  const result = readPptx(bytes);
  assert.deepEqual(
    result.slides.map((slide) => slide.title),
    ["File Two", "File One"],
  );
  assert.deepEqual(
    result.slides.map((slide) => slide.number),
    [1, 2],
  );
});

test("readPptx preserves XML document order across grouped shapes", () => {
  const bytes = zipOoxml({
    "ppt/presentation.xml":
      '<?xml version="1.0"?>' +
      '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" ' +
      'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
      '<p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>' +
      "</p:presentation>",
    "ppt/_rels/presentation.xml.rels":
      '<?xml version="1.0"?>' +
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
      '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>' +
      "</Relationships>",
    "ppt/slides/slide1.xml":
      '<?xml version="1.0"?>' +
      '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" ' +
      'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">' +
      "<p:cSld><p:spTree>" +
      "<p:sp>" +
      '<p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>' +
      "<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Grouped Order</a:t></a:r></a:p></p:txBody>" +
      "</p:sp>" +
      "<p:grpSp>" +
      "<p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"A\"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>" +
      "<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>First grouped</a:t></a:r></a:p></p:txBody></p:sp>" +
      "<p:sp><p:nvSpPr><p:cNvPr id=\"4\" name=\"B\"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>" +
      "<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Second grouped</a:t></a:r></a:p></p:txBody></p:sp>" +
      "</p:grpSp>" +
      "<p:sp><p:nvSpPr><p:cNvPr id=\"5\" name=\"C\"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>" +
      "<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Trailing top-level</a:t></a:r></a:p></p:txBody></p:sp>" +
      "</p:spTree></p:cSld></p:sld>",
  });

  const result = readPptx(bytes);
  assert.equal(result.slides[0]?.title, "Grouped Order");
  assert.deepEqual(result.slides[0]?.body, [
    "First grouped",
    "Second grouped",
    "Trailing top-level",
  ]);
});

test("readOffice auto-detects raw Uint8Array and ArrayBuffer for docx, xlsx, and pptx", async () => {
  const fixtures = [
    {
      format: "docx" as const,
      bytes: writeDocx({ markdown: "# Doc\n\nBody" }),
    },
    {
      format: "xlsx" as const,
      bytes: writeXlsx({
        markdown: "# Sheet\n\n| A | B |\n| --- | --- |\n| 1 | 2 |",
      }),
    },
    {
      format: "pptx" as const,
      bytes: writePptx({ markdown: "## Slide\n\n- item" }),
    },
  ];

  for (const fixture of fixtures) {
    const fromBytes = await readOffice(new Uint8Array(fixture.bytes));
    assert.equal(fromBytes.format, fixture.format);
    assert.ok(fromBytes.markdown.length > 0);
    assert.equal(fromBytes.truncated, false);
    assert.equal(fromBytes.chars, fromBytes.markdown.length);

    const fromBuffer = await readOffice(toArrayBuffer(fixture.bytes));
    assert.equal(fromBuffer.format, fixture.format);
    assert.equal(fromBuffer.markdown, fromBytes.markdown);
    assert.equal(fromBuffer.truncated, false);
  }
});

test("readOffice truncates markdown at maxChars and reports full character count", async () => {
  const bytes = writeDocx({
    markdown: "# Heading\n\nThis is a longer paragraph for truncation.",
  });
  const full = await readOffice(bytes);
  assert.equal(full.truncated, false);
  assert.equal(full.chars, full.markdown.length);

  const limit = 12;
  const truncated = await readOffice(bytes, { maxChars: limit });
  assert.equal(truncated.truncated, true);
  assert.equal(truncated.chars, full.markdown.length);
  assert.equal(
    truncated.markdown,
    `${full.markdown.slice(0, limit)}\n\n…(truncated)`,
  );
  assert.ok(truncated.markdown.endsWith("…(truncated)"));

  const exact = await readOffice(bytes, { maxChars: full.markdown.length });
  assert.equal(exact.truncated, false);
  assert.equal(exact.chars, full.markdown.length);
  assert.equal(exact.markdown, full.markdown);
});

test("readOffice rejects legacy extensions, unsupported extensions, and OLE2 bytes", async () => {
  const dir = await makeTempDir();
  const legacyCases = [
    ["doc", "docx"],
    ["xls", "xlsx"],
    ["ppt", "pptx"],
  ] as const;
  for (const [ext, replacement] of legacyCases) {
    await assert.rejects(
      readOffice(join(dir, `legacy.${ext}`)),
      new RegExp(
        `Legacy Office format \\(\\.${ext}\\) is not supported; re-save as \\.${replacement} \\(OOXML\\) first`,
      ),
    );
  }

  await assert.rejects(
    readOffice(join(dir, "notes.odt")),
    /Unsupported Office read format: \.odt/,
  );
  await assert.rejects(
    readOffice(join(dir, "notes.txt")),
    /Unsupported Office read format: \.txt/,
  );

  const ole2 = new Uint8Array([0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]);
  await assert.rejects(
    readOffice(ole2),
    /Legacy binary Office format \(OLE2\) is not supported/,
  );
  await assert.rejects(
    readOffice(ole2, { format: "docx" }),
    /Legacy binary Office format \(OLE2\) is not supported/,
  );
  const disguised = join(dir, "legacy-as-docx.docx");
  await writeFile(disguised, ole2);
  await assert.rejects(
    readOffice(disguised),
    /Legacy binary Office format \(OLE2\) is not supported/,
  );
});

test("writeOffice rejects mismatched format and extension without writing a file", async () => {
  const dir = await makeTempDir();
  const dest = join(dir, "mismatch.docx");
  await assert.rejects(
    writeOffice(dest, {
      format: "xlsx",
      markdown: "# Sheet\n\n| A |\n| --- |\n| 1 |",
    }),
    /Output path extension \(\.docx\) does not match requested format \(xlsx\)/,
  );
  await assert.rejects(access(dest));

  await assert.rejects(
    writeOffice(join(dir, "unsupported.odt"), { markdown: "# Doc" }),
    /Unsupported Office write format: \.odt/,
  );
  await assert.rejects(
    writeOffice(join(dir, "no-extension"), { markdown: "# Doc" }),
    /Could not infer Office format from path/,
  );
});

test("writeOffice creates missing nested parent directories and returns metadata", async () => {
  const dir = await makeTempDir();
  const dest = join(dir, "nested", "deep", "output.docx");
  const result = await writeOffice(dest, {
    markdown: "# Nested\n\nContent",
  });
  assert.equal(result.ok, true);
  assert.equal(result.path, resolve(dest));
  assert.equal(result.format, "docx");
  const fileBytes = await readFile(dest);
  assert.equal(result.bytes, fileBytes.byteLength);
  assert.ok(result.bytes > 0);

  const readBack = await readOffice(dest);
  assert.equal(readBack.format, "docx");
  assert.equal(readBack.path, resolve(dest));
  assert.equal(readBack.markdown, "# Nested\nContent");

  const bareDest = join(dir, "explicit-format-out");
  const bare = await writeOffice(bareDest, {
    format: "xlsx",
    markdown: "| A |\n| --- |\n| 1 |",
  });
  assert.equal(bare.ok, true);
  assert.equal(bare.format, "xlsx");
  assert.equal(bare.path, resolve(bareDest));

  const tempDest = join(dir, "report.docx.tmp");
  const tempRes = await writeOffice(tempDest, {
    format: "docx",
    markdown: "# Atomic Temp",
  });
  assert.equal(tempRes.ok, true);
  assert.equal(tempRes.format, "docx");
  const tempRead = await readOffice(tempDest, { format: "docx" });
  assert.equal(tempRead.markdown, "# Atomic Temp");

  await assert.rejects(
    writeOffice(join(dir, "legacy.doc"), { format: "docx", markdown: "# No" }),
    /Legacy Office format \(\.doc\) is not supported/,
  );
});

test("DEFAULT_PDF_CSS leaves page size and margins to Playwright pdf options", () => {
  assert.equal(DEFAULT_PDF_CSS.includes("@page"), false);
});

test("parseMarkdownBlocks preserves trailing # in headings unless preceded by whitespace", () => {
  assert.deepEqual(parseMarkdownBlocks("# C#\n\n## Intro to F#\n\n### Title ###"), [
    { type: "heading", level: 1, text: "C#" },
    { type: "heading", level: 2, text: "Intro to F#" },
    { type: "heading", level: 3, text: "Title" },
  ]);
});

test("isSafeUrl rejects protocol-relative URLs and control-character obfuscation", () => {
  assert.equal(isSafeUrl("//evil.example/path"), false);
  assert.equal(isSafeUrl("java\tscript:alert(1)"), false);
  assert.equal(isSafeUrl("java\nscript:alert(1)"), false);
  assert.equal(isSafeUrl("/relative/path"), true);
});

test("readDocx extracts body-level <w:sdt><w:sdtContent> paragraphs and tables in document order", () => {
  const bytes = zipOoxml({
    "word/document.xml":
      '<?xml version="1.0"?>' +
      '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">' +
      "<w:body>" +
      "<w:sdt><w:sdtContent>" +
      '<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Cover Title</w:t></w:r></w:p>' +
      "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Key</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Val</w:t></w:r></w:p></w:tc></w:tr></w:tbl>" +
      "</w:sdtContent></w:sdt>" +
      "<w:p><w:r><w:t>Body text</w:t></w:r></w:p>" +
      "</w:body></w:document>",
  });

  const result = readDocx(bytes);
  assert.deepEqual(result.paragraphs, ["# Cover Title", "Body text"]);
  assert.deepEqual(result.tables, [[["Key", "Val"]]]);
  assert.ok(result.markdown.indexOf("# Cover Title") < result.markdown.indexOf("| Key | Val |"));
  assert.ok(result.markdown.indexOf("| Key | Val |") < result.markdown.indexOf("Body text"));
});

test("readPptx prefers explicit title placeholder over preceding non-title shape", () => {
  const bytes = zipOoxml({
    "ppt/presentation.xml":
      '<?xml version="1.0"?>' +
      '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" ' +
      'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
      '<p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>' +
      "</p:presentation>",
    "ppt/_rels/presentation.xml.rels":
      '<?xml version="1.0"?>' +
      '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
      '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>' +
      "</Relationships>",
    "ppt/slides/slide1.xml":
      '<?xml version="1.0"?>' +
      '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" ' +
      'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">' +
      "<p:cSld><p:spTree>" +
      '<p:sp><p:nvSpPr><p:cNvPr id="2" name="Badge"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>' +
      "<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Q4 Badge</a:t></a:r></a:p></p:txBody></p:sp>" +
      '<p:sp><p:nvSpPr><p:cNvPr id="3" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>' +
      "<p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Real Slide Title</a:t></a:r></a:p></p:txBody></p:sp>" +
      "</p:spTree></p:cSld></p:sld>",
  });

  const result = readPptx(bytes);
  assert.equal(result.slides[0]?.title, "Real Slide Title");
  assert.deepEqual(result.slides[0]?.body, ["Q4 Badge"]);
});
