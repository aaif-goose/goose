import { diffWords } from '../ooxml/diff.js';
import { DocxFormatError } from '../ooxml/errors.js';
import { encodeXmlPart, openDocx } from '../ooxml/package.js';
import { acceptDocxChanges, type DocxReviewRefusal, type PendingDocxChange } from '../ooxml/review.js';
import { scanDocument, type ParagraphScan, type RunScan } from '../ooxml/scan.js';
import {
  applySplices,
  attribute,
  child,
  descendants,
  elements,
  escapeXmlText,
  parseXml,
  textContent,
  type Splice,
  type XmlNode,
} from '../ooxml/xml.js';
import { writeZip } from '../ooxml/zip.js';
import { checkStagedChangeGate, type FilingGateBlocker } from './gate.js';

export const PATBEAM_FILING_NAMESPACE = 'https://patbeam.app/ns/filing';
const MC_NAMESPACE = 'http://schemas.openxmlformats.org/markup-compatibility/2006';

export interface BuildFilingPairOptions {
  /** Author names treated as agent-staged changes by the gate. */
  agentAuthors?: readonly string[];
  /** Display path used in gate blocker reports when `workingDocx` fails the gate. */
  workingPath?: string;
}

export interface SelfCheckMismatch {
  direction: 'accept-vs-clean' | 'reject-vs-baseline' | 'markup-invariant';
  paragraphIndex?: number;
  expected?: string;
  actual?: string;
  message: string;
}

export type SelfCheckResult =
  | {
      ok: true;
      paragraphCount: {
        baseline: number;
        clean: number;
        markedUp: number;
      };
    }
  | {
      ok: false;
      mismatches: SelfCheckMismatch[];
      message: string;
    };

export interface FilingPairStats {
  baselineParagraphs: number;
  cleanParagraphs: number;
  markedUpParagraphs: number;
  changedParagraphs: number;
  addedParagraphs: number;
  deletedParagraphs: number;
  insertedRuns: number;
  deletedRuns: number;
}

export type BuildFilingPairResult =
  | {
      ok: true;
      cleanDocx: Uint8Array;
      markedUpDocx: Uint8Array;
      selfCheckPassed: true;
      stats: FilingPairStats;
    }
  | {
      ok: false;
      code: 'agent-changes-pending';
      blockers: FilingGateBlocker[];
      message: string;
    }
  | {
      ok: false;
      code: 'unsupported-tracked-changes';
      source: 'baseline' | 'working';
      remaining?: PendingDocxChange[];
      refusals?: DocxReviewRefusal[];
      message: string;
    }
  | {
      ok: false;
      code: 'self-check-failed';
      mismatches: SelfCheckMismatch[];
      message: string;
    };

// ECMA-376 CT_RPr element ordering so <w:strike/> and <w:u w:val="single"/>
// always land at schema-valid positions inside <w:rPr>.
const RPR_ORDER = new Map<string, number>(
  [
    'w:rStyle',
    'w:rFonts',
    'w:b',
    'w:bCs',
    'w:i',
    'w:iCs',
    'w:caps',
    'w:smallCaps',
    'w:strike',
    'w:dstrike',
    'w:outline',
    'w:shadow',
    'w:emboss',
    'w:imprint',
    'w:noProof',
    'w:snapToGrid',
    'w:vanish',
    'w:webHidden',
    'w:color',
    'w:spacing',
    'w:w',
    'w:kern',
    'w:position',
    'w:sz',
    'w:szCs',
    'w:highlight',
    'w:u',
    'w:effect',
    'w:bdr',
    'w:shd',
    'w:fitText',
    'w:vertAlign',
    'w:rtl',
    'w:cs',
    'w:em',
    'w:lang',
    'w:eastAsianLayout',
    'w:specVanish',
    'w:oMath',
  ].map((name, idx) => [name, idx]),
);

const TRACKED_ELEMENTS = new Set([
  'w:ins',
  'w:del',
  'w:moveFrom',
  'w:moveTo',
  'w:rPrChange',
  'w:pPrChange',
  'w:sectPrChange',
  'w:tblPrChange',
  'w:tblPrExChange',
  'w:tcPrChange',
  'w:trPrChange',
  'w:tblGridChange',
  'w:numberingChange',
  'w:cellIns',
  'w:cellDel',
  'w:cellMerge',
]);

const INLINE_CONTAINERS = new Set(['w:hyperlink', 'w:smartTag', 'w:customXml', 'w:dir', 'w:bdo', 'w:fldSimple']);

const PIECE_CHARS: Record<string, string> = {
  'w:tab': '\t',
  'w:br': '\n',
  'w:cr': '\n',
  'w:noBreakHyphen': '‑',
  'w:softHyphen': '­',
};

function runContent(text: string): string {
  return text
    .split(/(\t|\n)/)
    .map((part) =>
      part === '\t'
        ? '<w:tab/>'
        : part === '\n'
          ? '<w:br/>'
          : part
            ? `<w:t xml:space="preserve">${escapeXmlText(part)}</w:t>`
            : '',
    )
    .join('');
}

function isToggleOn(xml: string, rPr: XmlNode | undefined, name: string): boolean {
  const toggle = rPr && child(rPr, name);
  if (!toggle) return false;
  const val = attribute(xml, toggle, 'w:val');
  return val === undefined || !['0', 'false', 'off', 'none'].includes(val.toLowerCase());
}

function withRunMarkRPr(xml: string, rPrNode: XmlNode | undefined, mark: 'ins' | 'del'): string {
  const tagName = mark === 'ins' ? 'w:u' : 'w:strike';
  const markXml = mark === 'ins' ? '<w:u w:val="single"/>' : '<w:strike/>';
  if (!rPrNode) return `<w:rPr>${markXml}</w:rPr>`;

  const targetOrder = RPR_ORDER.get(tagName) ?? 999;
  const kept = elements(rPrNode).filter(
    (el) => el.name !== 'w:u' && el.name !== 'w:strike' && el.name !== 'w:dstrike',
  );

  const pieces: string[] = [];
  let inserted = false;
  for (const el of kept) {
    const order = RPR_ORDER.get(el.name) ?? 999;
    if (!inserted && order > targetOrder) {
      pieces.push(markXml);
      inserted = true;
    }
    pieces.push(xml.slice(el.start, el.end));
  }
  if (!inserted) pieces.push(markXml);
  return `<w:rPr>${pieces.join('')}</w:rPr>`;
}

