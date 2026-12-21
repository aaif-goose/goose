import { encodeXmlPart, openDocx, readPartText, relatedPartOfDocument, type DocxPackage } from './package.js';
import {
  publicComment,
  readComments,
  toInlineRun,
  type DocxComment,
  type DocxInlineRun,
  type UnsupportedReason,
} from './paragraphs.js';
import { scanDocument, type BlockScan, type DocumentScan, type ParagraphScan, type RevisionScan } from './scan.js';
import { applySplices, attribute, child, descendants, elements, parseXml, type Splice, type XmlNode } from './xml.js';
import { writeZip } from './zip.js';

export interface PendingDocxChange {
  /** The `w:id` of the tracked-change element. */
  id: string;
  /** `other` is a tracked change that holds no runs (a format, a move, a row, a paragraph end). Word resolves it. */
  kind: 'ins' | 'del' | 'other';
  /** The element name, for example `w:ins` or `w:rPrChange`. */
  element: string;
  author: string;
  date: string;
  paraId?: string;
  text: string;
}

export type DocxReviewRefusalCode = 'unknown-change' | 'unsupported-change';

export interface DocxReviewRefusal {
  changeId: string;
  code: DocxReviewRefusalCode;
  message: string;
}

/** All named changes are resolved, or none is. */
export type ReviewDocxChangesResult =
  | { ok: true; docx: Uint8Array; resolved: string[]; remaining: PendingDocxChange[] }
  | { ok: false; refusals: DocxReviewRefusal[] };

export interface ReviewDocxChangesOptions {
  /**
   * Also remove a comment whose range holds only the resolved changes and whose
   * author wrote them: the reason that `proposeDocxChanges` attached. A comment
   * on any other text always stays. Default: false, as in Word.
   */
  removeAttachedComments?: boolean;
}

export interface RedlineList {
  numId: string;
  level: number;
  /** The number as Word shows it, for example `3.` or `(b)`. Absent when the format is not one the engine knows. */
  label?: string;
}

export type RedlineBlock =
  | {
      kind: 'paragraph';
      paraId: string;
      styleId?: string;
      list?: RedlineList;
      runs: DocxInlineRun[];
      unsupportedReason?: UnsupportedReason;
    }
  | { kind: 'table'; rows: RedlineTableRow[] };

export interface RedlineTableRow {
  cells: RedlineTableCell[];
}

export interface RedlineTableCell {
  colSpan: number;
  blocks: RedlineBlock[];
}

/** One change as a reader sees it: the deletions and insertions of one author that touch each other. */
export interface RedlineChange {
  /** The first of `revisionIds`. */
  id: string;
  /** Pass these to `acceptDocxChanges` or `rejectDocxChanges`. */
  revisionIds: string[];
  kind: 'insert' | 'delete' | 'replace';
  author: string;
  date: string;
  paraId: string;
  deletedText: string;
  insertedText: string;
  commentIds: string[];
}

export interface RedlineModel {
  blocks: RedlineBlock[];
  changes: RedlineChange[];
  comments: DocxComment[];
}

const TRACKED_WRAPPERS = new Set(['w:ins', 'w:del', 'w:moveFrom', 'w:moveTo']);

/** Removing one of these with a change would leave its other half or its comment without a place. */
const PAIRED_MARKERS = new Set([
  'w:bookmarkStart',
  'w:bookmarkEnd',
  'w:commentRangeStart',
  'w:commentRangeEnd',
  'w:commentReference',
]);

const RESTORED_NAMES: Record<string, string> = { 'w:delText': 'w:t', 'w:delInstrText': 'w:instrText' };

function toPending(revision: RevisionScan): PendingDocxChange {
  return {
    id: revision.id,
    kind: revision.kind,
    element: revision.element,
    author: revision.author,
    date: revision.date,
    ...(revision.paragraph ? { paraId: revision.paragraph.paraId } : {}),
    text: revision.text,
  };
}

