import { DocxFormatError } from './errors.js';
import { attributes, descendants, parseXml } from './xml.js';
import { readZip, readZipEntry, type ZipArchive } from './zip.js';

/** The parts of a `.docx` that the engine reads. Every other part stays as zip bytes. */
export interface DocxPackage {
  readonly zip: ZipArchive;
  readonly documentPath: string;
  readonly documentXml: string;
  /** Where the comments part is, or where a new one goes. */
  readonly commentsPath: string;
  /** Undefined when the package has no comments part. */
  readonly commentsXml: string | undefined;
  /** False when the document has no relationship to a comments part yet. */
  readonly commentsRelated: boolean;
}

export interface Relationship {
  id: string;
  type: string;
  target: string;
}

export function decodeXmlPart(bytes: Uint8Array, path: string): string {
  const isUtf16 = (bytes[0] === 0xff && bytes[1] === 0xfe) || (bytes[0] === 0xfe && bytes[1] === 0xff);
  if (isUtf16) throw new DocxFormatError(`The part "${path}" is UTF-16, which is not supported.`);
  try {
    // `ignoreBOM` keeps a byte order mark as a character, so that encoding the text gives the same bytes again.
    return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch {
    throw new DocxFormatError(`The part "${path}" is not valid UTF-8.`);
  }
}

export function encodeXmlPart(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

export function readPartText(zip: ZipArchive, path: string): string | undefined {
  const bytes = readZipEntry(zip, path);
  return bytes ? decodeXmlPart(bytes, path) : undefined;
}

export function relationshipsPath(partPath: string): string {
  const slash = partPath.lastIndexOf('/');
  return `${partPath.slice(0, slash + 1)}_rels/${partPath.slice(slash + 1)}.rels`;
}

export function readRelationships(xml: string): Relationship[] {
  const found: Relationship[] = [];
  for (const node of descendants(parseXml(xml))) {
    if (node.name !== 'Relationship' && !node.name.endsWith(':Relationship')) continue;
    const attrs = attributes(xml, node);
    found.push({ id: attrs.get('Id') ?? '', type: attrs.get('Type') ?? '', target: attrs.get('Target') ?? '' });
  }
  return found;
}

function resolveTarget(fromPart: string, target: string): string {
  if (target.startsWith('/')) return target.slice(1);
  const parts = fromPart.split('/').slice(0, -1);
  for (const step of target.split('/')) {
    if (step === '..') parts.pop();
    else if (step !== '.') parts.push(step);
  }
  return parts.join('/');
}

function relatedPart(zip: ZipArchive, fromPart: string, typeSuffix: string): string | undefined {
  const xml = readPartText(zip, fromPart === '' ? '_rels/.rels' : relationshipsPath(fromPart));
  const relationship = xml && readRelationships(xml).find((candidate) => candidate.type.endsWith(typeSuffix));
  return relationship ? resolveTarget(fromPart, relationship.target) : undefined;
}

export function relatedPartOfDocument(pkg: DocxPackage, typeSuffix: string): string | undefined {
  return relatedPart(pkg.zip, pkg.documentPath, typeSuffix);
}

export function openDocx(docxBytes: Uint8Array): DocxPackage {
  const zip = readZip(docxBytes);
  const documentPath = relatedPart(zip, '', '/officeDocument') ?? 'word/document.xml';
  const documentXml = readPartText(zip, documentPath);
  if (documentXml === undefined) throw new DocxFormatError('Not a Word document: the main document part is missing.');

  const related = relatedPart(zip, documentPath, '/comments');
  const commentsPath = related ?? resolveTarget(documentPath, 'comments.xml');
  return {
    zip,
    documentPath,
    documentXml,
    commentsPath,
    commentsXml: readPartText(zip, commentsPath),
    commentsRelated: related !== undefined,
  };
}
