import type { Deleted, Inserted, ParagraphText } from './additions.js';

export const CLAIM_LIST = '(?:\\d+(?:\\s*(?:,|-|–|to|or|and|bis|und|oder|à|et|ou)\\s*\\d+)*)';
export const CLAIM_NUMBER_RE = /^\s*(?:(?:claim|anspruch|revendication)\s+)?(\d{1,3})\s*[.):](?=\s|$)/i;
const REFERENCE_RE = new RegExp(`(?<![\\p{L}\\p{M}])(?:claims?|anspruchs?|ansprüchen?|revendications?)\\s+(${CLAIM_LIST})(?!\\d)`, 'giu');
const RANGE_RE = /^(?:-|–|to|bis|à)$/i;

/** Claims that have a new number because other claims were deleted, added or moved. */
export interface BasisRenumbering {
  claims: { from: number; to: number }[];
  /** How many references, such as "claim 9" to "claim 4", name the same claim as before. */
  references: number;
  /** The `w:id` of each tracked change that only changes these numbers. */
  changeIds: string[];
}

interface Span {
  start: number;
  end: number;
}

interface NumberChanges {
  deleted: Deleted[];
  inserted: Inserted[];
}

const spanOf = (match: RegExpExecArray): Span => ({ start: match.index, end: match.index + match[0].length });

/** The changes at a number, or `null` when they also change other text. */
function changesAt(paragraph: ParagraphText, original: Span, accepted: Span): NumberChanges | null {
  const touches = (change: Span, span: Span) => change.start < span.end && change.end > span.start;
  const outside = (text: string, change: Span, span: Span) =>
    text.slice(change.start, Math.max(change.start, span.start)) + text.slice(Math.min(change.end, span.end), change.end);
  const deleted = paragraph.deleted.filter((change) => touches(change.original, original));
  const inserted = paragraph.inserted.filter((change) => touches(change, accepted));
  const before = deleted.map((change) => outside(paragraph.original, change.original, original)).join('');
  const after = inserted.map((change) => outside(paragraph.text, change, accepted)).join('');
  return before === after && /^[\s.,;:)]*$/.test(before) ? { deleted, inserted } : null;
}

/** "1 to 3 or 5" is 1, 2, 3 and 5. */
function numbersIn(list: string): number[] {
  const parts = list.match(/\d+|[^\d\s]+/gu) ?? [];
  return parts.flatMap((part, index) => {
    if (!/^\d/.test(part)) return [];
    const from = index > 1 && RANGE_RE.test(parts[index - 1]) ? Number(parts[index - 2]) + 1 : Number(part);
    return Array.from({ length: Math.min(1000, Math.max(1, Number(part) - from + 1)) }, (_, step) => from + step);
  });
}

function namesSameClaims(before: string, after: string, newNumbers: ReadonlyMap<number, number>): boolean {
  const expected = new Set(numbersIn(before).map((number) => newNumbers.get(number)));
  const actual = new Set(numbersIn(after));
  return expected.size === actual.size && [...actual].every((number) => expected.has(number));
}

/** For each claim that stays, its number before and after. */
function numberChanges(claims: readonly ParagraphText[]) {
  return claims.flatMap((paragraph) => {
    const before = CLAIM_NUMBER_RE.exec(paragraph.original);
    const after = CLAIM_NUMBER_RE.exec(paragraph.text);
    const changes = before && after && changesAt(paragraph, spanOf(before), spanOf(after));
    return changes ? [{ from: Number(before[1]), to: Number(after[1]), changes }] : [];
  });
}

/** The changes that only give claims a new number, and the references that follow the new numbers. */
export function readRenumbering(paragraphs: readonly ParagraphText[], claims: readonly ParagraphText[]): { changes: Set<Deleted | Inserted>; renumbering?: BasisRenumbering } {
  const numbers = numberChanges(claims);
  // When one number change is already accepted, two claims have the same old number: a reference to it is not clear.
  const isClear = (claim: { from: number; to: number }) => numbers.filter(({ from, to }) => from === claim.from || to === claim.to).length === 1;
  const newNumbers = new Map(numbers.filter(isClear).map(({ from, to }) => [from, to]));
  const renumbered = numbers.filter(({ from, to }) => from !== to);
  if (renumbered.length === 0) return { changes: new Set() };

  const references = paragraphs.flatMap((paragraph) => {
    const accepted = new Map([...paragraph.text.matchAll(REFERENCE_RE)].map((match) => [match.index, match]));
    return [...paragraph.original.matchAll(REFERENCE_RE)].flatMap((before) => {
      const same = paragraph.unchanged.find(({ original, length }) => before.index >= original && before.index < original + length);
      const after = same && accepted.get(before.index - same.original + same.accepted);
      if (!after || before[1] === after[1]) return [];
      const shape = (match: RegExpExecArray) => match[0].replace(/\d+/g, '#').replace(/\s+/gu, ' ');
      if (shape(before) !== shape(after) || !namesSameClaims(before[1], after[1], newNumbers)) return [];
      return changesAt(paragraph, spanOf(before), spanOf(after)) ?? [];
    });
  });
  const changes = [...renumbered.map((claim) => claim.changes), ...references].flatMap(({ deleted, inserted }) => [...deleted, ...inserted]);
  return {
    changes: new Set(changes),
    renumbering: {
      claims: renumbered.map(({ from, to }) => ({ from, to })),
      references: references.length,
      changeIds: [...new Set(changes.flatMap((change) => change.changeIds))],
    },
  };
}

export function renumberingNote({ claims, references }: BasisRenumbering): string {
  const numbers = claims.map(({ from, to }) => `${from} to ${to}`).join(', ');
  if (references === 0) return `Claims renumbered: ${numbers}.`;
  return `Claims renumbered: ${numbers}. ${references === 1 ? '1 reference follows' : `${references} references follow`} the new numbers.`;
}