function resolveChanges(
  docxBytes: Uint8Array,
  changeIds: readonly string[] | 'all',
  mode: 'accept' | 'reject',
  options: ReviewDocxChangesOptions,
): ReviewDocxChangesResult {
  const pkg = openDocx(docxBytes);
  const scan = scanDocument(pkg.documentXml);
  const xml = pkg.documentXml;
  const refusals: DocxReviewRefusal[] = [];
  const stays = (revision: RevisionScan) => (revision.kind === 'ins') === (mode === 'accept');

  const targets = new Set<RevisionScan>();
  if (changeIds === 'all') {
    for (const revision of scan.revisions) if (revision.kind !== 'other') targets.add(revision);
  } else {
    for (const changeId of new Set(changeIds)) {
      const matches = scan.revisions.filter((revision) => revision.id === changeId);
      if (matches.length === 0) {
        refusals.push({ changeId, code: 'unknown-change', message: `The document has no tracked change "${changeId}".` });
      } else if (matches.some((revision) => revision.kind === 'other')) {
        refusals.push({
          changeId,
          code: 'unsupported-change',
          message: 'This tracked change is not an insertion or a deletion of text. Accept or reject it in Word.',
        });
      } else {
        for (const revision of matches) targets.add(revision);
      }
    }
  }
  for (const revision of targets) {
    if (!stays(revision) && [...descendants(revision.node)].some((node) => PAIRED_MARKERS.has(node.name))) {
      refusals.push({
        changeId: revision.id,
        code: 'unsupported-change',
        message: 'The text of this tracked change holds a bookmark or a comment. Accept or reject it in Word.',
      });
    }
  }
  if (refusals.length > 0) return { ok: false, refusals };
  if (targets.size === 0) return { ok: true, docx: docxBytes, resolved: [], remaining: scan.revisions.map(toPending) };

  const removed = new Set<XmlNode>();
  const partial: { owner: XmlNode; splice: Splice }[] = [];
  for (const revision of targets) {
    const { node } = revision;
    if (!stays(revision) || node.openEnd === node.end) {
      removed.add(node);
      continue;
    }
    partial.push({ owner: node, splice: { start: node.start, end: node.openEnd, text: '' } });
    partial.push({ owner: node, splice: { start: node.closeStart, end: node.end, text: '' } });
    if (revision.kind !== 'del') continue;
    for (const inner of descendants(node)) {
      const restored = RESTORED_NAMES[inner.name];
      if (!restored) continue;
      const rename = (at: number) => ({ owner: inner, splice: { start: at, end: at + inner.name.length, text: restored } });
      partial.push(rename(inner.start + 1));
      if (inner.closeStart !== inner.end) partial.push(rename(inner.closeStart + 2));
    }
  }

  const commentSplices: Splice[] = [];
  if (options.removeAttachedComments) {
    const comments = readComments(pkg.commentsXml);
    for (const range of scan.commentRanges.values()) {
      const comment = comments.get(range.id);
      const attached =
        comment !== undefined &&
        range.start !== undefined &&
        range.end !== undefined &&
        range.startParagraph === range.endParagraph &&
        !range.coversPlainText &&
        range.revisions.size > 0 &&
        [...range.revisions].every((revision) => targets.has(revision) && revision.author === comment.author);
      if (!attached || !range.start || !range.end) continue;
      removed.add(range.start).add(range.end);
      if (range.reference) {
        const { run, piece } = range.reference;
        const alone = run.pieces.every((other) => other === piece || other.kind === 'marker');
        removed.add(alone ? run.node : piece.node);
      }
      commentSplices.push({ start: comment.node.start, end: comment.node.end, text: '' });
    }
  }

  // A tracked wrapper that loses all its content goes too: no empty <w:ins> or <w:del> stays behind.
  const unwrapped = new Set(partial.map((item) => item.owner));
  for (let grew = true; grew; ) {
    grew = false;
    for (const node of removed) {
      const parent = node.parent;
      if (!parent || !TRACKED_WRAPPERS.has(parent.name) || removed.has(parent) || unwrapped.has(parent)) continue;
      if (elements(parent).every((sibling) => removed.has(sibling))) {
        removed.add(parent);
        grew = true;
      }
    }
  }

  const insideRemoved = (node: XmlNode | undefined): boolean =>
    node !== undefined && (removed.has(node) || insideRemoved(node.parent));
  const splices = [
    ...partial.filter((item) => !insideRemoved(item.owner)).map((item) => item.splice),
    ...[...removed].filter((node) => !insideRemoved(node.parent)).map((node) => ({ start: node.start, end: node.end, text: '' })),
  ];
  const documentXml = applySplices(xml, splices);

  // The engine reads its own output back: it must be well formed, and each resolved change must be gone.
  const after = scanDocument(documentXml);
  const resolved = [...new Set([...targets].map((revision) => revision.id))];
  const left = after.revisions.filter((revision) => revision.kind !== 'other' && resolved.includes(revision.id));
  if (left.length > 0) throw new Error(`The tracked change "${left[0].id}" is still in the document after the ${mode}.`);

  const changed = new Map<string, Uint8Array>([[pkg.documentPath, encodeXmlPart(documentXml)]]);
  if (commentSplices.length > 0 && pkg.commentsXml !== undefined) {
    changed.set(pkg.commentsPath, encodeXmlPart(applySplices(pkg.commentsXml, commentSplices)));
  }
  return { ok: true, docx: writeZip(pkg.zip, changed), resolved, remaining: after.revisions.map(toPending) };
}

