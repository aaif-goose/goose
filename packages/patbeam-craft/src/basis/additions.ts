import type { RedlineBlock, RedlineModel } from '../ooxml/review.js';
import { CLAIM_LIST, CLAIM_NUMBER_RE, readRenumbering, type BasisRenumbering } from './renumbering.js';
import { tokenize, toSuperscript, type BasisLanguage, type Token } from './tokens.js';

/** The words on each side of an addition that are compared with it. */
const CONTEXT_WORDS = 4;
/** A phrase with fewer words goes past the next comma: ", circular," alone shows nothing. */
const MIN_PHRASE_WORDS = 3;

export interface BasisAddition {
  kind: 'addition';
  /** Absent for text that is not in a numbered claim. */
  claim?: number;
  paraId: string;
  /** The `w:id` of each tracked change that the addition holds. */
  changeIds: string[];
  authors: string[];
  text: string;
  /** `[start, end)` of the added words in the accepted text of the paragraph. */
  range: { start: number; end: number };
  /** Deleted text directly at the addition. */
  replaces: string[];
  addition: Token[];
  before: Token[];
  after: Token[];
  /** The accepted text of the paragraph. The offsets of the tokens are in it. */
  paragraphText: string;
}

export interface BasisDeletion {
  kind: 'deletion';
  claim?: number;
  /** The full claim is deleted, so `claim` is its number before the amendment. */
  isClaimDeleted?: true;
  paraId: string;
  changeIds: string[];
  authors: string[];
  text: string;
}

/** An addition with no words to compare: a reference sign, a comma, "wherein". */
export interface BasisUncompared {
  claim?: number;
  paraId: string;
  changeIds: string[];
  text: string;
}

export interface Amendments {
  items: (BasisAddition | BasisDeletion)[];
  uncompared: BasisUncompared[];
  /** Present when claims have a new number. These changes are in no row. */
  renumbering?: BasisRenumbering;
  /** The accepted text of each claim. */
  claims: Map<number, string>;
}

type ParagraphBlock = Extract<RedlineBlock, { kind: 'paragraph' }>;

export interface Inserted {
  start: number;
  end: number;
  changeIds: string[];
  author: string;
}

export interface Deleted {
  at: number;
  /** `[start, end)` in the text before the changes. */
  original: { start: number; end: number };
  text: string;
  changeIds: string[];
  authors: string[];
}

export interface ParagraphText {
  /** With each change accepted. */
  text: string;
  /** With each change rejected. */
  original: string;
  /** Where the same text is in both. */
  unchanged: { original: number; accepted: number; length: number }[];
  inserted: Inserted[];
  deleted: Deleted[];
}

/**
 * Claim language that a description does not use. It ends a phrase, as a comma does. Without this
 * rule, "wherein the pad is made of silicone" never has the same words as "The pad is made of silicone".
 */
