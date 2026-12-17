import { createRequire } from "node:module";
import type { Unzipped, UnzipOptions, Zippable, ZipOptions } from "fflate/browser";

interface FflateSyncApi {
  strFromU8(dat: Uint8Array, latin1?: boolean): string;
  strToU8(str: string, latin1?: boolean): Uint8Array;
  unzipSync(data: Uint8Array, opts?: UnzipOptions): Unzipped;
  zipSync(data: Zippable, opts?: ZipOptions): Uint8Array;
}

const requireFromHere = createRequire(import.meta.url);
const fflate = requireFromHere("fflate/browser") as FflateSyncApi;
const { strFromU8, strToU8, unzipSync, zipSync } = fflate;

export interface XmlElement {
  readonly name: string;
  readonly localName: string;
  readonly attrs: Readonly<Record<string, string>>;
  readonly children: ReadonlyArray<XmlNode>;
}

export type XmlNode = XmlElement | string;

const OLE2_MAGIC = new Uint8Array([0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]);
const MAX_ZIP_ENTRIES = 10_000;
const MAX_ZIP_UNCOMPRESSED_BYTES = 128 * 1024 * 1024;
const DETERMINISTIC_MTIME = new Date(Date.UTC(2026, 0, 1, 0, 0, 0));

const NAMED_ENTITIES: Readonly<Record<string, string>> = {
  amp: "&",
  lt: "<",
  gt: ">",
  quot: '"',
  apos: "'",
  nbsp: "\u00a0",
};

function splitLocalName(name: string): string {
  const colon = name.indexOf(":");
  return colon === -1 ? name : name.slice(colon + 1);
}

