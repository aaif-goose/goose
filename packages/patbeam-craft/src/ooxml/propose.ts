import { diffWords } from './diff.js';
import { DocxFormatError } from './errors.js';
import {
  encodeXmlPart,
  openDocx,
  readPartText,
  readRelationships,
  relationshipsPath,
  type DocxPackage,
} from './package.js';
import { hashDocxText, readComments } from './paragraphs.js';
import {
  scanDocument,
  W_NAMESPACE_STRICT,
  type DocumentScan,
  type ParagraphScan,
  type RunScan,
  type UnsupportedReason,
} from './scan.js';
import {
  applySplices,
  attribute,
  child,
  descendants,
  escapeXmlAttribute,
  escapeXmlText,
  parseXml,
  type Splice,
} from './xml.js';
import { writeZip } from './zip.js';

export interface DocxChangeOperation {
  /**
   * - `replace`: `newText` takes the place of `targetText`, or of the whole paragraph text when
   *   there is no `targetText`. Only the words that differ become a tracked change.
   * - `insert`: `newText` goes after `targetText` (or before it, with `position: 'before'`). With
   *   no `targetText` it goes at the end of the paragraph (or at the start).
   * - `delete`: `targetText` goes, or the whole paragraph text when there is no `targetText`.
   *
   * `targetText` must occur exactly once in the base text of the paragraph.
   */
  kind: 'replace' | 'insert' | 'delete';
  targetText?: string;
  newText?: string;
  position?: 'before' | 'after';
  /** The reason for the change. It becomes a Word comment on the change. */
  comment?: string;
}

export interface ProposedParagraphChange {
  paraId: string;
  /** The `baseTextHash` that `readDocxParagraphs` gave for the text the change was written against. */
  baseTextHash: string;
  operations: DocxChangeOperation[];
}

export type DocxRefusalCode =
  | 'paragraph-not-found'
  | 'paragraph-ambiguous'
  | 'duplicate-change'
  | 'stale-base'
  | 'unsupported-paragraph'
  | 'invalid-operation'
  | 'target-not-found'
  | 'target-ambiguous'
  | 'no-change'
  | 'overlapping-operations'
  | 'overlaps-tracked-change'
  | 'target-spans-object';

export interface DocxChangeRefusal {
  paraId: string;
  code: DocxRefusalCode;
  message: string;
  operationIndex?: number;
  /** Set with `unsupported-paragraph`. */
  unsupportedReason?: UnsupportedReason;
}

export interface StagedDocxChange {
  paraId: string;
  operationIndex: number;
  /** The `w:id` of each `<w:ins>` and `<w:del>` that the operation wrote. */
  revisionIds: string[];
  commentId?: string;
}

/** All changes are written, or none is: one refusal refuses the whole set. */
export type ProposeDocxChangesResult =
  | { ok: true; docx: Uint8Array; staged: StagedDocxChange[] }
  | { ok: false; refusals: DocxChangeRefusal[] };

const UNSUPPORTED_TEXT: Record<UnsupportedReason, string> = {
  field: 'a Word field',
  'content-control': 'a content control',
  'section-break': 'a section break',
};

