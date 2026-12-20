import { openDocx, type DocxPackage } from './package.js';
import { inlineText, scanDocument, type DocumentScan, type RunScan, type RunState, type UnsupportedReason } from './scan.js';
import { sha256Hex } from './sha256.js';
import { attribute, attributes, child, descendants, parseXml, type XmlNode } from './xml.js';

export type { UnsupportedReason } from './scan.js';

export interface DocxInlineRun {
  text: string;
  state: RunState;
  /** The `w:id` of the tracked insertion or deletion around the run. */
  changeId?: string;
  author?: string;
  date?: string;
  bold: boolean;
  italic: boolean;
  underline: boolean;
  strike: boolean;
  verticalAlign?: 'superscript' | 'subscript';
  /** The comments whose range covers the run. */
  commentIds: string[];
}

export interface DocxTrackedChange {
  /** The `w:id` of the element. `acceptDocxChanges` and `rejectDocxChanges` take it. */
  id: string;
  /** `other` is a tracked change that holds no runs: a format, a move, a row, a paragraph end. */
  kind: 'ins' | 'del' | 'other';
  author: string;
  date: string;
  text: string;
}

export interface DocxComment {
  id: string;
  author: string;
  date: string;
  text: string;
}

export interface DocxParagraph {
  /** The place in document order, from 0. A paragraph inside a text box is not listed. */
  index: number;
  /** `w14:paraId`, or `pos-<n>` by document order when the file has none. */
  paraId: string;
  paraIdSource: 'w14' | 'positional';
  /** `[start, end)` of the `<w:p>` element, in UTF-16 code units of the decoded main document part. */
  span: { start: number; end: number };
  /** The text with every tracked change accepted: insertions in, deletions out. A tab is `\t`, a line break `\n`. */
  baseText: string;
  /** SHA-256 of `baseText` as UTF-8, in hex. A proposed change must carry it. */
  baseTextHash: string;
  runs: DocxInlineRun[];
  trackedChanges: DocxTrackedChange[];
  comments: DocxComment[];
  /** Set when the engine refuses to change the paragraph. */
  unsupportedReason?: UnsupportedReason;
}

export function hashDocxText(text: string): string {
  return sha256Hex(new TextEncoder().encode(text));
}

function isOn(xml: string, rPr: XmlNode | undefined, name: string): boolean {
  const toggle = rPr && child(rPr, name);
  if (!toggle) return false;
  const value = attribute(xml, toggle, 'w:val');
  return value === undefined || !['0', 'false', 'off', 'none'].includes(value);
}

export function toInlineRun(xml: string, run: RunScan): DocxInlineRun {
  const align = run.rPr && child(run.rPr, 'w:vertAlign');
  const alignValue = align && attribute(xml, align, 'w:val');
  const tracked = run.revision && run.revision.kind !== 'other' ? run.revision : undefined;
  return {
    text: run.text,
    state: run.state,
    ...(tracked ? { changeId: tracked.id, author: tracked.author, date: tracked.date } : {}),
    bold: isOn(xml, run.rPr, 'w:b'),
    italic: isOn(xml, run.rPr, 'w:i'),
    underline: isOn(xml, run.rPr, 'w:u'),
    strike: isOn(xml, run.rPr, 'w:strike'),
    ...(alignValue === 'superscript' || alignValue === 'subscript' ? { verticalAlign: alignValue } : {}),
    commentIds: [...run.commentIds],
  };
}

export function readComments(commentsXml: string | undefined): Map<string, DocxComment & { node: XmlNode }> {
  const comments = new Map<string, DocxComment & { node: XmlNode }>();
  if (commentsXml === undefined) return comments;
  for (const node of descendants(parseXml(commentsXml))) {
    if (node.name !== 'w:comment') continue;
    const attrs = attributes(commentsXml, node);
    const id = attrs.get('w:id') ?? '';
    const text = node.children
      .filter((candidate) => candidate.name === 'w:p')
      .map((paragraph) => inlineText(commentsXml, paragraph))
      .join('\n');
    comments.set(id, { id, author: attrs.get('w:author') ?? '', date: attrs.get('w:date') ?? '', text, node });
  }
  return comments;
}

export function publicComment(comment: DocxComment): DocxComment {
  return { id: comment.id, author: comment.author, date: comment.date, text: comment.text };
}

export function listParagraphs(pkg: DocxPackage, scan: DocumentScan): DocxParagraph[] {
  const comments = readComments(pkg.commentsXml);
  return scan.paragraphs.map((paragraph) => ({
    index: paragraph.index,
    paraId: paragraph.paraId,
    paraIdSource: paragraph.paraIdSource,
    span: { start: paragraph.node.start, end: paragraph.node.end },
    baseText: paragraph.baseText,
    baseTextHash: hashDocxText(paragraph.baseText),
    runs: paragraph.runs.filter((run) => run.text !== '').map((run) => toInlineRun(scan.xml, run)),
    trackedChanges: [...paragraph.revisions]
      .sort((a, b) => a.node.start - b.node.start)
      .map(({ id, kind, author, date, text }) => ({ id, kind, author, date, text })),
    comments: paragraph.commentIds.flatMap((id) => {
      const comment = comments.get(id);
      return comment ? [publicComment(comment)] : [];
    }),
    ...(paragraph.unsupportedReason ? { unsupportedReason: paragraph.unsupportedReason } : {}),
  }));
}

/**
 * Reads the paragraphs of the main document part of a `.docx`. It reads the
 * source as it is and writes nothing.
 */
export function readDocxParagraphs(docxBytes: Uint8Array): DocxParagraph[] {
  const pkg = openDocx(docxBytes);
  return listParagraphs(pkg, scanDocument(pkg.documentXml));
}
