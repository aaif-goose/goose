import { DocxFormatError } from './errors.js';

/**
 * One node of a source-mapped XML tree. Every offset points into the string
 * that was parsed, so an edit is a splice of that string and never a
 * serialization of the tree.
 *
 * `[start, end)` is the whole node. `[openEnd, closeStart)` is its content.
 * For an empty element, text, CDATA or a comment, `openEnd` and `closeStart`
 * both equal `end`.
 */
export interface XmlNode {
  /** The qualified element name, or `#text`, `#cdata`, `#misc` (comment, processing instruction). */
  readonly name: string;
  readonly start: number;
  readonly openEnd: number;
  readonly closeStart: number;
  readonly end: number;
  readonly children: readonly XmlNode[];
  readonly parent: XmlNode | undefined;
}

interface MutableNode {
  name: string;
  start: number;
  openEnd: number;
  closeStart: number;
  end: number;
  children: MutableNode[];
  parent: MutableNode | undefined;
}

function tagEnd(xml: string, from: number): number {
  let quote = '';
  for (let i = from; i < xml.length; i++) {
    const char = xml[i];
    if (quote) {
      if (char === quote) quote = '';
    } else if (char === '"' || char === "'") {
      quote = char;
    } else if (char === '>') {
      return i;
    }
  }
  throw new DocxFormatError('The XML is not well formed: a tag does not end.');
}

function closingIndex(xml: string, marker: string, from: number): number {
  const at = xml.indexOf(marker, from);
  if (at === -1) throw new DocxFormatError('The XML is not well formed: a section does not end.');
  return at + marker.length;
}

export function parseXml(xml: string): XmlNode {
  const root: MutableNode = {
    name: '#document',
    start: 0,
    openEnd: 0,
    closeStart: xml.length,
    end: xml.length,
    children: [],
    parent: undefined,
  };
  let current = root;
  const leaf = (name: string, start: number, end: number) => {
    current.children.push({ name, start, openEnd: end, closeStart: end, end, children: [], parent: current });
  };

  let at = 0;
  while (at < xml.length) {
    if (xml[at] !== '<') {
      const next = xml.indexOf('<', at);
      const end = next === -1 ? xml.length : next;
      leaf('#text', at, end);
      at = end;
    } else if (xml.startsWith('<!--', at)) {
      const end = closingIndex(xml, '-->', at + 4);
      leaf('#misc', at, end);
      at = end;
    } else if (xml.startsWith('<![CDATA[', at)) {
      const end = closingIndex(xml, ']]>', at + 9);
      leaf('#cdata', at, end);
      at = end;
    } else if (xml.startsWith('<?', at)) {
      const end = closingIndex(xml, '?>', at + 2);
      leaf('#misc', at, end);
      at = end;
    } else if (xml.startsWith('<!', at)) {
      throw new DocxFormatError('The XML has a document type declaration, which a .docx part must not have.');
    } else if (xml[at + 1] === '/') {
      const end = tagEnd(xml, at) + 1;
      const name = xml.slice(at + 2, end - 1).trim();
      if (current === root || current.name !== name) {
        throw new DocxFormatError(`The XML is not well formed: "</${name}>" closes nothing.`);
      }
      current.closeStart = at;
      current.end = end;
      current = current.parent as MutableNode;
      at = end;
    } else {
      const end = tagEnd(xml, at) + 1;
      const name = /^[^\s/>]+/.exec(xml.slice(at + 1, end))?.[0];
      if (!name) throw new DocxFormatError('The XML is not well formed: a tag has no name.');
      if (xml[end - 2] === '/') {
        leaf(name, at, end);
      } else {
        const node: MutableNode = { name, start: at, openEnd: end, closeStart: end, end, children: [], parent: current };
        current.children.push(node);
        current = node;
      }
      at = end;
    }
  }
  if (current !== root) throw new DocxFormatError(`The XML is not well formed: "<${current.name}>" does not end.`);
  return root;
}

const ENTITIES: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };

export function unescapeXml(text: string): string {
  if (!text.includes('&')) return text;
  return text.replace(/&(#x[0-9a-fA-F]+|#[0-9]+|[a-z]+);/g, (whole, body: string) => {
    if (body[0] !== '#') return ENTITIES[body] ?? whole;
    const code = body[1] === 'x' ? parseInt(body.slice(2), 16) : parseInt(body.slice(1), 10);
    return code <= 0x10ffff ? String.fromCodePoint(code) : whole;
  });
}

export function escapeXmlText(text: string): string {
  return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

export function escapeXmlAttribute(text: string): string {
  return escapeXmlText(text)
    .replace(/"/g, '&quot;')
    .replace(/[\t\n\r]/g, (char) => `&#${char.charCodeAt(0)};`);
}

export function attributes(xml: string, node: XmlNode): Map<string, string> {
  const found = new Map<string, string>();
  if (node.name[0] === '#') return found;
  const tag = xml.slice(node.start + 1 + node.name.length, node.openEnd);
  for (const match of tag.matchAll(/([^\s=/>]+)\s*=\s*(?:"([^"]*)"|'([^']*)')/g)) {
    found.set(match[1], unescapeXml(match[2] ?? match[3]));
  }
  return found;
}

export function attribute(xml: string, node: XmlNode, name: string): string | undefined {
  return attributes(xml, node).get(name);
}

export function child(node: XmlNode, name: string): XmlNode | undefined {
  return node.children.find((candidate) => candidate.name === name);
}

export function elements(node: XmlNode): XmlNode[] {
  return node.children.filter((candidate) => candidate.name[0] !== '#');
}

export function* descendants(node: XmlNode): Generator<XmlNode> {
  for (const candidate of node.children) {
    yield candidate;
    yield* descendants(candidate);
  }
}

/** The character data directly inside an element, with entities resolved. */
export function textContent(xml: string, node: XmlNode): string {
  let text = '';
  for (const part of node.children) {
    if (part.name === '#text') text += unescapeXml(xml.slice(part.start, part.end));
    else if (part.name === '#cdata') text += xml.slice(part.start + 9, part.end - 3);
  }
  return text;
}

export interface Splice {
  start: number;
  end: number;
  text: string;
}

/** Replaces each `[start, end)` of `source`. Every character outside the splices is copied as it is. */
export function applySplices(source: string, splices: readonly Splice[]): string {
  const ordered = [...splices].sort((a, b) => a.start - b.start || a.end - b.end);
  let out = '';
  let at = 0;
  for (const splice of ordered) {
    if (splice.start < at) throw new Error('Two edits of one document overlap.');
    out += source.slice(at, splice.start) + splice.text;
    at = splice.end;
  }
  return out + source.slice(at);
}