function updatePPrWithMark(
  xml: string,
  pPrNode: XmlNode | undefined,
  mark: 'ins' | 'del',
  stripSectPr: boolean,
): string {
  if (!pPrNode) {
    return `<w:pPr>${withRunMarkRPr(xml, undefined, mark)}</w:pPr>`;
  }
  const children = elements(pPrNode).filter((el) => !(stripSectPr && el.name === 'w:sectPr'));
  const existingRPr = children.find((el) => el.name === 'w:rPr');
  const updatedRPr = withRunMarkRPr(xml, existingRPr, mark);

  const out: string[] = [];
  let placed = false;
  for (const el of children) {
    if (el === existingRPr) {
      out.push(updatedRPr);
      placed = true;
    } else {
      if (!placed && (el.name === 'w:sectPr' || el.name === 'w:pPrChange')) {
        out.push(updatedRPr);
        placed = true;
      }
      out.push(xml.slice(el.start, el.end));
    }
  }
  if (!placed) out.push(updatedRPr);
  return `<w:pPr>${out.join('')}</w:pPr>`;
}

function addAttrToOpenTag(openTag: string, attrName: string, attrValue: string): string {
  const selfClosing = openTag.endsWith('/>');
  const suffix = selfClosing ? '/>' : '>';
  const body = openTag.slice(0, openTag.length - suffix.length);
  const escapedName = attrName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const stripped = body.replace(new RegExp(`\\s+${escapedName}\\s*=\\s*(?:"[^"]*"|'[^']*')`, 'g'), '');
  return `${stripped} ${attrName}="${attrValue}"${suffix}`;
}

function ensurePbNamespaceSplice(xml: string, root: XmlNode): Splice {
  const doc = child(root, 'w:document');
  if (!doc) throw new DocxFormatError('Not a Word document: <w:document> is missing.');
  let openTag = xml.slice(doc.start, doc.openEnd);

  if (attribute(xml, doc, 'xmlns:mc') === undefined) {
    openTag = addAttrToOpenTag(openTag, 'xmlns:mc', MC_NAMESPACE);
  }
  if (attribute(xml, doc, 'xmlns:pb') === undefined) {
    openTag = addAttrToOpenTag(openTag, 'xmlns:pb', PATBEAM_FILING_NAMESPACE);
  }

  const existingIgnorable = attribute(xml, doc, 'mc:Ignorable');
  if (existingIgnorable === undefined) {
    openTag = addAttrToOpenTag(openTag, 'mc:Ignorable', 'pb');
  } else {
    const prefixes = existingIgnorable.split(/\s+/).filter(Boolean);
    if (!prefixes.includes('pb')) {
      openTag = addAttrToOpenTag(openTag, 'mc:Ignorable', [...prefixes, 'pb'].join(' '));
    }
  }

  return { start: doc.start, end: doc.openEnd, text: openTag };
}

function isInsideTable(node: XmlNode): boolean {
  let cur = node.parent;
  while (cur) {
    if (cur.name === 'w:tbl') return true;
    cur = cur.parent;
  }
  return false;
}

function enclosingTableCell(node: XmlNode): XmlNode | undefined {
  let cur = node.parent;
  while (cur) {
    if (cur.name === 'w:tc') return cur;
    cur = cur.parent;
  }
  return undefined;
}

function directChildOf(node: XmlNode, ancestor: XmlNode): XmlNode | undefined {
  let cur: XmlNode | undefined = node;
  while (cur && cur.parent !== ancestor) {
    cur = cur.parent;
  }
  return cur;
}

type ParagraphAlignmentOp =
  | { kind: 'match'; baselineIndex: number; cleanIndex: number }
  | { kind: 'delete'; baselineIndex: number }
  | { kind: 'add'; cleanIndex: number };

function lcsPairs(
  n: number,
  m: number,
  matches: (i: number, j: number) => boolean,
): [number, number][] {
  if (n === 0 || m === 0) return [];
  const width = m + 1;
  const dp = new Uint32Array((n + 1) * width);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      dp[i * width + j] = matches(i, j)
        ? dp[(i + 1) * width + (j + 1)] + 1
        : Math.max(dp[(i + 1) * width + j], dp[i * width + (j + 1)]);
    }
  }
  const pairs: [number, number][] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (matches(i, j)) {
      pairs.push([i, j]);
      i++;
      j++;
    } else if (dp[(i + 1) * width + j] >= dp[i * width + (j + 1)]) {
      i++;
    } else {
      j++;
    }
  }
  return pairs;
}

function wordSet(text: string): Set<string> {
  const words = text.toLowerCase().match(/[\p{L}\p{N}_]+/gu) ?? [];
  return new Set(words);
}

const MIN_WORD_OVERLAP = 0.3;
/** Above this many pairs of paragraphs, each paragraph is paired with the next one that is similar. */
const MAX_OVERLAP_CELLS = 4_000_000;

/** The shared words of one text with each of `others`, as a part of all their words (0 to 1). */
function wordOverlaps(others: readonly ReadonlySet<string>[]): (words: ReadonlySet<string>) => Float64Array {
  const holders = new Map<string, number[]>();
  others.forEach((words, index) => {
    for (const word of words) {
      const list = holders.get(word);
      if (list) list.push(index);
      else holders.set(word, [index]);
    }
  });
  return (words) => {
    const shared = new Float64Array(others.length);
    for (const word of words) for (const index of holders.get(word) ?? []) shared[index]++;
    return shared.map((count, index) => {
      const all = words.size + others[index].size - count;
      return all === 0 ? 1 : count / all;
    });
  };
}