export function decodeXmlEntities(value: string): string {
  if (!value.includes("&")) return value;
  return value.replace(
    /&(#x[0-9a-fA-F]+|#\d+|[A-Za-z][A-Za-z0-9._-]*);/gu,
    (full, entity: string) => {
      if (entity.startsWith("#x") || entity.startsWith("#X")) {
        const codePoint = Number.parseInt(entity.slice(2), 16);
        return Number.isInteger(codePoint) && codePoint >= 0 && codePoint <= 0x10ffff
          ? String.fromCodePoint(codePoint)
          : full;
      }
      if (entity.startsWith("#")) {
        const codePoint = Number.parseInt(entity.slice(1), 10);
        return Number.isInteger(codePoint) && codePoint >= 0 && codePoint <= 0x10ffff
          ? String.fromCodePoint(codePoint)
          : full;
      }
      return NAMED_ENTITIES[entity] ?? full;
    },
  );
}

export function escapeXml(value: string): string {
  // Strip XML 1.0 illegal control characters while keeping tab, LF, CR.
  const cleaned = value.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\uFFFE\uFFFF]/gu, "");
  return cleaned
    .replace(/&/gu, "&amp;")
    .replace(/</gu, "&lt;")
    .replace(/>/gu, "&gt;")
    .replace(/"/gu, "&quot;")
    .replace(/'/gu, "&apos;");
}

function parseAttributes(raw: string): Record<string, string> {
  const attrs: Record<string, string> = Object.create(null) as Record<string, string>;
  let index = 0;
  const length = raw.length;
  while (index < length) {
    while (index < length && /\s/u.test(raw[index] ?? "")) index += 1;
    if (index >= length) break;
    const nameStart = index;
    while (index < length && !/[\s=/>]/u.test(raw[index] ?? "")) index += 1;
    const name = raw.slice(nameStart, index);
    if (!name) {
      index += 1;
      continue;
    }
    while (index < length && /\s/u.test(raw[index] ?? "")) index += 1;
    if (raw[index] !== "=") {
      attrs[name] = "";
      continue;
    }
    index += 1;
    while (index < length && /\s/u.test(raw[index] ?? "")) index += 1;
    const quote = raw[index];
    if (quote === '"' || quote === "'") {
      index += 1;
      const valueStart = index;
      const valueEnd = raw.indexOf(quote, valueStart);
      if (valueEnd === -1) {
        attrs[name] = decodeXmlEntities(raw.slice(valueStart));
        break;
      }
      attrs[name] = decodeXmlEntities(raw.slice(valueStart, valueEnd));
      index = valueEnd + 1;
    } else {
      const valueStart = index;
      while (index < length && !/[\s>]/u.test(raw[index] ?? "")) index += 1;
      attrs[name] = decodeXmlEntities(raw.slice(valueStart, index));
    }
  }
  return attrs;
}

function findTagClose(source: string, start: number): number {
  let quote: string | null = null;
  for (let index = start; index < source.length; index += 1) {
    const ch = source[index];
    if (quote !== null) {
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === ">") {
      return index;
    }
  }
  return -1;
}

interface MutableXmlElement {
  name: string;
  localName: string;
  attrs: Record<string, string>;
  children: XmlNode[];
}

export function parseXml(source: string): XmlElement | null {
  let text = source;
  if (text.charCodeAt(0) === 0xfeff) text = text.slice(1);
  const stack: MutableXmlElement[] = [];
  let root: MutableXmlElement | null = null;
  let index = 0;
  const length = text.length;

  while (index < length) {
    const lt = text.indexOf("<", index);
    if (lt === -1) {
      const trailing = text.slice(index);
      const top = stack.at(-1);
      if (top !== undefined && trailing.length > 0) {
        top.children.push(decodeXmlEntities(trailing));
      }
      break;
    }

    if (lt > index) {
      const top = stack.at(-1);
      if (top !== undefined) {
        top.children.push(decodeXmlEntities(text.slice(index, lt)));
      }
    }

    if (text.startsWith("<!--", lt)) {
      const end = text.indexOf("-->", lt + 4);
      index = end === -1 ? length : end + 3;
      continue;
    }

    if (text.startsWith("<![CDATA[", lt)) {
      const end = text.indexOf("]]>", lt + 9);
      const data = end === -1 ? text.slice(lt + 9) : text.slice(lt + 9, end);
      const top = stack.at(-1);
      if (top !== undefined && data.length > 0) {
        top.children.push(data);
      }
      index = end === -1 ? length : end + 3;
      continue;
    }

    if (text.startsWith("<?", lt)) {
      const end = text.indexOf("?>", lt + 2);
      index = end === -1 ? length : end + 2;
      continue;
    }

    if (text.startsWith("<!", lt)) {
      const end = findTagClose(text, lt + 2);
      index = end === -1 ? length : end + 1;
      continue;
    }

    const gt = findTagClose(text, lt + 1);
    if (gt === -1) break;
    const rawTag = text.slice(lt + 1, gt);
    index = gt + 1;

    if (rawTag.startsWith("/")) {
      const closingName = rawTag.slice(1).trim();
      for (let pos = stack.length - 1; pos >= 0; pos -= 1) {
        const entry = stack[pos];
        if (
          entry !== undefined &&
          (entry.name === closingName || entry.localName === splitLocalName(closingName))
        ) {
          stack.length = pos;
          break;
        }
      }
      continue;
    }

    const selfClosing = rawTag.endsWith("/");
    const body = (selfClosing ? rawTag.slice(0, -1) : rawTag).trim();
    if (!body) continue;

    let nameEnd = 0;
    while (nameEnd < body.length && !/\s/u.test(body[nameEnd] ?? "")) nameEnd += 1;
    const name = body.slice(0, nameEnd);
    const attrText = body.slice(nameEnd);
    const element: MutableXmlElement = {
      name,
      localName: splitLocalName(name),
      attrs: attrText.trim().length > 0 ? parseAttributes(attrText) : Object.create(null) as Record<string, string>,
      children: [],
    };

    const parent = stack.at(-1);
    if (parent !== undefined) {
      parent.children.push(element);
    } else if (root === null) {
      root = element;
    }

    if (!selfClosing) {
      stack.push(element);
    }
  }

  return root;
}

export function isXmlElement(node: XmlNode): node is XmlElement {
  return typeof node !== "string";
}

export function childElements(node: XmlElement, localName?: string): XmlElement[] {
  const result: XmlElement[] = [];
  for (const child of node.children) {
    if (!isXmlElement(child)) continue;
    if (localName === undefined || child.localName === localName) {
      result.push(child);
    }
  }
  return result;
}

export function firstChild(node: XmlElement, localName: string): XmlElement | undefined {
  for (const child of node.children) {
    if (isXmlElement(child) && child.localName === localName) return child;
  }
  return undefined;
}

export function descendants(node: XmlElement, localName: string): XmlElement[] {
  const result: XmlElement[] = [];
  const stack: XmlElement[] = [];
  for (let i = node.children.length - 1; i >= 0; i -= 1) {
    const child = node.children[i];
    if (child !== undefined && isXmlElement(child)) stack.push(child);
  }
  while (stack.length > 0) {
    const current = stack.pop();
    if (current === undefined) continue;
    if (current.localName === localName) result.push(current);
    for (let i = current.children.length - 1; i >= 0; i -= 1) {
      const child = current.children[i];
      if (child !== undefined && isXmlElement(child)) stack.push(child);
    }
  }
  return result;
}

export function textContent(node: XmlElement): string {
  const parts: string[] = [];
  const stack: XmlNode[] = [...node.children].reverse();
  while (stack.length > 0) {
    const current = stack.pop();
    if (current === undefined) continue;
    if (typeof current === "string") {
      parts.push(current);
    } else {
      for (let i = current.children.length - 1; i >= 0; i -= 1) {
        const child = current.children[i];
        if (child !== undefined) stack.push(child);
      }
    }
  }
  return parts.join("");
}

export function attr(node: XmlElement, name: string): string | undefined {
  if (name in node.attrs) return node.attrs[name];
  const suffix = `:${name}`;
  for (const [key, value] of Object.entries(node.attrs)) {
    if (key === name || key.endsWith(suffix)) return value;
  }
  return undefined;
}

export function relIdAttr(node: XmlElement): string | undefined {
  if ("r:id" in node.attrs) return node.attrs["r:id"];
  for (const [key, value] of Object.entries(node.attrs)) {
    if (key.endsWith(":id")) return value;
  }
  return undefined;
}

export function isOle2Header(bytes: Uint8Array): boolean {
  if (bytes.byteLength < OLE2_MAGIC.byteLength) return false;
  for (let i = 0; i < OLE2_MAGIC.byteLength; i += 1) {
    if (bytes[i] !== OLE2_MAGIC[i]) return false;
  }
  return true;
}

export function normalizeZipPath(path: string): string {
  return path.replace(/\\/gu, "/").replace(/^\/+/u, "");
}

export function resolveOoxmlTarget(basePart: string, target: string): string {
  const cleanedTarget = target.replace(/\\/gu, "/");
  if (cleanedTarget.startsWith("/")) {
    return normalizeZipPath(cleanedTarget);
  }
  const baseNormalized = normalizeZipPath(basePart);
  const slash = baseNormalized.lastIndexOf("/");
  const baseDir = slash === -1 ? [] : baseNormalized.slice(0, slash).split("/").filter(Boolean);
  const parts = [...baseDir];
  for (const segment of cleanedTarget.split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (parts.length > 0) parts.pop();
    } else {
      parts.push(segment);
    }
  }
  return parts.join("/");
}