// Characters that XML 1.0 cannot hold, and half of a surrogate pair.
const UNWRITABLE =
  /[\u0000-\u0008\u000b\u000c\u000e-\u001f￾￿]|[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;

interface Hunk {
  start: number;
  end: number;
  insert: string;
  operation: StagedDocxChange;
  /** Set on the first hunk of an operation that gives a reason. */
  comment: string | undefined;
  commentId: string | undefined;
  /** The run properties that the inserted run copies. */
  rPr: string;
}

interface RunPlan {
  run: RunScan;
  deletes: Hunk[];
  /** A hunk ends at `pos` of this run: its insertion and the end of its comment go there. */
  finishes: { pos: number; hunk: Hunk }[];
}

interface ParagraphPlan {
  paragraph: ParagraphScan;
  hunks: Hunk[];
  runs: Map<RunScan, RunPlan>;
  /** Insertions that go between elements and not into a run. */
  loose: { at: number; hunk: Hunk }[];
  expectedText: string;
}

class Refusal extends Error {
  constructor(
    readonly code: DocxRefusalCode,
    message: string,
    readonly operationIndex?: number,
    readonly unsupportedReason?: UnsupportedReason,
  ) {
    super(message);
  }
}

function wordDate(nowIso: string): string {
  const time = new Date(nowIso);
  if (Number.isNaN(time.getTime())) throw new TypeError(`"${nowIso}" is not a date.`);
  return time.toISOString().replace(/\.\d{3}Z$/, 'Z');
}

function runContent(text: string): string {
  return text
    .split(/(\t|\n)/)
    .map((part) =>
      part === '\t' ? '<w:tab/>' : part === '\n' ? '<w:br/>' : part ? `<w:t xml:space="preserve">${escapeXmlText(part)}</w:t>` : '',
    )
    .join('');
}

function uniqueRange(text: string, target: string, index: number): [number, number] {
  const first = text.indexOf(target);
  if (first === -1) {
    throw new Refusal('target-not-found', `The paragraph does not contain "${target}".`, index);
  }
  if (text.indexOf(target, first + 1) !== -1) {
    throw new Refusal('target-ambiguous', `"${target}" occurs more than once in the paragraph. Give more of the text around it.`, index);
  }
  return [first, first + target.length];
}

function cleanText(value: string | undefined, what: string, index: number): string | undefined {
  if (value === undefined) return undefined;
  if (typeof value !== 'string' || UNWRITABLE.test(value)) {
    throw new Refusal('invalid-operation', `The ${what} holds a character that a Word file cannot hold.`, index);
  }
  return value.replace(/\r\n?/g, '\n');
}

function resolveOperations(paragraph: ParagraphScan, operations: readonly DocxChangeOperation[]): Hunk[] {
  const text = paragraph.baseText;
  const hunks: Hunk[] = [];
  if (operations.length === 0) throw new Refusal('invalid-operation', 'The change has no operations.');
  operations.forEach((operation, index) => {
    const target = cleanText(operation.targetText, 'target text', index);
    const insert = cleanText(operation.newText, 'new text', index);
    const comment = cleanText(operation.comment, 'comment', index);
    if (target === '') throw new Refusal('invalid-operation', 'The target text is empty.', index);
    const range = target === undefined ? undefined : uniqueRange(text, target, index);
    const staged: StagedDocxChange = { paraId: paragraph.paraId, operationIndex: index, revisionIds: [] };
    const found: Omit<Hunk, 'operation' | 'comment' | 'commentId' | 'rPr'>[] = [];

    if (operation.kind === 'replace') {
      if (insert === undefined) throw new Refusal('invalid-operation', 'A replace operation needs the new text.', index);
      const [start, end] = range ?? [0, text.length];
      for (const hunk of diffWords(text.slice(start, end), insert)) {
        found.push({ start: start + hunk.start, end: start + hunk.end, insert: hunk.insert });
      }
    } else if (operation.kind === 'insert') {
      if (!insert) throw new Refusal('invalid-operation', 'An insert operation needs the new text.', index);
      const before = operation.position === 'before';
      const at = range ? range[before ? 0 : 1] : before ? 0 : text.length;
      found.push({ start: at, end: at, insert });
    } else if (operation.kind === 'delete') {
      if (insert !== undefined) throw new Refusal('invalid-operation', 'A delete operation takes no new text.', index);
      const [start, end] = range ?? [0, text.length];
      if (end > start) found.push({ start, end, insert: '' });
    } else {
      throw new Refusal('invalid-operation', `"${String(operation.kind)}" is not replace, insert or delete.`, index);
    }

    if (found.length === 0) throw new Refusal('no-change', 'The operation changes nothing.', index);
    found.forEach((hunk, position) => {
      hunks.push({ ...hunk, operation: staged, comment: position === 0 ? comment : undefined, commentId: undefined, rPr: '' });
    });
  });

  hunks.sort((a, b) => a.start - b.start || a.end - b.end);
  for (let i = 1; i < hunks.length; i++) {
    if (hunks[i].start < hunks[i - 1].end || hunks[i].start === hunks[i - 1].start) {
      throw new Refusal('overlapping-operations', 'Two operations change the same text.', hunks[i].operation.operationIndex);
    }
  }
  return hunks;
}

function planParagraph(scan: DocumentScan, paragraph: ParagraphScan, hunks: Hunk[]): ParagraphPlan {
  const { xml } = scan;
  const visible = paragraph.runs.filter((run) => run.state !== 'del');
  const textRuns = visible.filter((run) => run.length > 0);
  const plan: ParagraphPlan = { paragraph, hunks, runs: new Map(), loose: [], expectedText: paragraph.baseText };
  const planOf = (run: RunScan): RunPlan => {
    let runPlan = plan.runs.get(run);
    if (!runPlan) {
      runPlan = { run, deletes: [], finishes: [] };
      plan.runs.set(run, runPlan);
    }
    return runPlan;
  };
  const editable = (run: RunScan) => run.state === 'normal' && !run.trackedFormatting;
  const rPrOf = (run: RunScan | undefined) => (run?.rPr && !run.trackedFormatting ? xml.slice(run.rPr.start, run.rPr.end) : '');
  const tracked = (hunk: Hunk) =>
    new Refusal(
      'overlaps-tracked-change',
      'The text is inside a tracked change that is still pending. Accept or reject that change first.',
      hunk.operation.operationIndex,
    );

  for (const hunk of hunks) {
    if (paragraph.objectOffsets.some((offset) => hunk.start < offset && offset < hunk.end)) {
      throw new Refusal(
        'target-spans-object',
        'The text has a picture, a note reference or an equation inside it. Change the text before it and after it in two operations.',
        hunk.operation.operationIndex,
      );
    }

    if (hunk.end > hunk.start) {
      const touched = textRuns.filter((run) => run.offset < hunk.end && run.offset + run.length > hunk.start);
      if (!touched.every(editable)) throw tracked(hunk);
      for (const run of touched) planOf(run).deletes.push(hunk);
      hunk.rPr = rPrOf(touched[0]);
      planOf(touched[touched.length - 1]).finishes.push({ pos: hunk.end, hunk });
      continue;
    }

    const at = hunk.start;
    const inside = textRuns.find((run) => run.offset < at && at < run.offset + run.length);
    const before = [...textRuns].reverse().find((run) => run.offset + run.length === at);
    const anchor = inside ?? before ?? textRuns[0];
    hunk.rPr = rPrOf(anchor);
    if (inside && !editable(inside)) throw tracked(hunk);
    if (!anchor) {
      plan.loose.push({ at: paragraph.pPr ? paragraph.pPr.end : paragraph.node.openEnd, hunk });
    } else if (anchor.state === 'normal') {
      planOf(anchor).finishes.push({ pos: at, hunk });
    } else {
      // The neighbor is another person's pending insertion: the new one goes beside it, not into it.
      const wrapper = anchor.wrapper ?? anchor.node;
      plan.loose.push({ at: anchor === before ? wrapper.end : wrapper.start, hunk });
    }
  }

  let expected = '';
  let at = 0;
  for (const hunk of hunks) {
    expected += paragraph.baseText.slice(at, hunk.start) + hunk.insert;
    at = hunk.end;
  }
  plan.expectedText = expected + paragraph.baseText.slice(at);
  return plan;
}

/** Allocates ids and writes the tracked-change markup of one `proposeDocxChanges` call. */
class RevisionWriter {
  readonly comments: { id: string; text: string }[] = [];
  private readonly attributes: string;

  constructor(
    private nextRevisionId: number,
    private nextCommentId: number,
    author: string,
    date: string,
  ) {
    this.attributes = `w:author="${escapeXmlAttribute(author)}" w:date="${date}"`;
  }

  private open(hunk: Hunk): string {
    if (hunk.comment === undefined || hunk.commentId !== undefined) return '';
    hunk.commentId = String(this.nextCommentId++);
    hunk.operation.commentId = hunk.commentId;
    this.comments.push({ id: hunk.commentId, text: hunk.comment });
    return `<w:commentRangeStart w:id="${hunk.commentId}"/>`;
  }

  private element(name: 'w:ins' | 'w:del', hunk: Hunk, runXml: string): string {
    const start = this.open(hunk);
    const id = String(this.nextRevisionId++);
    hunk.operation.revisionIds.push(id);
    return `${start}<${name} w:id="${id}" ${this.attributes}>${runXml}</${name}>`;
  }

  deletion(hunk: Hunk, runXml: string): string {
    return this.element('w:del', hunk, runXml);
  }

  finish(hunk: Hunk): string {
    let out = hunk.insert ? this.element('w:ins', hunk, `<w:r>${hunk.rPr}${runContent(hunk.insert)}</w:r>`) : '';
    if (hunk.commentId !== undefined) {
      out += `<w:commentRangeEnd w:id="${hunk.commentId}"/><w:r><w:commentReference w:id="${hunk.commentId}"/></w:r>`;
    }
    return out;
  }
}

function rebuildRun(xml: string, plan: RunPlan, writer: RevisionWriter): string {
  const { run, deletes } = plan;
  const pending = [...plan.finishes].sort((a, b) => a.pos - b.pos);
  const source = xml.slice(run.node.start, run.node.end);
  const runEnd = run.offset + run.length;

  if (deletes.length === 0 && pending.every((finish) => finish.pos === run.offset || finish.pos === runEnd)) {
    const at = (pos: number) => pending.filter((finish) => finish.pos === pos).map((finish) => writer.finish(finish.hunk));
    return at(run.offset).join('') + source + (run.length > 0 ? at(runEnd).join('') : '');
  }

  const open = xml.slice(run.node.start, run.node.openEnd);
  const rPr = run.rPr ? xml.slice(run.rPr.start, run.rPr.end) : '';
  let out = '';
  // The run that is being written: a kept part of the old run, or a part that one hunk deletes.
  const current: { segment: { hunk: Hunk | undefined; body: string } | undefined } = { segment: undefined };
  const close = () => {
    const { segment } = current;
    if (segment) {
      const runXml = `${open}${rPr}${segment.body}</w:r>`;
      out += segment.hunk ? writer.deletion(segment.hunk, runXml) : runXml;
    }
    current.segment = undefined;
  };
  const put = (hunk: Hunk | undefined, body: string) => {
    if (!current.segment || current.segment.hunk !== hunk) {
      close();
      current.segment = { hunk, body: '' };
    }
    current.segment.body += body;
  };
  const flush = (pos: number) => {
    while (pending.length > 0 && pending[0].pos <= pos) {
      close();
      out += writer.finish(pending.shift()!.hunk);
    }
  };
  const deletedAt = (pos: number) => deletes.find((hunk) => hunk.start <= pos && pos < hunk.end);

  let pos = run.offset;
  for (const piece of run.pieces) {
    const pieceSource = xml.slice(piece.node.start, piece.node.end);
    const pieceEnd = pos + piece.text.length;
    if (piece.kind === 'marker') {
      // A cached page break has no meaning of its own. It stays with the text it follows, or goes.
      if (current.segment) current.segment.body += pieceSource;
      continue;
    }
    if (piece.text.length === 0) {
      flush(pos);
      put(undefined, pieceSource);
      continue;
    }
    if (piece.kind === 'char') {
      flush(pos);
      put(deletedAt(pos), pieceSource);
      pos = pieceEnd;
      continue;
    }
    const cuts = new Set<number>([pieceEnd]);
    for (const hunk of deletes) cuts.add(hunk.start).add(hunk.end);
    for (const finish of pending) cuts.add(finish.pos);
    const ends = [...cuts].filter((cut) => cut > pos && cut <= pieceEnd).sort((a, b) => a - b);
    let from = pos;
    for (const to of ends) {
      flush(from);
      const hunk = deletedAt(from);
      const text = escapeXmlText(piece.text.slice(from - pos, to - pos));
      if (hunk) put(hunk, `<w:delText xml:space="preserve">${text}</w:delText>`);
      else put(undefined, from === pos && to === pieceEnd ? pieceSource : `<w:t xml:space="preserve">${text}</w:t>`);
      from = to;
    }
    pos = pieceEnd;
  }
  flush(pos);
  close();
  return out;
}

function paragraphSplices(xml: string, plan: ParagraphPlan, writer: RevisionWriter): Splice[] {
  const { node } = plan.paragraph;
  const work: { at: number; splice: () => Splice }[] = [];
  for (const runPlan of plan.runs.values()) {
    const { start, end } = runPlan.run.node;
    work.push({ at: start, splice: () => ({ start, end, text: rebuildRun(xml, runPlan, writer) }) });
  }
  for (const { at, hunk } of plan.loose) {
    work.push({
      at,
      splice: () => {
        const text = writer.finish(hunk);
        // `<w:p/>` has no content to put the insertion into: it becomes `<w:p>…</w:p>`.
        return node.openEnd === node.end
          ? { start: node.start, end: node.end, text: `${xml.slice(node.start, node.end - 2).trimEnd()}>${text}</w:p>` }
          : { start: at, end: at, text };
      },
    });
  }
  // Document order, so that the ids rise through the paragraph and a comment opens before it closes.
  return work.sort((a, b) => a.at - b.at).map((item) => item.splice());
}

/** The paragraph text before this call, read back from the new markup: this call's insertions out, its deletions in. */
function textBefore(paragraph: ParagraphScan, written: ReadonlySet<string>): string {
  return paragraph.runs
    .filter((run) => {
      const own = run.revision !== undefined && run.revision.kind !== 'other' && written.has(run.revision.id);
      return own ? run.state === 'del' : run.state !== 'del';
    })
    .map((run) => run.text)
    .join('');
}

function withNewComments(
  pkg: DocxPackage,
  scan: DocumentScan,
  writer: RevisionWriter,
  author: string,
  date: string,
): Map<string, Uint8Array> {
  const changed = new Map<string, Uint8Array>();
  if (writer.comments.length === 0) return changed;
  const initials = author
    .split(/\s+/)
    .map((word) => word[0] ?? '')
    .join('')
    .slice(0, 3)
    .toUpperCase();
  const comments = writer.comments
    .map(({ id, text }) => {
      const paragraphs = text.split('\n').map((line) => `<w:p><w:r>${runContent(line)}</w:r></w:p>`);
      return `<w:comment w:id="${id}" w:author="${escapeXmlAttribute(author)}" w:date="${date}" w:initials="${escapeXmlAttribute(initials)}">${paragraphs.join('')}</w:comment>`;
    })
    .join('');

  if (pkg.commentsXml === undefined) {
    const part = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<w:comments xmlns:w="${scan.namespace}">${comments}</w:comments>`;
    changed.set(pkg.commentsPath, encodeXmlPart(part));
  } else {
    const root = child(parseXml(pkg.commentsXml), 'w:comments');
    if (!root) throw new DocxFormatError('The comments part has no <w:comments> element.');
    const splice: Splice =
      root.openEnd === root.end
        ? { start: root.end - 2, end: root.end, text: `>${comments}</w:comments>` }
        : { start: root.closeStart, end: root.closeStart, text: comments };
    changed.set(pkg.commentsPath, encodeXmlPart(applySplices(pkg.commentsXml, [splice])));
  }
  if (pkg.commentsRelated) return changed;

  const strict = scan.namespace === W_NAMESPACE_STRICT;
  const relationshipType = strict
    ? 'http://purl.oclc.org/ooxml/officeDocument/relationships/comments'
    : 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments';
  const relsPath = relationshipsPath(pkg.documentPath);
  const relsXml = readPartText(pkg.zip, relsPath);
  const taken = relsXml ? readRelationships(relsXml).map((relationship) => relationship.id) : [];
  let number = taken.length + 1;
  while (taken.includes(`rId${number}`)) number++;
  const target = pkg.commentsPath.slice(pkg.documentPath.lastIndexOf('/') + 1);
  const relationship = `<Relationship Id="rId${number}" Type="${relationshipType}" Target="${escapeXmlAttribute(target)}"/>`;
  changed.set(
    relsPath,
    encodeXmlPart(
      relsXml
        ? insertBeforeRootEnd(relsXml, 'Relationships', relationship)
        : `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">${relationship}</Relationships>`,
    ),
  );

  const typesXml = readPartText(pkg.zip, '[Content_Types].xml');
  if (typesXml === undefined) throw new DocxFormatError('Not a Word document: [Content_Types].xml is missing.');
  const partName = `/${pkg.commentsPath}`;
  const declared = [...descendants(parseXml(typesXml))].some(
    (node) => attribute(typesXml, node, 'PartName')?.toLowerCase() === partName.toLowerCase(),
  );
  if (!declared) {
    const override = `<Override PartName="${escapeXmlAttribute(partName)}" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/>`;
    changed.set('[Content_Types].xml', encodeXmlPart(insertBeforeRootEnd(typesXml, 'Types', override)));
  }
  return changed;
}