/**
 * Accepts tracked insertions and deletions, by the `w:id` of each (or `'all'`).
 * An accepted insertion loses its `<w:ins>` and keeps its runs as they are. An
 * accepted deletion goes with its runs. Nothing else in the file changes.
 */
export function acceptDocxChanges(
  docxBytes: Uint8Array,
  changeIds: readonly string[] | 'all',
  options: ReviewDocxChangesOptions = {},
): ReviewDocxChangesResult {
  return resolveChanges(docxBytes, changeIds, 'accept', options);
}

/**
 * Rejects tracked insertions and deletions, by the `w:id` of each (or `'all'`).
 * A rejected insertion goes with its runs. A rejected deletion loses its
 * `<w:del>`, and its `<w:delText>` becomes `<w:t>` again.
 */
export function rejectDocxChanges(
  docxBytes: Uint8Array,
  changeIds: readonly string[] | 'all',
  options: ReviewDocxChangesOptions = {},
): ReviewDocxChangesResult {
  return resolveChanges(docxBytes, changeIds, 'reject', options);
}

/**
 * The tracked changes of one author that are still pending, read from the file
 * bytes. This is the source of truth for the staged-change gate: it does not
 * depend on what a pane shows. It reads the main document part.
 */
export function pendingChangesByAuthor(docxBytes: Uint8Array, author: string): PendingDocxChange[] {
  const pkg = openDocx(docxBytes);
  return scanDocument(pkg.documentXml)
    .revisions.filter((revision) => revision.author === author)
    .map(toPending);
}

interface ListLevel {
  start: number;
  format: string;
  text: string;
}

const ROMAN: [number, string][] = [
  [1000, 'm'], [900, 'cm'], [500, 'd'], [400, 'cd'], [100, 'c'], [90, 'xc'],
  [50, 'l'], [40, 'xl'], [10, 'x'], [9, 'ix'], [5, 'v'], [4, 'iv'], [1, 'i'],
];

function formatNumber(value: number, format: string): string | undefined {
  if (format === 'decimal') return String(value);
  if (format === 'none') return '';
  if (value < 1) return undefined;
  const lower = format.startsWith('lower');
  if (format === 'lowerLetter' || format === 'upperLetter') {
    const letter = String.fromCharCode(97 + ((value - 1) % 26)).repeat(Math.floor((value - 1) / 26) + 1);
    return lower ? letter : letter.toUpperCase();
  }
  if (format === 'lowerRoman' || format === 'upperRoman') {
    let rest = value;
    let roman = '';
    for (const [amount, digits] of ROMAN) {
      while (rest >= amount) {
        roman += digits;
        rest -= amount;
      }
    }
    return lower ? roman : roman.toUpperCase();
  }
  return undefined;
}

