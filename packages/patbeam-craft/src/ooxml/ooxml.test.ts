import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { strToU8, unzipSync, zipSync } from 'fflate';
import { describe, expect, it } from 'vitest';

import {
  acceptDocxChanges,
  buildRedlineModel,
  hashDocxText,
  pendingChangesByAuthor,
  proposeDocxChanges,
  readDocxParagraphs,
  readZip,
  rejectDocxChanges,
  writeZip,
  type DocxChangeOperation,
  type DocxParagraph,
  type ProposedParagraphChange,
  type ProposeDocxChangesResult,
  type RedlineBlock,
} from '../index.js';
import { sha256Hex } from './sha256.js';

const AGENT = 'Claude';
const ATTORNEY = 'Mara Keller';
const NOW = '2026-12-20T10:00:00.000Z';
const DOCUMENT = 'word/document.xml';
const COMMENTS = 'word/comments.xml';
const RELS = 'word/_rels/document.xml.rels';
const TYPES = '[Content_Types].xml';

const CLAIM_1 = '0A000002';
const CLAIM_2 = '0A000003';
const CLAIM_WITH_SYMBOL = '0A000008';
const CLAIM_WITH_ATTORNEY_CHANGES = '0A000009';

function fixture(name: string): Uint8Array {
  return new Uint8Array(readFileSync(new URL(`../../fixtures/${name}`, import.meta.url)));
}

/** `claims.docx` has no comments part. `claims-with-comments.docx` has one, and its zip uses data descriptors. */
const FIXTURES = ['claims.docx', 'claims-with-comments.docx'].map((name) => ({ name, docx: fixture(name) }));
const [PLAIN, COMMENTED] = FIXTURES;

// ---------------------------------------------------------------------------------------------
// Readers of the test's own. They share no code with the engine: fflate opens the zip, and
// regular expressions over the raw bytes find paragraphs and text.
// ---------------------------------------------------------------------------------------------

function part(docx: Uint8Array, name: string): string | undefined {
  const bytes = unzipSync(docx)[name];
  // latin1 maps each byte to one character, so equal strings are equal bytes.
  return bytes ? Buffer.from(bytes).toString('latin1') : undefined;
}

const PARAGRAPH = /<w:p(?=[ >/])[^>]*?(?:\/>|>.*?<\/w:p>)/gs;

function splitParagraphs(xml: string): { paragraphs: { id: string | undefined; xml: string }[]; gaps: string[] } {
  const paragraphs: { id: string | undefined; xml: string }[] = [];
  const gaps: string[] = [];
  let at = 0;
  for (const match of xml.matchAll(PARAGRAPH)) {
    gaps.push(xml.slice(at, match.index));
    const openTag = match[0].slice(0, match[0].indexOf('>') + 1);
    paragraphs.push({ id: /w14:paraId="([^"]+)"/.exec(openTag)?.[1], xml: match[0] });
    at = match.index + match[0].length;
  }
  gaps.push(xml.slice(at));
  return { paragraphs, gaps };
}

function paragraphIndex(paragraphs: { id: string | undefined }[], paraId: string): number {
  const positional = /^pos-(\d+)$/.exec(paraId);
  return positional ? Number(positional[1]) - 1 : paragraphs.findIndex((paragraph) => paragraph.id === paraId);
}

/** The text of a paragraph with every tracked change accepted, read with regular expressions. */
function acceptedText(paragraphXml: string): string {
  const visible = paragraphXml.replace(/<w:del\b.*?<\/w:del>/gs, '');
  let text = '';
  for (const match of visible.matchAll(/<w:t(?:\s[^>]*)?>([^<]*)<\/w:t>|<w:tab\/>|<w:br\/>/g)) {
    if (match[0] === '<w:tab/>') text += '\t';
    else if (match[0] === '<w:br/>') text += '\n';
    else text += match[1];
  }
  const decoded = text
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');
  return Buffer.from(decoded, 'latin1').toString('utf8');
}

function acceptedTexts(docx: Uint8Array): string[] {
  return splitParagraphs(part(docx, DOCUMENT) ?? '').paragraphs.map((paragraph) => acceptedText(paragraph.xml));
}

function count(text: string | undefined, pattern: RegExp): number {
  return text?.match(pattern)?.length ?? 0;
}

const EMPTY_RUN = /<w:r(?:\s[^>]*)?>(?:<w:rPr>(?:(?!<\/w:rPr>).)*<\/w:rPr>|<w:rPr\/>)?<\/w:r>|<w:r(?:\s[^>]*)?\/>/gs;

// ---------------------------------------------------------------------------------------------
// The invariant checks. Each returns the list of what it found wrong, so that a calibration can
// show that a wrong engine makes the list non-empty.
// ---------------------------------------------------------------------------------------------

/**
 * Outside the touched paragraphs nothing changed: each other zip entry has the same content, the
 * same compressed bytes and the same local record, and each other paragraph and all the markup
 * between paragraphs has the same bytes.
 */