export function alignParagraphs(
  baseline: readonly ParagraphScan[],
  clean: readonly ParagraphScan[],
): ParagraphAlignmentOp[] {
  const bInTable = baseline.map((p) => isInsideTable(p.node));
  const cInTable = clean.map((p) => isInsideTable(p.node));
  const bWords = baseline.map((p) => wordSet(p.baseText));
  const cWords = clean.map((p) => wordSet(p.baseText));

  const countW14 = (list: readonly ParagraphScan[]) => {
    const counts = new Map<string, number>();
    for (const p of list) {
      if (p.paraIdSource === 'w14') counts.set(p.paraId, (counts.get(p.paraId) ?? 0) + 1);
    }
    return counts;
  };
  const bW14Counts = countW14(baseline);
  const cW14Counts = countW14(clean);

  // Phase 1: anchor paragraphs sharing a unique w14:paraId in the same container kind.
  const anchors = lcsPairs(baseline.length, clean.length, (i, j) => {
    const bp = baseline[i];
    const cp = clean[j];
    return (
      bp.paraIdSource === 'w14' &&
      cp.paraIdSource === 'w14' &&
      bp.paraId === cp.paraId &&
      bW14Counts.get(bp.paraId) === 1 &&
      cW14Counts.get(cp.paraId) === 1 &&
      bInTable[i] === cInTable[j]
    );
  });

  const ops: ParagraphAlignmentOp[] = [];
  const alignGap = (bStart: number, bEnd: number, cStart: number, cEnd: number) => {
    const bLen = bEnd - bStart;
    const cLen = cEnd - cStart;
    if (bLen === 0) {
      for (let j = cStart; j < cEnd; j++) ops.push({ kind: 'add', cleanIndex: j });
      return;
    }
    if (cLen === 0) {
      for (let i = bStart; i < bEnd; i++) ops.push({ kind: 'delete', baselineIndex: i });
      return;
    }

    // Phase 2a: exact-text LCS inside the gap (preserves unchanged positional paragraphs).
    const exact = lcsPairs(bLen, cLen, (di, dj) => {
      const i = bStart + di;
      const j = cStart + dj;
      return bInTable[i] === cInTable[j] && baseline[i].baseText === clean[j].baseText;
    });

    // Paragraphs without w14:paraId: the pairs with the highest total word overlap, in order.
    // The first similar paragraph is not enough: after a deleted claim, each claim that follows
    // looks like the one before it.
    const alignSubGap = (bs: number, be: number, cs: number, ce: number) => {
      const rows = be - bs;
      const columns = ce - cs;
      const overlapsOf = wordOverlaps(cWords.slice(cs, ce));
      const overlapsAt = (i: number) =>
        overlapsOf(bWords[bs + i]).map((shared, j) => {
          const bp = baseline[bs + i];
          const cp = clean[cs + j];
          const isCandidate =
            bp.paraIdSource === 'positional' && cp.paraIdSource === 'positional' && bInTable[bs + i] === cInTable[cs + j];
          return isCandidate && shared >= MIN_WORD_OVERLAP ? shared : 0;
        });
      if (rows * columns > MAX_OVERLAP_CELLS) {
        let next = 0;
        for (let i = 0; i < rows; i++) {
          if (next < columns && overlapsAt(i)[next] > 0) ops.push({ kind: 'match', baselineIndex: bs + i, cleanIndex: cs + next++ });
          else ops.push({ kind: 'delete', baselineIndex: bs + i });
        }
        while (next < columns) ops.push({ kind: 'add', cleanIndex: cs + next++ });
        return;
      }
      const width = columns + 1;
      const overlap = new Float64Array(rows * columns);
      const best = new Float64Array((rows + 1) * width);
      for (let i = rows - 1; i >= 0; i--) {
        const overlaps = overlapsAt(i);
        for (let j = columns - 1; j >= 0; j--) {
          const shared = overlaps[j];
          overlap[i * columns + j] = shared;
          best[i * width + j] = Math.max(
            best[(i + 1) * width + j],
            best[i * width + j + 1],
            shared > 0 ? shared + best[(i + 1) * width + j + 1] : 0,
          );
        }
      }
      let i = 0;
      let j = 0;
      while (i < rows || j < columns) {
        const shared = i < rows && j < columns ? overlap[i * columns + j] : 0;
        if (shared > 0 && best[i * width + j] === shared + best[(i + 1) * width + j + 1]) {
          ops.push({ kind: 'match', baselineIndex: bs + i++, cleanIndex: cs + j++ });
        } else if (i < rows && (j === columns || best[i * width + j] === best[(i + 1) * width + j])) {
          ops.push({ kind: 'delete', baselineIndex: bs + i++ });
        } else {
          ops.push({ kind: 'add', cleanIndex: cs + j++ });
        }
      }
    };

    let bCur = bStart;
    let cCur = cStart;
    for (const [di, dj] of exact) {
      const bi = bStart + di;
      const cj = cStart + dj;
      alignSubGap(bCur, bi, cCur, cj);
      ops.push({ kind: 'match', baselineIndex: bi, cleanIndex: cj });
      bCur = bi + 1;
      cCur = cj + 1;
    }
    alignSubGap(bCur, bEnd, cCur, cEnd);
  };

  let bCursor = 0;
  let cCursor = 0;
  for (const [bi, cj] of anchors) {
    alignGap(bCursor, bi, cCursor, cj);
    ops.push({ kind: 'match', baselineIndex: bi, cleanIndex: cj });
    bCursor = bi + 1;
    cCursor = cj + 1;
  }
  alignGap(bCursor, baseline.length, cCursor, clean.length);
  return ops;
}

interface CleanHunk {
  cleanStart: number;
  cleanEnd: number;
  deletedText: string;
  insertedText: string;
}

interface MarkedRunPlan {
  run: RunScan;
  insertions: CleanHunk[];
  deletionsAt: { pos: number; text: string }[];
}