/** Counts list paragraphs in document order and gives each the number that Word shows. */
class ListNumbers {
  private readonly abstractOf = new Map<string, string>();
  private readonly levels = new Map<string, Map<number, ListLevel>>();
  private readonly overrides = new Map<string, Map<number, number>>();
  private readonly counters = new Map<string, Map<number, number>>();
  private readonly started = new Set<string>();

  constructor(numberingXml: string | undefined) {
    if (numberingXml === undefined) return;
    const value = (node: XmlNode | undefined) => (node ? attribute(numberingXml, node, 'w:val') : undefined);
    for (const node of descendants(parseXml(numberingXml))) {
      if (node.name === 'w:abstractNum') {
        const levels = new Map<number, ListLevel>();
        for (const level of node.children.filter((candidate) => candidate.name === 'w:lvl')) {
          levels.set(Number(attribute(numberingXml, level, 'w:ilvl')), {
            start: Number(value(child(level, 'w:start')) ?? 1),
            format: value(child(level, 'w:numFmt')) ?? 'decimal',
            text: value(child(level, 'w:lvlText')) ?? '',
          });
        }
        this.levels.set(attribute(numberingXml, node, 'w:abstractNumId') ?? '', levels);
      } else if (node.name === 'w:num') {
        const numId = attribute(numberingXml, node, 'w:numId') ?? '';
        this.abstractOf.set(numId, value(child(node, 'w:abstractNumId')) ?? '');
        const starts = new Map<number, number>();
        for (const override of node.children.filter((candidate) => candidate.name === 'w:lvlOverride')) {
          const start = value(child(override, 'w:startOverride'));
          if (start !== undefined) starts.set(Number(attribute(numberingXml, override, 'w:ilvl')), Number(start));
        }
        this.overrides.set(numId, starts);
      }
    }
  }

  next(numId: string, level: number): string | undefined {
    const abstractId = this.abstractOf.get(numId);
    const levels = abstractId === undefined ? undefined : this.levels.get(abstractId);
    const definition = levels?.get(level);
    if (abstractId === undefined || !levels || !definition) return undefined;

    let counters = this.counters.get(abstractId);
    if (!counters) this.counters.set(abstractId, (counters = new Map()));
    if (!this.started.has(numId)) {
      this.started.add(numId);
      for (const [overridden, start] of this.overrides.get(numId) ?? []) counters.set(overridden, start - 1);
    }
    counters.set(level, (counters.get(level) ?? definition.start - 1) + 1);
    for (const deeper of [...counters.keys()]) if (deeper > level) counters.delete(deeper);
    if (definition.format === 'bullet') return '•';

    let known = true;
    const label = definition.text.replace(/%(\d)/g, (_whole, digit: string) => {
      const at = Number(digit) - 1;
      const shown = levels.get(at);
      const formatted = shown && formatNumber(counters.get(at) ?? shown.start, shown.format);
      if (formatted === undefined) known = false;
      return formatted ?? '';
    });
    return known ? label : undefined;
  }
}