function byteIdentityViolations(
  before: Uint8Array,
  after: Uint8Array,
  touchedParaIds: string[],
  mayChange: string[] = [],
): string[] {
  const violations: string[] = [];
  const contentBefore = unzipSync(before);
  const contentAfter = unzipSync(after);
  const rawBefore = new Map(readZip(before).entries.map((entry) => [entry.name, entry]));
  const rawAfter = new Map(readZip(after).entries.map((entry) => [entry.name, entry]));

  for (const name of Object.keys(contentBefore)) {
    if (name === DOCUMENT || mayChange.includes(name)) continue;
    const entryBefore = rawBefore.get(name);
    const entryAfter = rawAfter.get(name);
    if (!(name in contentAfter) || !entryBefore || !entryAfter) {
      violations.push(`${name}: the entry is gone`);
      continue;
    }
    if (!Buffer.from(contentBefore[name]).equals(Buffer.from(contentAfter[name]))) violations.push(`${name}: the content changed`);
    if (!Buffer.from(entryBefore.payload).equals(Buffer.from(entryAfter.payload))) violations.push(`${name}: the compressed bytes changed`);
    if (!Buffer.from(entryBefore.localRecord).equals(Buffer.from(entryAfter.localRecord))) violations.push(`${name}: the local record changed`);
  }
  for (const name of Object.keys(contentAfter)) {
    if (!(name in contentBefore) && !mayChange.includes(name)) violations.push(`${name}: the entry is new`);
  }
  const kept = Object.keys(contentAfter).filter((name) => name in contentBefore);
  if (kept.join('|') !== Object.keys(contentBefore).join('|')) violations.push('the order of the entries changed');

  const paragraphsBefore = splitParagraphs(part(before, DOCUMENT) ?? '');
  const paragraphsAfter = splitParagraphs(part(after, DOCUMENT) ?? '');
  if (paragraphsBefore.paragraphs.length !== paragraphsAfter.paragraphs.length) {
    violations.push('the number of paragraphs changed');
    return violations;
  }
  const touched = new Set(touchedParaIds.map((paraId) => paragraphIndex(paragraphsBefore.paragraphs, paraId)));
  paragraphsBefore.paragraphs.forEach((paragraph, index) => {
    if (!touched.has(index) && paragraph.xml !== paragraphsAfter.paragraphs[index].xml) {
      violations.push(`paragraph ${index}: an untouched paragraph changed`);
    }
  });
  paragraphsBefore.gaps.forEach((gap, index) => {
    if (gap !== paragraphsAfter.gaps[index]) violations.push(`gap ${index}: the markup between paragraphs changed`);
  });
  return violations;
}

/** After a reject the document reads as the original, with no trace of the change in the markup. */
function rejectLawViolations(original: Uint8Array, rejected: Uint8Array): string[] {
  const violations: string[] = [];
  const textsBefore = acceptedTexts(original);
  const textsAfter = acceptedTexts(rejected);
  textsBefore.forEach((text, index) => {
    if (text !== textsAfter[index]) violations.push(`paragraph ${index}: the text is not the original text`);
  });
  const xmlBefore = part(original, DOCUMENT);
  const xmlAfter = part(rejected, DOCUMENT);
  const sameCount = (label: string, pattern: RegExp, a = xmlBefore, b = xmlAfter) => {
    if (count(a, pattern) !== count(b, pattern)) violations.push(`${label}: ${count(a, pattern)} before, ${count(b, pattern)} after`);
  };
  sameCount('stray <w:del>', /<w:del[ >]/g);
  sameCount('stray <w:ins>', /<w:ins[ >]/g);
  sameCount('stray <w:delText>', /<w:delText[ >]/g);
  sameCount('stray comment range', /<w:commentRange(?:Start|End)\b/g);
  sameCount('stray comment reference', /<w:commentReference\b/g);
  sameCount('stray comment', /<w:comment /g, part(original, COMMENTS), part(rejected, COMMENTS));
  if (count(xmlAfter, EMPTY_RUN) > 0) violations.push(`empty <w:r>: ${count(xmlAfter, EMPTY_RUN)}`);
  return violations;
}

// ---------------------------------------------------------------------------------------------
// Generated change sets
// ---------------------------------------------------------------------------------------------