const CLAIM_CONNECTOR_RE = new RegExp(
  `(?<![\\p{L}\\p{M}])(?:${[
    'characteri[sz]ed\\s+(?:in\\s+that|by)',
    'wherein',
    'whereby',
    'in\\s+which',
    `(?:according\\s+to|as\\s+(?:claimed|defined|recited|set\\s+forth)\\s+in|as\\s+in|of|in|by)\\s+(?:any\\s+(?:one\\s+)?of\\s+|one\\s+of\\s+)?(?:the\\s+)?(?:(?:preceding|previous)\\s+)?claims?(?:\\s+${CLAIM_LIST})?`,
    'dadurch\\s+gekennzeichnet(?:\\s*,)?(?:\\s+dass)?',
    'wobei',
    `(?:nach|gemäß|gemäss)\\s+(?:(?:irgend)?einem\\s+(?:der|von)\\s+)?(?:(?:vorhergehenden|vorstehenden|vorangehenden)\\s+)?(?:anspruchs?|ansprüchen?)(?:\\s+${CLAIM_LIST})?`,
    "caractérisée?s?\\s+(?:en\\s+ce\\s+)?(?:que|qu(?=['’])|par)",
    '(?:dans|sur|par|pour)\\s+(?:lequel|laquelle|lesquels|lesquelles)',
    `selon\\s+(?:l['’]une\\s+(?:quelconque\\s+)?(?:des|de)\\s+)?(?:la\\s+|les\\s+)?revendications?(?:\\s+(?:précédentes|${CLAIM_LIST}))?`,
  ].join('|')})(?![\\p{L}\\p{M}\\d])`,
  'giu',
);
const LIST_CLAIM_NUMBER_RE = /^(?:(?:claim|anspruch|revendication)\s+)?(\d{1,3})\s*[.):]?$/i;
const CLAIMS_HEADING_RE = /^\s*(?:(?:amended|new|geänderte|neue|nouvelles)\s+)?(?:(?:patent)?ansprüche|claims?|revendications?(?:\s+modifiées)?)\s*:?\s*$/i;
const CONJUNCTIONS = new Set(['and', 'or', 'und', 'oder', 'sowie', 'et', 'ou']);
const COMMA = 1;
const HARD = 2;

function paragraphsOf(blocks: readonly RedlineBlock[]): ParagraphBlock[] {
  return blocks.flatMap((block) =>
    block.kind === 'paragraph' ? [block] : block.rows.flatMap((row) => row.cells.flatMap((cell) => paragraphsOf(cell.blocks))),
  );
}

function readParagraph(block: ParagraphBlock): ParagraphText {
  let text = '';
  let original = '';
  const unchanged: ParagraphText['unchanged'] = [];
  const inserted: Inserted[] = [];
  const deleted: Deleted[] = [];
  for (const run of block.runs) {
    const runText = run.verticalAlign === 'superscript' ? toSuperscript(run.text) : run.text;
    const changeId = run.changeId ?? '';
    const author = run.author ?? '';
    if (run.state === 'del') {
      const last = deleted.at(-1);
      const start = original.length;
      original += run.text;
      if (last?.at === text.length) {
        last.text += run.text;
        last.original.end = original.length;
        if (!last.changeIds.includes(changeId)) last.changeIds.push(changeId);
        if (!last.authors.includes(author)) last.authors.push(author);
      } else deleted.push({ at: text.length, original: { start, end: original.length }, text: run.text, changeIds: [changeId], authors: [author] });
      continue;
    }
    if (run.state === 'ins') inserted.push({ start: text.length, end: text.length + runText.length, changeIds: [changeId], author });
    else {
      unchanged.push({ original: original.length, accepted: text.length, length: runText.length });
      original += runText;
    }
    text += runText;
  }
  return { text, original, unchanged, inserted, deleted: deleted.filter((deletion) => deletion.text.trim()) };
}

/** For each token: 0 in a phrase, `COMMA` at a comma, `HARD` where a phrase always ends. */
function boundaries(text: string, tokens: readonly Token[]): number[] {
  const ranges = [...text.matchAll(CLAIM_CONNECTOR_RE)].map((match) => [match.index, match.index + match[0].length]);
  const number = CLAIM_NUMBER_RE.exec(text);
  if (number) ranges.push([0, number[0].length]);
  const levels = tokens.map((token) => {
    if (ranges.some(([start, end]) => token.start >= start && token.start < end)) return HARD;
    if (token.kind !== 'mark') return 0;
    if (token.forms[0] === ',') return COMMA;
    return ['.', ';', ':', '\u0000'].includes(token.forms[0]) ? HARD : 0;
  });
  const isConjunction = (index: number) => tokens[index].kind === 'word' && CONJUNCTIONS.has(tokens[index].forms[0]);
  for (let at = 0; at < tokens.length; at += 1) {
    if (levels[at] === 0 && isConjunction(at) && levels[at - 1] !== undefined && levels[at - 1] !== 0) levels[at] = levels[at - 1];
  }
  for (let at = tokens.length - 1; at >= 0; at -= 1) {
    if (levels[at] === 0 && isConjunction(at) && levels[at + 1] === HARD) levels[at] = HARD;
  }
  return levels;
}

const isWord = (token: Token) => token.kind !== 'mark';

function contextOf(tokens: readonly Token[], levels: readonly number[], first: number, last: number, stopAt: number): { from: number; to: number } {
  const reach = (start: number, step: number) => {
    let words = 0;
    let end = start;
    for (let at = start + step; at >= 0 && at < tokens.length && words < CONTEXT_WORDS && levels[at] < stopAt; at += step) {
      if (!isWord(tokens[at])) continue;
      words += 1;
      end = at;
    }
    return end;
  };
  return { from: reach(first, -1), to: reach(last, 1) };
}

/** With "(S" in the phrase, an unchanged ")" directly after it belongs to the phrase too. */
function withClosingBracket(tokens: readonly Token[], from: number, to: number): number {
  const next = tokens[to + 1];
  if (next?.forms[0] !== ')' || next.start !== tokens[to].end) return to;
  let open = 0;
  for (const token of tokens.slice(from, to + 1)) {
    if (token.forms[0] === '(') open += 1;
    else if (token.forms[0] === ')' && open > 0) open -= 1;
  }
  return open > 0 ? to + 1 : to;
}

/** Each addition and deletion of the tracked changes, in document order. */
export function readAmendments(model: RedlineModel, language: BasisLanguage): Amendments {
  const paragraphs = paragraphsOf(model.blocks).map((block) => ({ block, ...readParagraph(block) }));
  const heading = paragraphs.findIndex(({ text }) => CLAIMS_HEADING_RE.test(text));
  const { changes: numberChanges, renumbering } = readRenumbering(paragraphs, paragraphs.slice(Math.max(0, heading)));
  const claimNumberOf = ({ block, text }: { block: ParagraphBlock; text: string }) => {
    const label = block.list?.level === 0 ? LIST_CLAIM_NUMBER_RE.exec(block.list.label ?? '') : null;
    return label ?? CLAIM_NUMBER_RE.exec(text);
  };
  /** When text without a number follows, the claim is not deleted in full: its rest is now in the claim before it. */
  const endsWithClaim = (index: number) => {
    const next = paragraphs.slice(index + 1).find(({ text }) => text.trim());
    return !next || claimNumberOf(next) !== null;
  };
  const items: Amendments['items'] = [];
  const uncompared: BasisUncompared[] = [];
  const claims = new Map<number, string>();
  let claim: number | undefined;
  let deletedClaim: number | undefined;

  paragraphs.forEach((paragraph, paragraphIndex) => {
    const { block, text, original } = paragraph;
    const inserted = paragraph.inserted.filter((change) => !numberChanges.has(change));
    const deleted = paragraph.deleted.filter((change) => !numberChanges.has(change));
    const isDeleted = !text.trim() && deleted.length > 0;
    if (text.trim()) deletedClaim = undefined;
    if (paragraphIndex >= heading) {
      const number = claimNumberOf({ block, text: isDeleted ? original : text });
      if (number && isDeleted) deletedClaim = endsWithClaim(paragraphIndex) ? Number(number[1]) : undefined;
      else if (number) claim = Number(number[1]);
    }
    if (claim !== undefined) claims.set(claim, `${claims.get(claim) ?? ''}${text}\n`);
    const at = { ...(claim === undefined ? {} : { claim }), paraId: block.paraId };

    const tokens = tokenize(text, language);
    const levels = boundaries(text, tokens);
    const insertedAt = (token: Token) => inserted.filter((range) => range.start < token.end && range.end > token.start);
    const covered = new Set<Inserted>();
    const usedDeletions = new Set<Deleted>();
    const found: { order: number; item: BasisAddition | BasisDeletion }[] = [];

    let index = 0;
    while (index < tokens.length) {
      if (levels[index] !== 0 || insertedAt(tokens[index]).length === 0) {
        index += 1;
        continue;
      }
      const first = index;
      let last = index;
      while (index < tokens.length && levels[index] !== HARD && insertedAt(tokens[index]).length > 0) {
        if (levels[index] === 0) last = index;
        index += 1;
      }
      const addition = tokens.slice(first, last + 1);
      if (!addition.some(isWord)) continue;

      let { from, to } = contextOf(tokens, levels, first, last, COMMA);
      if (tokens.slice(from, to + 1).filter(isWord).length < MIN_PHRASE_WORDS) {
        ({ from, to } = contextOf(tokens, levels, first, last, HARD));
      }
      to = withClosingBracket(tokens, from, to);
      const ranges = [...new Set(addition.flatMap(insertedAt))];
      // Past a comma or "wherein" in the same insertion, a deletion is not at the added words.
      const afterBoundary = tokens[first - 1] && levels[first - 1] !== 0 ? tokens[first - 1].end : 0;
      const beforeBoundary = tokens[last + 1] && levels[last + 1] !== 0 ? tokens[last + 1].start : text.length;
      const start = Math.max(afterBoundary, Math.min(...ranges.map((range) => range.start), addition[0].start));
      const end = Math.min(beforeBoundary, Math.max(...ranges.map((range) => range.end), addition[addition.length - 1].end));
      const replaced = deleted.filter(
        (deletion) =>
          !usedDeletions.has(deletion) &&
          deletion.at >= afterBoundary &&
          deletion.at <= beforeBoundary &&
          !text.slice(deletion.at, start).trim() &&
          !text.slice(end, deletion.at).trim(),
      );
      for (const deletion of replaced) usedDeletions.add(deletion);
      for (const range of ranges) covered.add(range);
      found.push({
        order: addition[0].start,
        item: {
          kind: 'addition',
          ...at,
          changeIds: [...new Set([...ranges.flatMap((range) => range.changeIds), ...replaced.flatMap((deletion) => deletion.changeIds)])],
          authors: [...new Set(ranges.map((range) => range.author))],
          text: text.slice(addition[0].start, addition[addition.length - 1].end),
          range: { start: addition[0].start, end: addition[addition.length - 1].end },
          replaces: replaced.map((deletion) => deletion.text.trim()),
          addition,
          before: tokens.slice(from, first),
          after: tokens.slice(last + 1, to + 1),
          paragraphText: text,
        },
      });
    }

    const ofDeletedClaim = isDeleted && deletedClaim !== undefined ? { claim: deletedClaim, isClaimDeleted: true as const } : {};
    for (const deletion of deleted) {
      if (usedDeletions.has(deletion)) continue;
      found.push({
        order: deletion.at,
        item: { kind: 'deletion', ...at, ...ofDeletedClaim, changeIds: deletion.changeIds, authors: deletion.authors, text: deletion.text.trim() },
      });
    }
    items.push(...found.sort((a, b) => a.order - b.order).map(({ item }) => item));
    for (const range of inserted) {
      const rangeText = text.slice(range.start, range.end).trim();
      if (rangeText && !covered.has(range)) uncompared.push({ ...at, changeIds: range.changeIds, text: rangeText });
    }
  });
  return { items, uncompared, ...(renumbering ? { renumbering } : {}), claims };
}