function redlineChanges(paragraph: ParagraphScan): RedlineChange[] {
  const changes: RedlineChange[] = [];
  const shown = new Set<RevisionScan>();
  let open: RedlineChange | undefined;
  const start = (revision: RevisionScan): RedlineChange => {
    const change: RedlineChange = {
      id: revision.id,
      revisionIds: [],
      kind: revision.kind === 'del' ? 'delete' : 'insert',
      author: revision.author,
      date: revision.date,
      paraId: paragraph.paraId,
      deletedText: '',
      insertedText: '',
      commentIds: [],
    };
    changes.push(change);
    return change;
  };
  const add = (change: RedlineChange, revision: RevisionScan) => {
    shown.add(revision);
    if (!change.revisionIds.includes(revision.id)) change.revisionIds.push(revision.id);
  };

  for (const run of paragraph.runs) {
    const revision = run.revision && run.revision.kind !== 'other' ? run.revision : undefined;
    if (!revision) {
      // Text that is not tracked ends the change before it. A run with no text does not.
      if (run.text !== '') open = undefined;
      continue;
    }
    if (!open || open.author !== revision.author || open.date !== revision.date) open = start(revision);
    add(open, revision);
    if (run.state === 'del') open.deletedText += run.text;
    else open.insertedText += run.text;
    for (const id of run.commentIds) if (!open.commentIds.includes(id)) open.commentIds.push(id);
  }
  // A tracked change with no text is still pending, so the pane must be able to resolve it.
  for (const revision of paragraph.revisions) {
    if (revision.kind !== 'other' && !shown.has(revision)) add(start(revision), revision);
  }
  for (const change of changes) {
    if (change.deletedText && change.insertedText) change.kind = 'replace';
    else if (change.deletedText) change.kind = 'delete';
    else if (change.insertedText) change.kind = 'insert';
  }
  return changes;
}

function redlineBlocks(scan: DocumentScan, blocks: BlockScan[], lists: ListNumbers, changes: RedlineChange[]): RedlineBlock[] {
  const { xml } = scan;
  const value = (node: XmlNode | undefined) => (node ? attribute(xml, node, 'w:val') : undefined);
  return blocks.map((block): RedlineBlock => {
    if (block.kind === 'table') {
      return {
        kind: 'table',
        rows: block.rows.map((row) => ({
          cells: row.cells.map((cell) => {
            const properties = child(cell.node, 'w:tcPr');
            return {
              colSpan: Number(value(properties && child(properties, 'w:gridSpan')) ?? 1),
              blocks: redlineBlocks(scan, cell.blocks, lists, changes),
            };
          }),
        })),
      };
    }
    const { paragraph } = block;
    const numbering = paragraph.pPr && child(paragraph.pPr, 'w:numPr');
    const numId = value(numbering && child(numbering, 'w:numId'));
    const level = Number(value(numbering && child(numbering, 'w:ilvl')) ?? 0);
    const styleId = value(paragraph.pPr && child(paragraph.pPr, 'w:pStyle'));
    let list: RedlineList | undefined;
    if (numId !== undefined && numId !== '0') {
      const label = lists.next(numId, level);
      list = { numId, level, ...(label === undefined ? {} : { label }) };
    }
    changes.push(...redlineChanges(paragraph));
    return {
      kind: 'paragraph',
      paraId: paragraph.paraId,
      ...(styleId === undefined ? {} : { styleId }),
      ...(list ? { list } : {}),
      runs: paragraph.runs.filter((run) => run.text !== '').map((run) => toInlineRun(xml, run)),
      ...(paragraph.unsupportedReason ? { unsupportedReason: paragraph.unsupportedReason } : {}),
    };
  });
}

function numberingXml(pkg: DocxPackage): string | undefined {
  const path = relatedPartOfDocument(pkg, '/numbering');
  return path === undefined ? undefined : readPartText(pkg.zip, path);
}

/**
 * The document as the review pane shows it: paragraphs, list numbers and plain
 * tables, with each run marked as normal, inserted or deleted, and the changes
 * and comments to act on. It is not a page layout.
 */
export function buildRedlineModel(docxBytes: Uint8Array): RedlineModel {
  const pkg = openDocx(docxBytes);
  const scan = scanDocument(pkg.documentXml);
  const changes: RedlineChange[] = [];
  const blocks = redlineBlocks(scan, scan.blocks, new ListNumbers(numberingXml(pkg)), changes);
  return { blocks, changes, comments: [...readComments(pkg.commentsXml).values()].map(publicComment) };
}