export function unzipOoxml(bytes: Uint8Array): Record<string, Uint8Array> {
  if (isOle2Header(bytes)) {
    throw new Error(
      "Legacy binary Office format (OLE2) is not supported; re-save as OOXML (.docx, .xlsx, or .pptx)",
    );
  }
  if (bytes.byteLength < 4 || bytes[0] !== 0x50 || bytes[1] !== 0x4b) {
    throw new Error("Input is not a valid OOXML ZIP archive");
  }

  let entryCount = 0;
  let totalUncompressed = 0;
  const raw = unzipSync(bytes, {
    filter(file) {
      entryCount += 1;
      if (entryCount > MAX_ZIP_ENTRIES) {
        throw new Error(`OOXML archive exceeds maximum entry count (${MAX_ZIP_ENTRIES})`);
      }
      totalUncompressed += file.originalSize;
      if (totalUncompressed > MAX_ZIP_UNCOMPRESSED_BYTES) {
        throw new Error(
          `OOXML archive exceeds maximum uncompressed size (${MAX_ZIP_UNCOMPRESSED_BYTES} bytes)`,
        );
      }
      return !file.name.endsWith("/");
    },
  });

  const normalized: Record<string, Uint8Array> = Object.create(null) as Record<string, Uint8Array>;
  let actualUncompressed = 0;
  for (const [name, data] of Object.entries(raw)) {
    actualUncompressed += data.byteLength;
    if (actualUncompressed > MAX_ZIP_UNCOMPRESSED_BYTES) {
      throw new Error(
        `OOXML archive exceeds maximum uncompressed size (${MAX_ZIP_UNCOMPRESSED_BYTES} bytes)`,
      );
    }
    normalized[normalizeZipPath(name)] = data;
  }
  return normalized;
}

export function hasZipEntry(entries: Record<string, Uint8Array>, path: string): boolean {
  const key = normalizeZipPath(path);
  if (entries[key] !== undefined) return true;
  const lower = key.toLowerCase();
  for (const candidate of Object.keys(entries)) {
    if (candidate.toLowerCase() === lower) return true;
  }
  return false;
}

export function readZipText(entries: Record<string, Uint8Array>, path: string): string | null {
  const key = normalizeZipPath(path);
  const direct = entries[key];
  if (direct !== undefined) return strFromU8(direct);
  const lower = key.toLowerCase();
  for (const [candidate, data] of Object.entries(entries)) {
    if (candidate.toLowerCase() === lower) return strFromU8(data);
  }
  return null;
}

export function parseRelationships(xml: string | null): Map<string, { target: string; type: string }> {
  const map = new Map<string, { target: string; type: string }>();
  if (!xml) return map;
  const root = parseXml(xml);
  if (!root) return map;
  for (const rel of descendants(root, "Relationship")) {
    const id = attr(rel, "Id");
    const target = attr(rel, "Target");
    const type = attr(rel, "Type") ?? "";
    if (id && target) {
      map.set(id, { target, type });
    }
  }
  return map;
}

export function zipOoxml(entries: Readonly<Record<string, string | Uint8Array>>): Buffer {
  const payload: Record<string, Uint8Array> = {};
  for (const key of Object.keys(entries).sort((a, b) => a.localeCompare(b))) {
    const value = entries[key];
    if (value === undefined) continue;
    payload[normalizeZipPath(key)] = typeof value === "string" ? strToU8(value) : value;
  }
  return Buffer.from(zipSync(payload, { level: 6, mtime: DETERMINISTIC_MTIME }));
}