function rebuildMarkedRun(
  xml: string,
  plan: MarkedRunPlan,
  counters: { insertedRuns: number; deletedRuns: number },
): string {
  const { run, insertions } = plan;
  const pendingDeletions = [...plan.deletionsAt].sort((a, b) => a.pos - b.pos);

  const plainOpen = xml.slice(run.node.start, run.node.openEnd);
  const insOpen = addAttrToOpenTag(plainOpen, 'pb:mark', 'ins');
  const plainRPr = run.rPr ? xml.slice(run.rPr.start, run.rPr.end) : '';
  const insRPr = withRunMarkRPr(xml, run.rPr, 'ins');
  const delRPr = withRunMarkRPr(xml, run.rPr, 'del');

  let out = '';
  let current: { kind: 'plain' | 'ins'; body: string } | undefined;

  const close = () => {
    if (!current) return;
    if (current.kind === 'plain') {
      out += `${plainOpen}${plainRPr}${current.body}</w:r>`;
    } else {
      out += `${insOpen}${insRPr}${current.body}</w:r>`;
      counters.insertedRuns++;
    }
    current = undefined;
  };

  const put = (kind: 'plain' | 'ins', body: string) => {
    if (!current || current.kind !== kind) {
      close();
      current = { kind, body: '' };
    }
    current.body += body;
  };

  const flushDeletions = (pos: number) => {
    while (pendingDeletions.length > 0 && pendingDeletions[0].pos <= pos) {
      close();
      const del = pendingDeletions.shift()!;
      out += `<w:r pb:mark="del">${delRPr}${runContent(del.text)}</w:r>`;
      counters.deletedRuns++;
    }
  };

  const isInsertedAt = (pos: number): boolean =>
    insertions.some((h) => h.cleanStart <= pos && pos < h.cleanEnd);

  let pos = run.offset;
  for (const piece of run.pieces) {
    const pieceSource = xml.slice(piece.node.start, piece.node.end);
    const pieceEnd = pos + piece.text.length;

    if (piece.kind === 'marker') {
      if (current) current.body += pieceSource;
      continue;
    }
    if (piece.text.length === 0) {
      flushDeletions(pos);
      put('plain', pieceSource);
      continue;
    }
    if (piece.kind === 'char') {
      flushDeletions(pos);
      put(isInsertedAt(pos) ? 'ins' : 'plain', pieceSource);
      pos = pieceEnd;
      continue;
    }

    const cuts = new Set<number>([pieceEnd]);
    for (const h of insertions) {
      cuts.add(h.cleanStart);
      cuts.add(h.cleanEnd);
    }
    for (const del of pendingDeletions) {
      cuts.add(del.pos);
    }
    const ends = [...cuts].filter((c) => c > pos && c <= pieceEnd).sort((a, b) => a - b);

    let from = pos;
    for (const to of ends) {
      flushDeletions(from);
      const kind: 'plain' | 'ins' = isInsertedAt(from) ? 'ins' : 'plain';
      const sliceText = piece.text.slice(from - pos, to - pos);
      const pieceXml =
        kind === 'plain' && from === pos && to === pieceEnd
          ? pieceSource
          : `<w:t xml:space="preserve">${escapeXmlText(sliceText)}</w:t>`;
      put(kind, pieceXml);
      from = to;
    }
    pos = pieceEnd;
  }

  flushDeletions(pos);
  close();
  return out;
}

function buildModifiedParagraphSplices(
  cleanXml: string,
  baselinePara: ParagraphScan,
  cleanPara: ParagraphScan,
  counters: { insertedRuns: number; deletedRuns: number },
): Splice[] {
  const rawHunks = diffWords(baselinePara.baseText, cleanPara.baseText);
  if (rawHunks.length === 0) return [];

  let delta = 0;
  const cleanHunks: CleanHunk[] = rawHunks.map((h) => {
    const deletedText = baselinePara.baseText.slice(h.start, h.end);
    const cleanStart = h.start + delta;
    const cleanEnd = cleanStart + h.insert.length;
    delta += h.insert.length - (h.end - h.start);
    return { cleanStart, cleanEnd, deletedText, insertedText: h.insert };
  });

  const textRuns = cleanPara.runs.filter((r) => r.length > 0);
  const runPlans = new Map<RunScan, MarkedRunPlan>();
  const getPlan = (run: RunScan): MarkedRunPlan => {
    let plan = runPlans.get(run);
    if (!plan) {
      plan = { run, insertions: [], deletionsAt: [] };
      runPlans.set(run, plan);
    }
    return plan;
  };

  const looseDeletions: string[] = [];

  for (const hunk of cleanHunks) {
    if (hunk.cleanEnd > hunk.cleanStart) {
      const touched = textRuns.filter(
        (r) => r.offset < hunk.cleanEnd && r.offset + r.length > hunk.cleanStart,
      );
      for (const run of touched) {
        getPlan(run).insertions.push(hunk);
      }
      if (hunk.deletedText.length > 0 && touched.length > 0) {
        getPlan(touched[0]).deletionsAt.push({ pos: hunk.cleanStart, text: hunk.deletedText });
      }
    } else if (hunk.deletedText.length > 0) {
      const at = hunk.cleanStart;
      if (textRuns.length === 0) {
        looseDeletions.push(hunk.deletedText);
      } else {
        const inside = textRuns.find((r) => r.offset < at && at < r.offset + r.length);
        const before = [...textRuns].reverse().find((r) => r.offset + r.length === at);
        const anchor = inside ?? before ?? textRuns[0];
        getPlan(anchor).deletionsAt.push({ pos: at, text: hunk.deletedText });
      }
    }
  }

  const splices: Splice[] = [];
  const orderedPlans = [...runPlans.values()].sort((a, b) => a.run.node.start - b.run.node.start);
  for (const plan of orderedPlans) {
    splices.push({
      start: plan.run.node.start,
      end: plan.run.node.end,
      text: rebuildMarkedRun(cleanXml, plan, counters),
    });
  }

  if (looseDeletions.length > 0) {
    const delRPr = withRunMarkRPr(cleanXml, undefined, 'del');
    const delRunsXml = looseDeletions
      .map((text) => {
        counters.deletedRuns++;
        return `<w:r pb:mark="del">${delRPr}${runContent(text)}</w:r>`;
      })
      .join('');
    const { node } = cleanPara;
    if (node.openEnd === node.end) {
      const expandedOpen = `${cleanXml.slice(node.start, node.end - 2).trimEnd()}>`;
      splices.push({ start: node.start, end: node.end, text: `${expandedOpen}${delRunsXml}</w:p>` });
    } else {
      const insertAt = cleanPara.pPr ? cleanPara.pPr.end : node.openEnd;
      splices.push({ start: insertAt, end: insertAt, text: delRunsXml });
    }
  }

  return splices;
}