function insertBeforeRootEnd(xml: string, rootName: string, text: string): string {
  const root = child(parseXml(xml), rootName);
  if (!root || root.openEnd === root.end) throw new DocxFormatError(`A package part has no <${rootName}> element with content.`);
  return applySplices(xml, [{ start: root.closeStart, end: root.closeStart, text }]);
}

function highestId(xml: string, pattern: RegExp): number {
  let highest = -1;
  for (const match of xml.matchAll(pattern)) highest = Math.max(highest, Number(match[1]));
  return highest;
}

/**
 * Stages changes in a `.docx` as Word tracked changes by `author`.
 *
 * It rewrites only the runs that a change touches, inside the paragraphs that
 * the changes name. Every other character of the main document part, and every
 * other part of the file, keeps its bytes. A reason adds a comment, and then
 * the comments part changes too (with its relationship and content type, when
 * the file had no comments part).
 *
 * A change is refused, and nothing is written, when the paragraph text is not
 * the text the change was written against (`stale-base`), or when the
 * paragraph holds a field, a content control or a section break.
 */
export function proposeDocxChanges(
  docxBytes: Uint8Array,
  changes: readonly ProposedParagraphChange[],
  author: string,
  nowIso: string = new Date().toISOString(),
): ProposeDocxChangesResult {
  if (typeof author !== 'string' || author.trim() === '' || UNWRITABLE.test(author)) {
    throw new TypeError('A tracked change needs an author.');
  }
  const date = wordDate(nowIso);
  const pkg = openDocx(docxBytes);
  const scan = scanDocument(pkg.documentXml);

  const plans: ParagraphPlan[] = [];
  const refusals: DocxChangeRefusal[] = [];
  const named = new Set<string>();
  for (const change of changes) {
    try {
      const matches = scan.paragraphs.filter((paragraph) => paragraph.paraId === change.paraId);
      if (matches.length === 0) throw new Refusal('paragraph-not-found', `The document has no paragraph "${change.paraId}".`);
      if (matches.length > 1) {
        throw new Refusal('paragraph-ambiguous', `The document has ${matches.length} paragraphs with the id "${change.paraId}".`);
      }
      if (named.has(change.paraId)) {
        throw new Refusal('duplicate-change', 'Two changes name this paragraph. Put their operations into one change.');
      }
      named.add(change.paraId);
      const [paragraph] = matches;
      if (hashDocxText(paragraph.baseText) !== change.baseTextHash) {
        throw new Refusal('stale-base', 'The paragraph text changed after the change was written. Read the paragraph again.');
      }
      if (paragraph.unsupportedReason) {
        throw new Refusal(
          'unsupported-paragraph',
          `The paragraph holds ${UNSUPPORTED_TEXT[paragraph.unsupportedReason]}. Change it in Word.`,
          undefined,
          paragraph.unsupportedReason,
        );
      }
      plans.push(planParagraph(scan, paragraph, resolveOperations(paragraph, change.operations)));
    } catch (error) {
      if (!(error instanceof Refusal)) throw error;
      refusals.push({
        paraId: change.paraId,
        code: error.code,
        message: error.message,
        ...(error.operationIndex === undefined ? {} : { operationIndex: error.operationIndex }),
        ...(error.unsupportedReason ? { unsupportedReason: error.unsupportedReason } : {}),
      });
    }
  }
  if (refusals.length > 0) return { ok: false, refusals };
  if (plans.length === 0) return { ok: true, docx: docxBytes, staged: [] };

  const comments = readComments(pkg.commentsXml);
  const highestComment = Math.max(
    highestId(pkg.documentXml, /<w:comment(?:RangeStart|RangeEnd|Reference)\b[^>]*?\bw:id=["'](\d+)["']/g),
    ...[...comments.keys()].map(Number).filter(Number.isFinite),
  );
  const writer = new RevisionWriter(
    highestId(pkg.documentXml, /\bw:id=["'](\d+)["']/g) + 1,
    highestComment + 1,
    author,
    date,
  );
  plans.sort((a, b) => a.paragraph.index - b.paragraph.index);
  const documentXml = applySplices(
    pkg.documentXml,
    plans.flatMap((plan) => paragraphSplices(pkg.documentXml, plan, writer)),
  );

  // The engine reads its own output back before it gives it out: a wrong redline must never reach a file.
  const written = new Set(plans.flatMap((plan) => plan.hunks.flatMap((hunk) => hunk.operation.revisionIds)));
  const after = scanDocument(documentXml);
  for (const plan of plans) {
    const paragraph = after.paragraphs[plan.paragraph.index];
    if (paragraph?.baseText !== plan.expectedText || textBefore(paragraph, written) !== plan.paragraph.baseText) {
      throw new Error(`The staged change of paragraph "${plan.paragraph.paraId}" does not read back as it was planned.`);
    }
  }

  const changed = withNewComments(pkg, scan, writer, author, date);
  changed.set(pkg.documentPath, encodeXmlPart(documentXml));
  const staged = [...new Set(plans.flatMap((plan) => plan.hunks.map((hunk) => hunk.operation)))];
  return { ok: true, docx: writeZip(pkg.zip, changed), staged };
}