function random(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const NEW_WORDS = [
  'first', 'elongate', 'at least one', 'said', 'Gehäuse', 'größer', 'A & B', '<5 %', '"quoted"', 'µm',
  '𝛼-phase', 'pressure sensor (22)', "the inventor's", 'two\ttabbed',
];

interface PlannedChange {
  change: ProposedParagraphChange;
  expectedText: string;
}

function planOperations(next: () => number, paragraph: DocxParagraph, seed: number): PlannedChange | undefined {
  const base = paragraph.baseText;
  const words = [...base.matchAll(/\S+/g)].map((match) => ({ start: match.index, end: match.index + match[0].length }));
  const pick = <T>(items: T[]): T => items[Math.floor(next() * items.length)];
  const newText = () => (next() < 0.5 ? pick(NEW_WORDS) : `${pick(NEW_WORDS)} ${pick(NEW_WORDS)}`);
  const comment = () => (next() < 0.4 ? { comment: `Reason ${seed}: basis in [00${seed}] & "the description".\nSecond line.` } : {});

  if (next() < 0.15) {
    const replaced = words.map((word) => (next() < 0.25 ? pick(NEW_WORDS) : base.slice(word.start, word.end)));
    replaced[Math.floor(next() * replaced.length)] = 'rewritten';
    const text = replaced.join(' ');
    return { change: { paraId: paragraph.paraId, baseTextHash: paragraph.baseTextHash, operations: [{ kind: 'replace', newText: text, ...comment() }] }, expectedText: text };
  }

  // Two regions with one word between them, so that two operations never touch.
  const middle = Math.floor(words.length / 2);
  const regions = words.length >= 8 && next() < 0.6 ? [[0, middle - 1], [middle + 1, words.length - 1]] : [[0, words.length - 1]];
  const operations: DocxChangeOperation[] = [];
  const edits: { start: number; end: number; insert: string }[] = [];
  for (const [low, high] of regions) {
    const first = low + Math.floor(next() * (high - low + 1));
    for (let last = Math.min(high, first + Math.floor(next() * 3)); last <= high; last++) {
      const start = words[first].start;
      const end = words[last].end;
      const target = base.slice(start, end);
      if (base.indexOf(target) !== start || base.lastIndexOf(target) !== start) continue;
      const kind = pick(['replace', 'replace', 'insert-after', 'insert-before', 'delete'] as const);
      if (kind === 'replace') {
        const insert = newText();
        operations.push({ kind: 'replace', targetText: target, newText: insert, ...comment() });
        edits.push({ start, end, insert });
      } else if (kind === 'delete') {
        operations.push({ kind: 'delete', targetText: target, ...comment() });
        edits.push({ start, end, insert: '' });
      } else {
        const insert = kind === 'insert-after' ? ` ${newText()}` : `${newText()} `;
        const at = kind === 'insert-after' ? end : start;
        operations.push({ kind: 'insert', targetText: target, newText: insert, ...(kind === 'insert-before' ? { position: 'before' as const } : {}), ...comment() });
        edits.push({ start: at, end: at, insert });
      }
      break;
    }
  }
  if (operations.length === 0) return undefined;
  let expectedText = base;
  for (const edit of edits.sort((a, b) => b.start - a.start)) {
    expectedText = expectedText.slice(0, edit.start) + edit.insert + expectedText.slice(edit.end);
  }
  return { change: { paraId: paragraph.paraId, baseTextHash: paragraph.baseTextHash, operations }, expectedText };
}

function planChangeSet(seed: number, docx: Uint8Array): PlannedChange[] {
  const next = random(seed);
  const candidates = readDocxParagraphs(docx).filter(
    (paragraph) =>
      !paragraph.unsupportedReason &&
      paragraph.trackedChanges.length === 0 &&
      paragraph.paraId !== CLAIM_WITH_SYMBOL &&
      paragraph.baseText.split(/\s+/).length >= 3,
  );
  const planned: PlannedChange[] = [];
  const wanted = 1 + Math.floor(next() * 3);
  for (const paragraph of [...candidates].sort(() => next() - 0.5).slice(0, wanted)) {
    const change = planOperations(next, paragraph, seed);
    if (change) planned.push(change);
  }
  return planned;
}

function staged(result: ProposeDocxChangesResult): { docx: Uint8Array; ids: string[]; hasComment: boolean } {
  if (!result.ok) throw new Error(`refused: ${JSON.stringify(result.refusals)}`);
  return {
    docx: result.docx,
    ids: result.staged.flatMap((change) => change.revisionIds),
    hasComment: result.staged.some((change) => change.commentId !== undefined),
  };
}

function resolved(result: ReturnType<typeof acceptDocxChanges>): Uint8Array {
  if (!result.ok) throw new Error(`refused: ${JSON.stringify(result.refusals)}`);
  return result.docx;
}

function commentEntries(original: Uint8Array, hasComment: boolean): string[] {
  if (!hasComment) return [];
  return COMMENTS in unzipSync(original) ? [COMMENTS] : [COMMENTS, RELS, TYPES];
}

const SEEDS = Array.from({ length: 60 }, (_unused, index) => index + 1);

function eachGeneratedChangeSet(
  run: (context: { label: string; original: Uint8Array; planned: PlannedChange[]; proposal: ReturnType<typeof staged> }) => void,
): number {
  let cases = 0;
  for (const { name, docx } of FIXTURES) {
    for (const seed of SEEDS) {
      const planned = planChangeSet(seed, docx);
      if (planned.length === 0) continue;
      const result = proposeDocxChanges(docx, planned.map((item) => item.change), AGENT, NOW);
      run({ label: `${name} seed ${seed}`, original: docx, planned, proposal: staged(result) });
      cases++;
    }
  }
  return cases;
}

/**
 * What a DOM round trip does to a part: it reads the whole of it and writes every node again in
 * its own style. The document it writes reads the same. Its bytes are not the same.
 */
function naiveReserialize(xml: string): string {
  interface Element {
    name: string;
    attributes: [string, string][];
    children: (Element | string)[];
  }
  const decode = (text: string) =>
    text.replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');
  const encode = (text: string) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  const root: Element = { name: '#root', attributes: [], children: [] };
  const stack = [root];
  for (const token of xml.match(/<[^>]+>|[^<]+/g) ?? []) {
    const top = stack[stack.length - 1];
    if (token.startsWith('<?')) continue;
    if (token.startsWith('</')) {
      stack.pop();
    } else if (token.startsWith('<')) {
      const element: Element = {
        name: /^<([^\s/>]+)/.exec(token)?.[1] ?? '',
        attributes: [...token.matchAll(/([^\s=]+)="([^"]*)"/g)].map((match) => [match[1], decode(match[2])]),
        children: [],
      };
      top.children.push(element);
      if (!token.endsWith('/>')) stack.push(element);
    } else {
      top.children.push(decode(token));
    }
  }
  const write = (node: Element | string): string => {
    if (typeof node === 'string') return encode(node);
    const attributes = node.attributes.map(([name, value]) => ` ${name}="${encode(value).replace(/"/g, '&quot;')}"`).join('');
    return node.children.length > 0
      ? `<${node.name}${attributes}>${node.children.map(write).join('')}</${node.name}>`
      : `<${node.name}${attributes}/>`;
  };
  return `<?xml version="1.0" encoding="UTF-8"?>${root.children.map(write).join('')}`;
}

function withDocumentXml(docx: Uint8Array, change: (xml: string) => string): Uint8Array {
  const xml = Buffer.from(unzipSync(docx)[DOCUMENT]).toString('utf8');
  return writeZip(readZip(docx), new Map([[DOCUMENT, strToU8(change(xml))]]));
}

function paragraphOf(docx: Uint8Array, paraId: string): DocxParagraph {
  const found = readDocxParagraphs(docx).find((paragraph) => paragraph.paraId === paraId);
  if (!found) throw new Error(`no paragraph ${paraId}`);
  return found;
}

function changeFor(docx: Uint8Array, paraId: string, ...operations: DocxChangeOperation[]): ProposedParagraphChange {
  return { paraId, baseTextHash: paragraphOf(docx, paraId).baseTextHash, operations };
}

// ---------------------------------------------------------------------------------------------

describe('reading a .docx', () => {
  it('gives each paragraph its id, its text with tracked changes accepted, and the hash of that text', () => {
    for (const { docx } of FIXTURES) {
      const paragraphs = readDocxParagraphs(docx);
      const independent = splitParagraphs(part(docx, DOCUMENT) ?? '').paragraphs;
      expect(paragraphs.map((paragraph) => paragraph.baseText)).toEqual(independent.map((paragraph) => acceptedText(paragraph.xml)));
      expect(paragraphs.map((paragraph) => paragraph.paraId)).toEqual(
        independent.map((paragraph, index) => paragraph.id ?? `pos-${index + 1}`),
      );
      const xml = Buffer.from(unzipSync(docx)[DOCUMENT]).toString('utf8');
      for (const paragraph of paragraphs) {
        expect(paragraph.baseTextHash).toBe(createHash('sha256').update(paragraph.baseText, 'utf8').digest('hex'));
        expect(Buffer.from(xml.slice(paragraph.span.start, paragraph.span.end)).toString('latin1')).toBe(independent[paragraph.index].xml);
      }
    }
    expect(paragraphOf(PLAIN.docx, CLAIM_2).baseText).toBe(
      'The sensor assembly (10) according to claim 1, wherein the housing (12) is made of an aluminium & steel "alloy" of grade <5>,\tpreferably anodised.\nThe alloy resists corrosion.',
    );
  });

  it('names the paragraphs it will not change, and reads the tracked changes and comments already there', () => {
    const paragraphs = readDocxParagraphs(COMMENTED.docx);
    const reasons = Object.fromEntries(paragraphs.filter((p) => p.unsupportedReason).map((p) => [p.paraId, p.unsupportedReason]));
    expect(reasons).toEqual({
      '0A00000F': 'field',
      '0A000010': 'field',
      '0A000011': 'content-control',
      '0A000012': 'content-control',
      '0A000013': 'section-break',
    });

    const amended = paragraphOf(COMMENTED.docx, CLAIM_WITH_ATTORNEY_CHANGES);
    expect(amended.baseText).toBe('The sensor assembly (10) according to claim 1, wherein the controller (16) is configured to sample the signal at 1 kHz.');
    expect(amended.trackedChanges).toEqual([
      { id: '101', kind: 'del', author: ATTORNEY, date: '2026-12-01T09:00:00Z', text: 'programmed' },
      { id: '102', kind: 'ins', author: ATTORNEY, date: '2026-12-01T09:00:00Z', text: 'configured' },
    ]);
    expect(amended.runs.map((run) => [run.state, run.text])).toEqual([
      ['normal', 'The sensor assembly (10) according to claim 1, wherein the controller (16) is '],
      ['del', 'programmed'],
      ['ins', 'configured'],
      ['normal', ' to sample the signal at 1 kHz.'],
    ]);
    expect(paragraphOf(COMMENTED.docx, CLAIM_1).comments).toEqual([
      { id: '0', author: ATTORNEY, date: '2026-12-01T09:05:00Z', text: 'Is "wind power plant" the better term here?' },
    ]);
  });

  it('hashes like SHA-256 (calibration: against node:crypto, at each padding edge)', () => {
    const next = random(7);
    for (const length of [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 121, 1000]) {
      const data = Uint8Array.from({ length }, () => Math.floor(next() * 256));
      expect(sha256Hex(data)).toBe(createHash('sha256').update(data).digest('hex'));
    }
    expect(hashDocxText('größer 𝛼')).toBe(createHash('sha256').update('größer 𝛼', 'utf8').digest('hex'));
  });
});

describe('Test 1: byte identity outside the touched paragraphs', () => {
  it('keeps every other zip entry and every other paragraph byte for byte, over generated change sets', () => {
    const cases = eachGeneratedChangeSet(({ label, original, planned, proposal }) => {
      const touched = planned.map((item) => item.change.paraId);
      const mayChange = commentEntries(original, proposal.hasComment);
      expect(byteIdentityViolations(original, proposal.docx, touched, mayChange), label).toEqual([]);

      // A comment adds to the comments part. In a file with no comments part it also adds one relationship and one content type.
      for (const name of mayChange.filter((entry) => entry !== COMMENTS)) {
        const added = name === RELS ? /<Relationship Id="rId7"[^>]*comments[^>]*\/>/ : /<Override PartName="\/word\/comments\.xml"[^>]*\/>/;
        expect(part(proposal.docx, name)?.replace(added, ''), `${label} ${name}`).toBe(part(original, name));
      }
      if (proposal.hasComment) {
        // Word finds the comments part through one relationship and one content type: each is there exactly once.
        expect(count(part(proposal.docx, RELS), /relationships\/comments" Target="comments\.xml"/g), label).toBe(1);
        expect(count(part(proposal.docx, TYPES), /PartName="\/word\/comments\.xml"/g), label).toBe(1);
      }
      if (mayChange.length === 1) {
        const commentsBefore = part(original, COMMENTS) ?? '';
        const commentsAfter = part(proposal.docx, COMMENTS) ?? '';
        expect(commentsAfter.startsWith(commentsBefore.replace('</w:comments>', '')), label).toBe(true);
      }

      // The accept and the reject of the staged changes are as surgical as the proposal.
      const options = { removeAttachedComments: true };
      const accepted = resolved(acceptDocxChanges(proposal.docx, proposal.ids, options));
      const rejected = resolved(rejectDocxChanges(proposal.docx, proposal.ids, options));
      expect(byteIdentityViolations(proposal.docx, accepted, touched, mayChange.slice(0, 1)), `${label} accept`).toEqual([]);
      expect(byteIdentityViolations(proposal.docx, rejected, touched, mayChange.slice(0, 1)), `${label} reject`).toEqual([]);
    });
    expect(cases).toBeGreaterThan(100);
  });

  it('calibration: an engine that parses and writes the whole document.xml again fails the check', () => {
    const change = changeFor(PLAIN.docx, CLAIM_1, { kind: 'replace', targetText: 'a remote station', newText: 'a ground station' });
    const proposal = staged(proposeDocxChanges(PLAIN.docx, [change], AGENT, NOW));
    expect(byteIdentityViolations(PLAIN.docx, proposal.docx, [CLAIM_1])).toEqual([]);

    const reserialized = withDocumentXml(proposal.docx, naiveReserialize);
    // The re-serialized document reads the same in every paragraph, so only a byte check can tell.
    expect(acceptedTexts(reserialized)).toEqual(acceptedTexts(proposal.docx));
    const violations = byteIdentityViolations(PLAIN.docx, reserialized, [CLAIM_1]);
    expect(violations).toContain('gap 0: the markup between paragraphs changed');
    expect(violations).toContain(`paragraph ${paragraphOf(PLAIN.docx, CLAIM_2).index}: an untouched paragraph changed`);
  });

  it('calibration: an engine that unzips and zips the file again fails the check', () => {
    const change = changeFor(PLAIN.docx, CLAIM_1, { kind: 'delete', targetText: 'and to send it to a remote station' });
    const proposal = staged(proposeDocxChanges(PLAIN.docx, [change], AGENT, NOW));
    const rezipped = zipSync(unzipSync(proposal.docx));
    // Every entry still has the same content, so only the check of the stored bytes can tell.
    expect(Object.keys(unzipSync(rezipped))).toEqual(Object.keys(unzipSync(proposal.docx)));
    const violations = byteIdentityViolations(PLAIN.docx, rezipped, [CLAIM_1]);
    expect(violations.filter((violation) => violation.endsWith('the content changed'))).toEqual([]);
    expect(violations).toContain('word/styles.xml: the local record changed');
  });

  it.skipIf(spawnSync('unzip', ['-v']).status !== 0)('writes archives that the system unzip accepts', () => {
    const folder = mkdtempSync(join(tmpdir(), 'patbeam-ooxml-'));
    try {
      for (const { name, docx } of FIXTURES) {
        const change = changeFor(docx, CLAIM_1, { kind: 'replace', targetText: 'comprising a housing (12)', newText: 'comprising one casing (12)', comment: 'Why.' });
        const file = join(folder, name);
        writeFileSync(file, staged(proposeDocxChanges(docx, [change], AGENT, NOW)).docx);
        expect(execFileSync('unzip', ['-t', file], { encoding: 'utf8' })).toContain('No errors detected');
      }
    } finally {
      rmSync(folder, { recursive: true, force: true });
    }
  });
});

describe('Test 2: the accept and reject laws', () => {
  it('accept-all gives the proposed text and reject-all gives the original text, over generated change sets', () => {
    const options = { removeAttachedComments: true };
    eachGeneratedChangeSet(({ label, original, planned, proposal }) => {
      const originalTexts = acceptedTexts(original);
      const expectedTexts = [...originalTexts];
      const order = splitParagraphs(part(original, DOCUMENT) ?? '').paragraphs;
      for (const item of planned) expectedTexts[paragraphIndex(order, item.change.paraId)] = item.expectedText;

      // Staged: the document already reads as proposed when each change counts as accepted.
      expect(acceptedTexts(proposal.docx), `${label} staged`).toEqual(expectedTexts);
      // Word reads deleted text only from <w:delText> inside <w:del>, and live text only from <w:t> outside it.
      const stagedXml = part(proposal.docx, DOCUMENT) ?? '';
      const deletions = stagedXml.match(/<w:del\b.*?<\/w:del>/gs) ?? [];
      expect(deletions.filter((deletion) => /<w:t[ >]/.test(deletion)), `${label} <w:t> in <w:del>`).toEqual([]);
      expect(count(stagedXml.replace(/<w:del\b.*?<\/w:del>/gs, ''), /<w:delText[ >]/g), `${label} <w:delText> outside <w:del>`).toBe(0);
      expect(count(stagedXml, EMPTY_RUN), `${label} staged empty runs`).toBe(0);
      const revisionIds = [...stagedXml.matchAll(/<w:(?:ins|del) w:id="(\d+)"/g)].map((match) => match[1]);
      expect(new Set(revisionIds).size, `${label} unique ids`).toBe(revisionIds.length);
      expect(revisionIds.filter((id) => !['101', '102'].includes(id)).sort(), `${label} reported ids`).toEqual([...proposal.ids].sort());

      const accepted = resolved(acceptDocxChanges(proposal.docx, proposal.ids, options));
      expect(acceptedTexts(accepted), `${label} accept`).toEqual(expectedTexts);
      const acceptedXml = part(accepted, DOCUMENT);
      for (const pattern of [/<w:ins[ >]/g, /<w:del[ >]/g, /<w:delText[ >]/g, /<w:commentReference\b/g]) {
        expect(count(acceptedXml, pattern), `${label} accept ${pattern}`).toBe(count(part(original, DOCUMENT), pattern));
      }
      expect(count(acceptedXml, EMPTY_RUN), `${label} accept empty runs`).toBe(0);

      const rejected = resolved(rejectDocxChanges(proposal.docx, proposal.ids, options));
      expect(rejectLawViolations(original, rejected), `${label} reject`).toEqual([]);

      // The engine's own reader agrees with the test's reader on each of the three documents.
      expect(readDocxParagraphs(accepted).map((paragraph) => paragraph.baseText), label).toEqual(expectedTexts);
      expect(readDocxParagraphs(rejected).map((paragraph) => paragraph.baseText), label).toEqual(originalTexts);
    });
  });

  it('keeps the formatting of the text it replaces, and writes into an empty paragraph', () => {
    const changes = [
      changeFor(PLAIN.docx, CLAIM_1, { kind: 'replace', targetText: 'strain gauge (14)', newText: 'load cell (14)' }),
      changeFor(PLAIN.docx, '0A000014', { kind: 'insert', newText: 'A new dependent claim.' }),
      changeFor(PLAIN.docx, '0A000015', { kind: 'insert', newText: 'Another one.' }),
    ];
    const proposal = staged(proposeDocxChanges(PLAIN.docx, changes, AGENT, NOW));
    const claim = paragraphOf(proposal.docx, CLAIM_1);
    // "strain gauge" was italic, so the word that replaces it is italic too. The untouched "(14)" stays out of the change.
    expect(claim.runs.filter((run) => run.state !== 'normal').map((run) => [run.state, run.text, run.italic, run.author])).toEqual([
      ['del', 'strain gauge', true, AGENT],
      ['ins', 'load cell', true, AGENT],
    ]);
    const accepted = resolved(acceptDocxChanges(proposal.docx, 'all'));
    expect(paragraphOf(accepted, '0A000014').baseText).toBe('A new dependent claim.');
    expect(paragraphOf(accepted, '0A000015').baseText).toBe('Another one.');
    const rejected = resolved(rejectDocxChanges(proposal.docx, proposal.ids));
    expect(rejectLawViolations(PLAIN.docx, rejected)).toEqual([]);
  });

  it('leaves no empty <w:ins> when a deletion inside another person\'s insertion is accepted', () => {
    // A second reviewer deleted the word that the attorney inserted. Word writes the deletion inside the insertion.
    const inserted = '<w:r><w:t>configured</w:t></w:r></w:ins>';
    const nested = withDocumentXml(PLAIN.docx, (xml) =>
      xml.replace(inserted, '<w:del w:id="150" w:author="Jon Reviewer" w:date="2026-12-02T09:00:00Z"><w:r><w:delText>configured</w:delText></w:r></w:del></w:ins>'),
    );
    expect(pendingChangesByAuthor(nested, 'Jon Reviewer').map((change) => change.text)).toEqual(['configured']);

    const accepted = resolved(acceptDocxChanges(nested, ['150']));
    expect(paragraphOf(accepted, CLAIM_WITH_ATTORNEY_CHANGES).baseText).toContain('controller (16) is  to sample');
    expect(count(part(accepted, DOCUMENT), /<w:ins[ >]/g)).toBe(0);
    expect(pendingChangesByAuthor(accepted, ATTORNEY).map((change) => change.id)).toEqual(['101']);

    // The reject gives back the attorney's insertion as it was, byte for byte.
    const rejected = resolved(rejectDocxChanges(nested, ['150']));
    expect(part(rejected, DOCUMENT)).toBe(part(PLAIN.docx, DOCUMENT));
  });

  it('calibration: a reject that leaves a <w:del>, or an empty <w:r>, fails the law', () => {
    const change = changeFor(PLAIN.docx, CLAIM_1, { kind: 'replace', targetText: 'controller (16)', newText: 'processor (16)' });
    const result = proposeDocxChanges(PLAIN.docx, [change], AGENT, NOW);
    const proposal = staged(result);
    const xml = part(proposal.docx, DOCUMENT) ?? '';
    const insertionId = /<w:ins w:id="(\d+)"/.exec(xml.slice(xml.indexOf('processor') - 200))?.[1] ?? '';
    const deletionIds = proposal.ids.filter((id) => id !== insertionId);
    expect(deletionIds.length).toBeGreaterThan(0);

    expect(rejectLawViolations(PLAIN.docx, resolved(rejectDocxChanges(proposal.docx, proposal.ids)))).toEqual([]);

    // A reject that removes the insertion and forgets the deletion.
    const strayDeletion = resolved(rejectDocxChanges(proposal.docx, [insertionId]));
    expect(rejectLawViolations(PLAIN.docx, strayDeletion)).toEqual([
      `paragraph ${paragraphOf(PLAIN.docx, CLAIM_1).index}: the text is not the original text`,
      'stray <w:del>: 1 before, 2 after',
      'stray <w:delText>: 1 before, 2 after',
    ]);

    // A reject that restores the deletion, and for the insertion removes the text and leaves its run.
    const emptyRun = withDocumentXml(resolved(rejectDocxChanges(proposal.docx, deletionIds)), (document) =>
      document.replace(new RegExp(`<w:ins w:id="${insertionId}"[^>]*>(.*?)</w:ins>`, 's'), (_whole, runs: string) =>
        runs.replace(/<w:t[ >].*?<\/w:t>/gs, ''),
      ),
    );
    expect(rejectLawViolations(PLAIN.docx, emptyRun)).toEqual(['empty <w:r>: 1']);
  });
});

describe('Test 3: a stale base and a complex paragraph are refused', () => {
  it('refuses a change whose paragraph was edited in between, and applies it to no text', () => {
    const operation: DocxChangeOperation = { kind: 'replace', targetText: 'wind turbine', newText: 'wind power plant' };
    const change = changeFor(PLAIN.docx, CLAIM_1, operation);

    // The attorney edits another word of the same claim in Word and saves. The target text is still there.
    const editedInWord = zipSync({
      ...unzipSync(PLAIN.docx),
      [DOCUMENT]: strToU8(Buffer.from(unzipSync(PLAIN.docx)[DOCUMENT]).toString('utf8').replace('a remote station', 'a remote base station')),
    });
    expect(paragraphOf(editedInWord, CLAIM_1).baseText).toContain('wind turbine');
    const snapshot = Buffer.from(editedInWord);

    const stale = proposeDocxChanges(editedInWord, [change], AGENT, NOW);
    expect(stale).toEqual({
      ok: false,
      refusals: [{ paraId: CLAIM_1, code: 'stale-base', message: 'The paragraph text changed after the change was written. Read the paragraph again.' }],
    });
    expect(Buffer.from(editedInWord).equals(snapshot)).toBe(true);

    // Calibration: the hash is the only reason. The same operation with the hash of the new text is staged.
    const fresh = proposeDocxChanges(editedInWord, [changeFor(editedInWord, CLAIM_1, operation)], AGENT, NOW);
    expect(paragraphOf(staged(fresh).docx, CLAIM_1).baseText).toContain('a wind power plant, comprising');
  });

  it('refuses a paragraph with a field, a content control or a section break, with the reason', () => {
    const cases: [string, string, string][] = [
      ['0A00000F', 'field', 'The paragraph holds a Word field. Change it in Word.'],
      ['0A000010', 'field', 'The paragraph holds a Word field. Change it in Word.'],
      ['0A000011', 'content-control', 'The paragraph holds a content control. Change it in Word.'],
      ['0A000012', 'content-control', 'The paragraph holds a content control. Change it in Word.'],
      ['0A000013', 'section-break', 'The paragraph holds a section break. Change it in Word.'],
    ];
    const snapshot = Buffer.from(PLAIN.docx);
    for (const [paraId, unsupportedReason, message] of cases) {
      const lastWord = paragraphOf(PLAIN.docx, paraId).baseText.split(' ').pop() ?? '';
      const result = proposeDocxChanges(PLAIN.docx, [changeFor(PLAIN.docx, paraId, { kind: 'delete', targetText: lastWord })], AGENT, NOW);
      expect(result, paraId).toEqual({ ok: false, refusals: [{ paraId, code: 'unsupported-paragraph', message, unsupportedReason }] });
    }

    // One refusal refuses the whole set: the good change beside it is not written either.
    const good = changeFor(PLAIN.docx, CLAIM_1, { kind: 'delete', targetText: 'for a wind turbine' });
    const bad = changeFor(PLAIN.docx, '0A000013', { kind: 'delete', targetText: 'section.' });
    const mixed = proposeDocxChanges(PLAIN.docx, [good, bad], AGENT, NOW);
    expect(mixed.ok).toBe(false);
    expect('docx' in mixed).toBe(false);
    expect(Buffer.from(PLAIN.docx).equals(snapshot)).toBe(true);
    // Calibration: the good change alone is staged, so the refusal above came from the bad one.
    expect(proposeDocxChanges(PLAIN.docx, [good], AGENT, NOW).ok).toBe(true);
  });

  it('refuses text that it cannot change safely: not found, ambiguous, inside a pending change, around an object', () => {
    const refusal = (paraId: string, ...operations: DocxChangeOperation[]) => {
      const result = proposeDocxChanges(PLAIN.docx, [changeFor(PLAIN.docx, paraId, ...operations)], AGENT, NOW);
      return result.ok ? 'staged' : result.refusals.map((item) => item.code).join(',');
    };
    expect(refusal(CLAIM_1, { kind: 'delete', targetText: 'wind farm' })).toBe('target-not-found');
    expect(refusal(CLAIM_1, { kind: 'delete', targetText: 'strain gauge' })).toBe('target-ambiguous');
    expect(refusal(CLAIM_1, { kind: 'replace', targetText: 'wind turbine', newText: 'wind turbine' })).toBe('no-change');
    expect(refusal(CLAIM_1, { kind: 'delete', targetText: 'wind turbine' }, { kind: 'replace', targetText: 'turbine, comprising', newText: 'rotor, comprising' })).toBe('overlapping-operations');
    const unknown = proposeDocxChanges(PLAIN.docx, [{ paraId: 'no-such-paragraph', baseTextHash: '', operations: [{ kind: 'delete' }] }], AGENT, NOW);
    expect(unknown.ok ? 'staged' : unknown.refusals[0].code).toBe('paragraph-not-found');
    // The attorney's own pending insertion is not the agent's to rewrite. The text beside it is.
    expect(refusal(CLAIM_WITH_ATTORNEY_CHANGES, { kind: 'replace', targetText: 'configured to sample', newText: 'arranged to sample' })).toBe('overlaps-tracked-change');
    expect(refusal(CLAIM_WITH_ATTORNEY_CHANGES, { kind: 'replace', targetText: '1 kHz', newText: '2 kHz' })).toBe('staged');
    // "20°C": the degree sign is a symbol element. A change around it would delete it.
    expect(refusal(CLAIM_WITH_SYMBOL, { kind: 'delete', targetText: 'at 20C as' })).toBe('target-spans-object');
    expect(refusal(CLAIM_WITH_SYMBOL, { kind: 'replace', targetText: 'at 20', newText: 'at 25' })).toBe('staged');
  });
});

describe('Test 4: the pending changes of one author, from the file bytes', () => {
  it('tells the staged changes of the agent from the tracked changes of the attorney', () => {
    for (const { docx } of FIXTURES) {
      const attorneyBefore = pendingChangesByAuthor(docx, ATTORNEY);
      expect(attorneyBefore.map((change) => [change.id, change.kind, change.text, change.paraId])).toEqual([
        ['101', 'del', 'programmed', CLAIM_WITH_ATTORNEY_CHANGES],
        ['102', 'ins', 'configured', CLAIM_WITH_ATTORNEY_CHANGES],
      ]);
      expect(pendingChangesByAuthor(docx, AGENT)).toEqual([]);

      const changes = [
        changeFor(docx, CLAIM_1, { kind: 'replace', targetText: 'a remote station', newText: 'a ground station', comment: 'Basis: [0031].' }),
        changeFor(docx, CLAIM_WITH_ATTORNEY_CHANGES, { kind: 'insert', targetText: '1 kHz', newText: ' or more' }),
      ];
      const proposal = staged(proposeDocxChanges(docx, changes, AGENT, NOW));
      const agentPending = pendingChangesByAuthor(proposal.docx, AGENT);
      expect(agentPending.map((change) => change.id).sort()).toEqual([...proposal.ids].sort());
      expect(agentPending.map((change) => [change.kind, change.text, change.paraId, change.date])).toEqual([
        ['del', 'remote', CLAIM_1, '2026-12-20T10:00:00Z'],
        ['ins', 'ground', CLAIM_1, '2026-12-20T10:00:00Z'],
        ['ins', ' or more', CLAIM_WITH_ATTORNEY_CHANGES, '2026-12-20T10:00:00Z'],
      ]);
      expect(pendingChangesByAuthor(proposal.docx, ATTORNEY)).toEqual(attorneyBefore);

      // The attorney resolves the agent's changes. Her own changes stay pending, and are hers to resolve.
      const accepted = acceptDocxChanges(proposal.docx, proposal.ids);
      if (!accepted.ok) throw new Error('refused');
      expect(pendingChangesByAuthor(accepted.docx, AGENT)).toEqual([]);
      expect(pendingChangesByAuthor(accepted.docx, ATTORNEY)).toEqual(attorneyBefore);
      expect(accepted.remaining).toEqual(attorneyBefore);

      const rejected = resolved(rejectDocxChanges(proposal.docx, proposal.ids));
      expect(pendingChangesByAuthor(rejected, AGENT)).toEqual([]);
      expect(pendingChangesByAuthor(rejected, ATTORNEY)).toEqual(attorneyBefore);
    }
  });

  it('refuses to resolve a change that is not in the file, and changes nothing', () => {
    expect(acceptDocxChanges(PLAIN.docx, ['101', '999'])).toEqual({
      ok: false,
      refusals: [{ changeId: '999', code: 'unknown-change', message: 'The document has no tracked change "999".' }],
    });
  });
});

describe('comments and the redline model', () => {
  it('keeps the reason of a change as a Word comment on it, and removes that comment only when asked', () => {
    const change = changeFor(COMMENTED.docx, CLAIM_2, { kind: 'replace', targetText: 'preferably anodised', newText: 'preferably coated', comment: 'Basis: page 4, line 12.' });
    const result = proposeDocxChanges(COMMENTED.docx, [change], AGENT, NOW);
    if (!result.ok) throw new Error('refused');
    expect(result.staged).toEqual([{ paraId: CLAIM_2, operationIndex: 0, revisionIds: ['103', '104'], commentId: '1' }]);
    expect(paragraphOf(result.docx, CLAIM_2).comments).toEqual([
      { id: '1', author: AGENT, date: '2026-12-20T10:00:00Z', text: 'Basis: page 4, line 12.' },
    ]);

    // As in Word, an accept leaves comments alone by default.
    const kept = resolved(acceptDocxChanges(result.docx, ['103', '104']));
    expect(paragraphOf(kept, CLAIM_2).comments.map((comment) => comment.id)).toEqual(['1']);
    // With the option, the agent's reason goes with its change. The attorney's comment on other text stays.
    const cleaned = resolved(acceptDocxChanges(result.docx, ['103', '104'], { removeAttachedComments: true }));
    expect(buildRedlineModel(cleaned).comments.map((comment) => [comment.id, comment.author])).toEqual([['0', ATTORNEY]]);
    expect(paragraphOf(cleaned, CLAIM_2).comments).toEqual([]);
    // The attorney's comment sits on exactly the words that the agent deletes. It is hers, so it stays.
    const onHerComment = staged(proposeDocxChanges(COMMENTED.docx, [changeFor(COMMENTED.docx, CLAIM_1, { kind: 'delete', targetText: 'wind turbine' })], AGENT, NOW));
    const afterAccept = resolved(acceptDocxChanges(onHerComment.docx, onHerComment.ids, { removeAttachedComments: true }));
    expect(buildRedlineModel(afterAccept).comments.map((comment) => comment.author)).toEqual([ATTORNEY]);
    expect(count(part(afterAccept, DOCUMENT), /<w:commentReference\b/g)).toBe(1);
    // Half of the change resolved: the reason stays until the other half is resolved too.
    const half = resolved(acceptDocxChanges(result.docx, ['103'], { removeAttachedComments: true }));
    expect(paragraphOf(half, CLAIM_2).comments.map((comment) => comment.id)).toEqual(['1']);
  });

  it('gives the review pane the paragraphs, list numbers, the table and each change with its author and reason', () => {
    const change = changeFor(COMMENTED.docx, CLAIM_1, { kind: 'replace', targetText: 'strain gauge (14)', newText: 'load cell (14)', comment: 'Basis: [0031].' });
    const proposal = staged(proposeDocxChanges(COMMENTED.docx, [change], AGENT, NOW));
    const model = buildRedlineModel(proposal.docx);

    const paragraphs = model.blocks.filter((block): block is Extract<RedlineBlock, { kind: 'paragraph' }> => block.kind === 'paragraph');
    expect(paragraphs.filter((block) => block.list).map((block) => `${block.list?.label} ${block.runs.map((run) => run.text).join('').slice(0, 24)}`)).toEqual([
      '1. A sensor assembly (10) f',
      '2. The sensor assembly (10)',
      '3. Sensoranordnung (10) nac',
      '4. The sensor assembly (10)',
      '(a) a temperature sensor (18',
      '(b) a wireless transmitter (',
      '5. The sensor assembly (10)',
      '6. The sensor assembly (10)',
    ]);
    expect(paragraphs[0].styleId).toBe('Title');

    const table = model.blocks.find((block) => block.kind === 'table');
    expect(table?.kind === 'table' && table.rows.map((row) => row.cells.map((cell) => [cell.colSpan, cell.blocks.map((b) => (b.kind === 'paragraph' ? b.runs.map((run) => run.text).join('') : ''))]))).toEqual([
      [[2, ['Reference signs']]],
      [[1, ['10']], [1, ['sensor assembly']]],
      [[1, ['12']], [1, ['housing of the sensor assembly']]],
    ]);

    const claim = paragraphs.find((block) => block.paraId === CLAIM_1);
    expect(claim?.runs.filter((run) => run.state !== 'normal' || run.bold).map((run) => [run.state, run.text, run.changeId, run.bold, run.italic])).toEqual([
      ['del', 'strain gauge', '103', false, true],
      ['ins', 'load cell', '104', false, true],
      ['normal', 'controller', undefined, true, false],
    ]);
    expect(model.changes).toEqual([
      { id: '103', revisionIds: ['103', '104'], kind: 'replace', author: AGENT, date: '2026-12-20T10:00:00Z', paraId: CLAIM_1, deletedText: 'strain gauge', insertedText: 'load cell', commentIds: ['1'] },
      { id: '101', revisionIds: ['101', '102'], kind: 'replace', author: ATTORNEY, date: '2026-12-01T09:00:00Z', paraId: CLAIM_WITH_ATTORNEY_CHANGES, deletedText: 'programmed', insertedText: 'configured', commentIds: [] },
    ]);
    expect(model.comments.map((comment) => [comment.id, comment.author, comment.text])).toEqual([
      ['0', ATTORNEY, 'Is "wind power plant" the better term here?'],
      ['1', AGENT, 'Basis: [0031].'],
    ]);
  });
});