function buildAddedParagraphSplices(
  cleanXml: string,
  cleanPara: ParagraphScan,
  counters: { insertedRuns: number; deletedRuns: number },
): Splice[] {
  const { node } = cleanPara;
  if (node.openEnd === node.end) {
    // Self-closing empty added paragraph `<w:p .../>`: expand with pb:mark="ins" and underlined paragraph mark.
    const open = addAttrToOpenTag(`${cleanXml.slice(node.start, node.end - 2).trimEnd()}>`, 'pb:mark', 'ins');
    return [
      {
        start: node.start,
        end: node.end,
        text: `${open}${updatePPrWithMark(cleanXml, undefined, 'ins', false)}</w:p>`,
      },
    ];
  }

  const splices: Splice[] = [];
  const markedOpen = addAttrToOpenTag(cleanXml.slice(node.start, node.openEnd), 'pb:mark', 'ins');
  if (cleanPara.pPr) {
    splices.push({ start: node.start, end: node.openEnd, text: markedOpen });
    splices.push({
      start: cleanPara.pPr.start,
      end: cleanPara.pPr.end,
      text: updatePPrWithMark(cleanXml, cleanPara.pPr, 'ins', false),
    });
  } else {
    splices.push({
      start: node.start,
      end: node.openEnd,
      text: `${markedOpen}${updatePPrWithMark(cleanXml, undefined, 'ins', false)}`,
    });
  }

  for (const run of cleanPara.runs) {
    if (run.length === 0) continue;
    const runOpen = addAttrToOpenTag(cleanXml.slice(run.node.start, run.node.openEnd), 'pb:mark', 'ins');
    const rPr = withRunMarkRPr(cleanXml, run.rPr, 'ins');
    const body = run.pieces.map((piece) => cleanXml.slice(piece.node.start, piece.node.end)).join('');
    counters.insertedRuns++;
    splices.push({
      start: run.node.start,
      end: run.node.end,
      text: `${runOpen}${rPr}${body}</w:r>`,
    });
  }

  return splices;
}

function buildDeletedParagraphXml(
  baselineXml: string,
  baselinePara: ParagraphScan,
  cleanW14Ids: ReadonlySet<string>,
  counters: { insertedRuns: number; deletedRuns: number },
): string {
  const { node } = baselinePara;
  let rawOpen =
    node.openEnd === node.end
      ? `${baselineXml.slice(node.start, node.end - 2).trimEnd()}>`
      : baselineXml.slice(node.start, node.openEnd);

  if (baselinePara.paraIdSource === 'w14' && cleanW14Ids.has(baselinePara.paraId)) {
    rawOpen = rawOpen.replace(/\s+w14:paraId\s*=\s*(?:"[^"]*"|'[^']*')/g, '');
  }
  const openTag = addAttrToOpenTag(rawOpen, 'pb:mark', 'del');
  const pPrXml = updatePPrWithMark(baselineXml, baselinePara.pPr, 'del', true);

  const runsXml = baselinePara.runs
    .filter((run) => run.text.length > 0)
    .map((run) => {
      counters.deletedRuns++;
      const delRPr = withRunMarkRPr(baselineXml, run.rPr, 'del');
      return `<w:r pb:mark="del">${delRPr}${runContent(run.text)}</w:r>`;
    })
    .join('');

  return `${openTag}${pPrXml}${runsXml}</w:p>`;
}

function findDeletedParagraphInsertOffset(
  bodyNode: XmlNode,
  prevCleanPara: ParagraphScan | undefined,
  nextCleanPara: ParagraphScan | undefined,
  baselineWasInTable: boolean,
): number {
  // If the deleted paragraph was in a table cell and both neighbors live in the same cell,
  // place it inside that cell.
  if (baselineWasInTable) {
    const prevCell = prevCleanPara ? enclosingTableCell(prevCleanPara.node) : undefined;
    const nextCell = nextCleanPara ? enclosingTableCell(nextCleanPara.node) : undefined;
    if (prevCell && nextCell && prevCell === nextCell && prevCleanPara) {
      return prevCleanPara.node.end;
    }
    if (prevCell && prevCleanPara && (!nextCleanPara || !nextCell)) {
      return prevCleanPara.node.end;
    }
    if (nextCell && nextCleanPara && (!prevCleanPara || !prevCell)) {
      return nextCleanPara.node.start;
    }
  }

  // Otherwise insert at the exact logical position directly inside <w:body>.
  if (prevCleanPara) {
    const bodyChild = directChildOf(prevCleanPara.node, bodyNode);
    if (bodyChild) return bodyChild.end;
  }
  if (nextCleanPara) {
    const bodyChild = directChildOf(nextCleanPara.node, bodyNode);
    if (bodyChild) return bodyChild.start;
  }

  // Fallback for an empty clean body: insert right before trailing <w:sectPr> if present.
  const sectPr = child(bodyNode, 'w:sectPr');
  return sectPr ? sectPr.start : bodyNode.closeStart;
}

// ---------------------------------------------------------------------------------------------
// Independent OOXML reader for self-check & marked-up text extraction.
// Reads `word/document.xml` directly via `parseXml` without sharing builder/diff code.
// ---------------------------------------------------------------------------------------------

interface ParsedMarkedUpParagraph {
  paraMark: 'ins' | 'del' | undefined;
  fullText: string;
  acceptedText: string;
  rejectedText: string;
  hasParaStrike: boolean;
  hasParaUnderline: boolean;
}

interface ParsedMarkedUpDoc {
  usesPbMarks: boolean;
  trackedElements: string[];
  markupErrors: string[];
  paragraphs: ParsedMarkedUpParagraph[];
}

function extractRunTextIndependent(xml: string, runNode: XmlNode): string {
  let out = '';
  for (const piece of elements(runNode)) {
    if (piece.name === 'w:t') {
      out += textContent(xml, piece);
    } else if (piece.name in PIECE_CHARS) {
      out += PIECE_CHARS[piece.name];
    }
  }
  return out;
}

function* structuralChildrenIndependent(container: XmlNode): Generator<XmlNode> {
  for (const el of elements(container)) {
    if (el.name === 'w:sdt') {
      const content = child(el, 'w:sdtContent');
      if (content) yield* structuralChildrenIndependent(content);
    } else if (el.name === 'w:customXml') {
      yield* structuralChildrenIndependent(el);
    } else {
      yield el;
    }
  }
}

function* walkBodyParagraphsIndependent(container: XmlNode): Generator<XmlNode> {
  for (const el of structuralChildrenIndependent(container)) {
    if (el.name === 'w:p') {
      yield el;
    } else if (el.name === 'w:tbl') {
      for (const row of structuralChildrenIndependent(el)) {
        if (row.name !== 'w:tr') continue;
        for (const cell of structuralChildrenIndependent(row)) {
          if (cell.name === 'w:tc') yield* walkBodyParagraphsIndependent(cell);
        }
      }
    }
  }
}

function parseDocxIndependent(docxBytes: Uint8Array): ParsedMarkedUpDoc {
  const pkg = openDocx(docxBytes);
  const xml = pkg.documentXml;
  const root = parseXml(xml);
  const docNode = child(root, 'w:document');
  const bodyNode = docNode && child(docNode, 'w:body');
  if (!docNode || !bodyNode) {
    throw new DocxFormatError('Not a Word document: <w:document> or <w:body> is missing.');
  }

  const usesPbMarks = attribute(xml, docNode, 'xmlns:pb') !== undefined;
  const trackedElements: string[] = [];
  for (const node of descendants(root)) {
    if (TRACKED_ELEMENTS.has(node.name)) {
      trackedElements.push(node.name);
    }
  }

  const markupErrors: string[] = [];
  const paragraphs: ParsedMarkedUpParagraph[] = [];

  let pIdx = 0;
  for (const pNode of walkBodyParagraphsIndependent(bodyNode)) {
    const rawParaMark = attribute(xml, pNode, 'pb:mark');
    let paraMark: 'ins' | 'del' | undefined;
    if (rawParaMark === 'ins' || rawParaMark === 'del') {
      paraMark = rawParaMark;
    } else if (rawParaMark !== undefined) {
      markupErrors.push(`Paragraph ${pIdx + 1} has invalid pb:mark="${rawParaMark}".`);
    }

    const pPr = child(pNode, 'w:pPr');
    const pRPr = pPr && child(pPr, 'w:rPr');
    const hasParaStrike = isToggleOn(xml, pRPr, 'w:strike');
    const hasParaUnderline = isToggleOn(xml, pRPr, 'w:u');

    let fullText = '';
    let acceptedText = '';
    let rejectedText = '';

    const walkInline = (parent: XmlNode) => {
      for (const el of elements(parent)) {
        if (el.name === 'w:r') {
          const rPr = child(el, 'w:rPr');
          const text = extractRunTextIndependent(xml, el);
          const hasUnderline = isToggleOn(xml, rPr, 'w:u');
          const hasStrike = isToggleOn(xml, rPr, 'w:strike');
          const rawRunMark = attribute(xml, el, 'pb:mark');

          let kind: 'plain' | 'ins' | 'del';
          if (rawRunMark === 'ins') {
            if (text.length > 0 && (!hasUnderline || hasStrike)) {
              markupErrors.push(
                `Paragraph ${pIdx + 1}: inserted run "${text}" must have underline enabled and strikethrough disabled.`,
              );
            }
            kind = 'ins';
          } else if (rawRunMark === 'del') {
            if (text.length > 0 && (!hasStrike || hasUnderline)) {
              markupErrors.push(
                `Paragraph ${pIdx + 1}: deleted run "${text}" must have strikethrough enabled and underline disabled.`,
              );
            }
            kind = 'del';
          } else if (rawRunMark !== undefined) {
            markupErrors.push(`Paragraph ${pIdx + 1}: run has invalid pb:mark="${rawRunMark}".`);
            kind = 'plain';
          } else if (usesPbMarks) {
            kind = 'plain';
          } else if (hasStrike) {
            kind = 'del';
          } else if (hasUnderline) {
            kind = 'ins';
          } else {
            kind = 'plain';
          }

          fullText += text;
          if (kind !== 'del') acceptedText += text;
          if (kind !== 'ins') rejectedText += text;
        } else if (el.name === 'w:sdt') {
          const content = child(el, 'w:sdtContent');
          if (content) walkInline(content);
        } else if (INLINE_CONTAINERS.has(el.name)) {
          walkInline(el);
        }
      }
    };
    walkInline(pNode);

    paragraphs.push({
      paraMark,
      fullText,
      acceptedText,
      rejectedText,
      hasParaStrike,
      hasParaUnderline,
    });
    pIdx++;
  }

  return { usesPbMarks, trackedElements, markupErrors, paragraphs };
}

function isDeletedParagraph(p: ParsedMarkedUpParagraph, usesPbMarks: boolean): boolean {
  if (p.paraMark === 'del') return true;
  if (p.paraMark === 'ins') return false;
  return !usesPbMarks && p.hasParaStrike && p.acceptedText === '';
}

function isAddedParagraph(p: ParsedMarkedUpParagraph, usesPbMarks: boolean): boolean {
  if (p.paraMark === 'ins') return true;
  if (p.paraMark === 'del') return false;
  return !usesPbMarks && p.hasParaUnderline && p.rejectedText === '';
}

/**
 * Extracts the paragraph texts that result from accepting all EPO filing marks
 * in `markedUpDocx` (keeps plain and underlined insertion runs; drops struck-through
 * deletion runs and deleted paragraphs).
 */
export function extractAcceptedTextFromMarkedUp(markedUpDocx: Uint8Array): string[] {
  const parsed = parseDocxIndependent(markedUpDocx);
  return parsed.paragraphs
    .filter((p) => !isDeletedParagraph(p, parsed.usesPbMarks))
    .map((p) => p.acceptedText);
}

/**
 * Extracts the paragraph texts that result from rejecting all EPO filing marks
 * in `markedUpDocx` (keeps plain and struck-through deletion runs; drops underlined
 * insertion runs and added paragraphs).
 */
export function extractRejectedTextFromMarkedUp(markedUpDocx: Uint8Array): string[] {
  const parsed = parseDocxIndependent(markedUpDocx);
  return parsed.paragraphs
    .filter((p) => !isAddedParagraph(p, parsed.usesPbMarks))
    .map((p) => p.rejectedText);
}

/**
 * Mandatory T 0353/18 self-check for an EPO filing pair.
 *
 * Independently parses `baselineCleanDocx`, `cleanDocx`, and `markedUpDocx` and verifies:
 * 1. Zero Word tracked changes remain in `cleanDocx` or `markedUpDocx`.
 * 2. Every EPO insertion mark has explicit `<w:u>` and every deletion mark has explicit `<w:strike/>`.
 * 3. Accepting all marks of `markedUpDocx` equals `cleanDocx` paragraph-for-paragraph, character-for-character.
 * 4. Rejecting all marks of `markedUpDocx` equals `baselineCleanDocx` paragraph-for-paragraph, character-for-character.
 */
export function selfCheckMarkedUpPair(
  baselineCleanDocx: Uint8Array,
  cleanDocx: Uint8Array,
  markedUpDocx: Uint8Array,
): SelfCheckResult {
  const baselineParsed = parseDocxIndependent(baselineCleanDocx);
  const cleanParsed = parseDocxIndependent(cleanDocx);
  const markedUpParsed = parseDocxIndependent(markedUpDocx);

  const mismatches: SelfCheckMismatch[] = [];

  if (baselineParsed.trackedElements.length > 0) {
    mismatches.push({
      direction: 'markup-invariant',
      message: `Baseline clean copy still contains ${baselineParsed.trackedElements.length} Word tracked change element(s) (${baselineParsed.trackedElements[0]}).`,
    });
  }
  if (cleanParsed.trackedElements.length > 0) {
    mismatches.push({
      direction: 'markup-invariant',
      message: `Clean copy still contains ${cleanParsed.trackedElements.length} Word tracked change element(s) (${cleanParsed.trackedElements[0]}).`,
    });
  }
  if (markedUpParsed.trackedElements.length > 0) {
    mismatches.push({
      direction: 'markup-invariant',
      message: `Marked-up copy contains ${markedUpParsed.trackedElements.length} Word tracked change element(s) (${markedUpParsed.trackedElements[0]}). EPO Rule 50(1) marks must be explicit underline/strikethrough.`,
    });
  }
  for (const err of markedUpParsed.markupErrors) {
    mismatches.push({ direction: 'markup-invariant', message: err });
  }

  const expectedCleanTexts = cleanParsed.paragraphs.map((p) => p.fullText);
  const expectedBaselineTexts = baselineParsed.paragraphs.map((p) => p.fullText);

  const acceptedTexts = markedUpParsed.paragraphs
    .filter((p) => !isDeletedParagraph(p, markedUpParsed.usesPbMarks))
    .map((p) => p.acceptedText);
  const rejectedTexts = markedUpParsed.paragraphs
    .filter((p) => !isAddedParagraph(p, markedUpParsed.usesPbMarks))
    .map((p) => p.rejectedText);

  if (acceptedTexts.length !== expectedCleanTexts.length) {
    mismatches.push({
      direction: 'accept-vs-clean',
      message: `Paragraph count mismatch after accepting marks: expected ${expectedCleanTexts.length} (clean), got ${acceptedTexts.length} (marked-up).`,
    });
  } else {
    for (let i = 0; i < expectedCleanTexts.length; i++) {
      if (acceptedTexts[i] !== expectedCleanTexts[i]) {
        mismatches.push({
          direction: 'accept-vs-clean',
          paragraphIndex: i + 1,
          expected: expectedCleanTexts[i],
          actual: acceptedTexts[i],
          message: `Paragraph ${i + 1}: accepting marks does not match clean copy character-for-character.`,
        });
      }
    }
  }

  if (rejectedTexts.length !== expectedBaselineTexts.length) {
    mismatches.push({
      direction: 'reject-vs-baseline',
      message: `Paragraph count mismatch after rejecting marks: expected ${expectedBaselineTexts.length} (baseline), got ${rejectedTexts.length} (marked-up).`,
    });
  } else {
    for (let i = 0; i < expectedBaselineTexts.length; i++) {
      if (rejectedTexts[i] !== expectedBaselineTexts[i]) {
        mismatches.push({
          direction: 'reject-vs-baseline',
          paragraphIndex: i + 1,
          expected: expectedBaselineTexts[i],
          actual: rejectedTexts[i],
          message: `Paragraph ${i + 1}: rejecting marks does not match baseline character-for-character.`,
        });
      }
    }
  }

  if (mismatches.length > 0) {
    return {
      ok: false,
      mismatches,
      message: `Filing pair self-check failed (${mismatches.length} mismatch${mismatches.length === 1 ? '' : 'es'}): ${mismatches[0].message}`,
    };
  }

  return {
    ok: true,
    paragraphCount: {
      baseline: baselineParsed.paragraphs.length,
      clean: cleanParsed.paragraphs.length,
      markedUp: markedUpParsed.paragraphs.length,
    },
  };
}

function produceCleanCopy(
  docxBytes: Uint8Array,
  source: 'baseline' | 'working',
):
  | { ok: true; docx: Uint8Array }
  | {
      ok: false;
      code: 'unsupported-tracked-changes';
      source: 'baseline' | 'working';
      remaining?: PendingDocxChange[];
      refusals?: DocxReviewRefusal[];
      message: string;
    } {
  const accepted = acceptDocxChanges(docxBytes, 'all', { removeAttachedComments: false });
  if (!accepted.ok) {
    return {
      ok: false,
      code: 'unsupported-tracked-changes',
      source,
      refusals: accepted.refusals,
      message: `Cannot build clean ${source} copy: ${accepted.refusals[0]?.message ?? 'some tracked changes could not be accepted automatically. Resolve them in Word first.'}`,
    };
  }
  if (accepted.remaining.length > 0) {
    const first = accepted.remaining[0];
    return {
      ok: false,
      code: 'unsupported-tracked-changes',
      source,
      remaining: accepted.remaining,
      message: `Cannot build clean ${source} copy: ${accepted.remaining.length} non-text tracked change${accepted.remaining.length === 1 ? '' : 's'} (e.g. ${first.element} by ${first.author || 'unknown'}) remain. Please accept or reject them in Word before building the filing pair.`,
    };
  }

  // Independent verification that zero tracked changes remain in the clean copy.
  const verifyScan = scanDocument(openDocx(accepted.docx).documentXml);
  if (verifyScan.revisions.length > 0) {
    return {
      ok: false,
      code: 'unsupported-tracked-changes',
      source,
      message: `Clean ${source} copy still contains ${verifyScan.revisions.length} unresolved tracked change(s). Please resolve them in Word first.`,
    };
  }

  return { ok: true, docx: accepted.docx };
}

/**
 * Builds an EPO Rule 50(1) filing pair (`cleanDocx` + `markedUpDocx`) from a
 * baseline document and the attorney's working document.
 *
 * Guarantees:
 * 1. Refuses immediately if `workingDocx` still has ANY pending agent-authored tracked change.
 * 2. Refuses cleanly if either document has non-text tracked changes (`other`) that Word must resolve.
 * 3. Writes explicit `<w:u w:val="single"/>` insertions and `<w:strike/>` deletions in `markedUpDocx`
 *    (never Word `<w:ins>`/`<w:del>` tracked changes).
 * 4. Runs `selfCheckMarkedUpPair` before returning — if self-check fails for any reason, refuses
 *    and never outputs a pair.
 */
export function buildFilingPair(
  baselineDocx: Uint8Array,
  workingDocx: Uint8Array,
  options: BuildFilingPairOptions = {},
): BuildFilingPairResult {
  // 1. Staged-change gate on working document bytes.
  const gate = checkStagedChangeGate(
    [{ path: options.workingPath ?? 'working.docx', docxBytes: workingDocx }],
    { agentAuthors: options.agentAuthors },
  );
  if (!gate.allowed) {
    return {
      ok: false,
      code: 'agent-changes-pending',
      blockers: gate.blockers,
      message: `Cannot build filing pair: ${gate.blockers.length} pending agent-authored staged change${gate.blockers.length === 1 ? '' : 's'} must be accepted or rejected first.`,
    };
  }

  // 2. Produce clean working copy and clean baseline copy.
  const cleanWorkingResult = produceCleanCopy(workingDocx, 'working');
  if (!cleanWorkingResult.ok) return cleanWorkingResult;
  const cleanBaselineResult = produceCleanCopy(baselineDocx, 'baseline');
  if (!cleanBaselineResult.ok) return cleanBaselineResult;

  const cleanDocx = cleanWorkingResult.docx;
  const baselineCleanDocx = cleanBaselineResult.docx;

  // 3. Build marked-up copy by surgically patching cleanDocx's word/document.xml.
  const baselinePkg = openDocx(baselineCleanDocx);
  const cleanPkg = openDocx(cleanDocx);
  const baselineScan = scanDocument(baselinePkg.documentXml);
  const cleanScan = scanDocument(cleanPkg.documentXml);

  const cleanDocNode = child(cleanScan.root, 'w:document');
  const cleanBodyNode = cleanDocNode && child(cleanDocNode, 'w:body');
  if (!cleanDocNode || !cleanBodyNode) {
    throw new DocxFormatError('Not a Word document: <w:document> or <w:body> is missing.');
  }

  const ops = alignParagraphs(baselineScan.paragraphs, cleanScan.paragraphs);
  const cleanW14Ids = new Set(
    cleanScan.paragraphs.filter((p) => p.paraIdSource === 'w14').map((p) => p.paraId),
  );

  const splices: Splice[] = [ensurePbNamespaceSplice(cleanPkg.documentXml, cleanScan.root)];
  const insertionsByOffset = new Map<number, string[]>();
  const addInsertionAt = (offset: number, xmlFragment: string) => {
    let bucket = insertionsByOffset.get(offset);
    if (!bucket) {
      bucket = [];
      insertionsByOffset.set(offset, bucket);
    }
    bucket.push(xmlFragment);
  };

  const counters = { insertedRuns: 0, deletedRuns: 0 };
  let changedParagraphs = 0;
  let addedParagraphs = 0;
  let deletedParagraphs = 0;

  // Precompute nearest preceding and following clean paragraph index for every op index.
  const prevCleanAt: (number | undefined)[] = new Array(ops.length);
  let lastClean: number | undefined;
  for (let k = 0; k < ops.length; k++) {
    prevCleanAt[k] = lastClean;
    const op = ops[k];
    if (op.kind === 'match' || op.kind === 'add') lastClean = op.cleanIndex;
  }
  const nextCleanAt: (number | undefined)[] = new Array(ops.length);
  let upcomingClean: number | undefined;
  for (let k = ops.length - 1; k >= 0; k--) {
    nextCleanAt[k] = upcomingClean;
    const op = ops[k];
    if (op.kind === 'match' || op.kind === 'add') upcomingClean = op.cleanIndex;
  }

  for (let k = 0; k < ops.length; k++) {
    const op = ops[k];
    if (op.kind === 'match') {
      const bPara = baselineScan.paragraphs[op.baselineIndex];
      const cPara = cleanScan.paragraphs[op.cleanIndex];
      if (bPara.baseText !== cPara.baseText) {
        changedParagraphs++;
        splices.push(...buildModifiedParagraphSplices(cleanPkg.documentXml, bPara, cPara, counters));
      }
    } else if (op.kind === 'add') {
      addedParagraphs++;
      const cPara = cleanScan.paragraphs[op.cleanIndex];
      splices.push(...buildAddedParagraphSplices(cleanPkg.documentXml, cPara, counters));
    } else {
      deletedParagraphs++;
      const bPara = baselineScan.paragraphs[op.baselineIndex];
      const prevClean = prevCleanAt[k] !== undefined ? cleanScan.paragraphs[prevCleanAt[k]!] : undefined;
      const nextClean = nextCleanAt[k] !== undefined ? cleanScan.paragraphs[nextCleanAt[k]!] : undefined;
      const offset = findDeletedParagraphInsertOffset(
        cleanBodyNode,
        prevClean,
        nextClean,
        isInsideTable(bPara.node),
      );
      addInsertionAt(offset, buildDeletedParagraphXml(baselinePkg.documentXml, bPara, cleanW14Ids, counters));
    }
  }

  for (const [offset, fragments] of insertionsByOffset) {
    splices.push({ start: offset, end: offset, text: fragments.join('') });
  }

  const markedUpXml = applySplices(cleanPkg.documentXml, splices);
  const changedParts = new Map<string, Uint8Array>([[cleanPkg.documentPath, encodeXmlPart(markedUpXml)]]);
  const markedUpDocx = writeZip(cleanPkg.zip, changedParts);

  // 4. Mandatory self-check before returning anything.
  const selfCheck = selfCheckMarkedUpPair(baselineCleanDocx, cleanDocx, markedUpDocx);
  if (!selfCheck.ok) {
    return {
      ok: false,
      code: 'self-check-failed',
      mismatches: selfCheck.mismatches,
      message: selfCheck.message,
    };
  }

  return {
    ok: true,
    cleanDocx,
    markedUpDocx,
    selfCheckPassed: true,
    stats: {
      baselineParagraphs: selfCheck.paragraphCount.baseline,
      cleanParagraphs: selfCheck.paragraphCount.clean,
      markedUpParagraphs: selfCheck.paragraphCount.markedUp,
      changedParagraphs,
      addedParagraphs,
      deletedParagraphs,
      insertedRuns: counters.insertedRuns,
      deletedRuns: counters.deletedRuns,
    },
  };
}
