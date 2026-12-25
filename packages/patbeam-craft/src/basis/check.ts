import { parseClaims } from '../claims/parseClaims.js';
import { hashDocxText } from '../ooxml/paragraphs.js';
import type { RedlineModel } from '../ooxml/review.js';
import { readAmendments, type BasisAddition, type BasisUncompared } from './additions.js';
import { longestFound } from './find.js';
import { indexFiled, type BasisPlace, type BasisSourceText, type Match, type SourceIndex } from './source.js';
import type { BasisRenumbering } from './renumbering.js';
import { basisWords, type BasisWords } from './words.js';
import { detectBasisLanguage, tokenize, type BasisLanguage, type Token } from './tokens.js';

const MAX_PLACES = 20;
const MAX_PARTS = 6;
/** A shorter part, such as "of the", shows nothing. */
const MIN_PART_WORDS = 3;

export interface BasisSource {
  /** SHA-256 of the file when the person marked it as filed. */
  markedSha256: string;
  /** SHA-256 of the file that `text` was read from. */
  sha256: string;
  text: BasisSourceText;
}

interface BasisRow {
  claim?: number;
  paraId: string;
  /** The `w:id` of each tracked change in the row. */
  changeIds: string[];
  authors: string[];
  text: string;
}

interface BasisAdditionRow extends BasisRow {
  /**
   * The identity of the addition for a passage that the person chose. It is made from the claim
   * and the compared words, so a choice does not stay when the attorney changes the words.
   */
  key: string;
  /** `[start, end)` of the added words in the paragraph with each change accepted. */
  range: { start: number; end: number };
  /** Deleted text directly at the addition. */
  replaces: string[];
  /** The addition with the words around it: what the check compared. */
  phrase: string;
  /** The words of the phrase before and after the addition, with the space between them and the addition. */
  before: string;
  after: string;
}

export interface BasisPassage {
  /** The page of the file. Absent for a Word file. */
  sheet?: number;
  /** The place of the paragraph in a Word file, from 1. Without it, a quote in two paragraphs has no place. */
  documentParagraph?: number;
  quote: string;
}

/** The passage that the person chose for an addition with no exact words. */
export interface BasisChoice extends BasisPassage {
  key: string;
  /** SHA-256 of the source that holds the passages. For another version of the file they do not count. */
  sha256: string;
  /** The other passages, when the person chose more than one. An older PatBeam reads only the first. */
  more?: BasisPassage[];
}

/** The addition with a part of the words around it, for a phrase that is only partly in the source. */
export interface BasisPartialPhrase {
  phrase: string;
  places: BasisPlace[];
}

export type BasisItem =
  | (BasisAdditionRow & {
      result: 'same-words';
      places: (BasisPlace & {
        /** Parts in the same sentence of the source that the claim does not name. A hint, not a result. */
        alsoInSentence: { term: string; sign: string }[];
      })[];
    })
  | (BasisAdditionRow & {
      result: 'different-context';
      /** Present when the addition itself is in the source: the longest part of the phrase that is there. */
      longest?: BasisPartialPhrase;
      /**
       * Present when the addition is in the source only in parts: the longest parts first, then
       * the words that are in no part, the rarest first.
       */
      parts?: { text: string; place: BasisPlace }[];
    })
  | (BasisAdditionRow & { result: 'not-found'; missingWords: string[] })
  | (BasisAdditionRow & {
      result: 'chosen';
      /** In the order of the choice. */
      places: BasisPlace[];
    })
  | (BasisRow & {
      result: 'deletion';
      /** The full claim is deleted, so `claim` is its number before the amendment. */
      isClaimDeleted?: true;
    });

export type BasisCheckRefusal = 'source-changed' | 'source-has-no-text' | 'different-languages' | 'no-tracked-changes';

export type BasisCheckResult =
  | {
      ok: true;
      items: BasisItem[];
      /** Additions with no words to compare. They are listed, so that no addition is lost. */
      uncompared: BasisUncompared[];
      /** Claims with a new number. Changes that only follow the new numbers have no row. */
      renumbering?: BasisRenumbering;
      /** Pages of the source with no text. When there is one, "not found" means "in the text that was read". */
      unreadSheets: number[];
      /** The first page with claims from after the filing. The check did not use them. */
      laterClaimsSheet?: number;
      /** The cover page of a publication. The check did not use it. */
      coverSheet?: number;
      hasOcrText: boolean;
      language: BasisLanguage;
    }
  | { ok: false; reason: BasisCheckRefusal; languages?: { claims: BasisLanguage; source: BasisLanguage } };

function phraseText(paragraph: string, tokens: readonly Token[]): string {
  return paragraph.slice(tokens[0].start, tokens[tokens.length - 1].end).replace(/\s+/gu, ' ');
}

function contextText(paragraph: string, start: number, end: number): string {
  return paragraph.slice(start, end).replace(/\s+/gu, ' ');
}

function longestPart(item: BasisAddition, source: SourceIndex): BasisPartialPhrase | undefined {
  const { before, addition, after } = item;
  for (let size = before.length + after.length; size >= 0; size -= 1) {
    for (let right = Math.min(size, after.length); right >= 0 && size - right <= before.length; right -= 1) {
      const phrase = [...before.slice(before.length - (size - right)), ...addition, ...after.slice(0, right)];
      const matches = source.find(phrase, MAX_PLACES);
      if (matches.length > 0) return { phrase: phraseText(item.paragraphText, phrase), places: matches.map((match) => source.placeOf(match, phrase)) };
    }
  }
  return undefined;
}

const wordCount = (tokens: readonly Token[]) => tokens.filter((token) => token.kind !== 'mark').length;

/** Divides the tokens into the longest parts that the source has, and the words between them. */
function divide(tokens: readonly Token[], source: SourceIndex): { parts: Token[][]; words: Token[] } {
  const { start, end } = longestFound(source, tokens);
  const part = tokens.slice(start, end);
  if (wordCount(part) < MIN_PART_WORDS) return { parts: [], words: tokens.filter((token) => token.kind !== 'mark') };
  const left = divide(tokens.slice(0, start), source);
  const right = divide(tokens.slice(end), source);
  return { parts: [...left.parts, part, ...right.parts], words: [...left.words, ...right.words] };
}

function holdsTerm(text: readonly Token[], term: readonly Token[]): boolean {
  return text.some((_token, at) => term.every((token, index) => text[at + index]?.forms.some((form) => token.forms.includes(form))));
}

/** All claims as one text. Word can number the claims itself, and then their text has no number. */
export function numberedClaims(claims: ReadonlyMap<number, string>): string {
  return [...claims].map(([number, text]) => (/^\s*(?:\p{L}+\s+)?\d{1,3}\s*[.):]/u.test(text) ? text : `${number}. ${text}`)).join('');
}

/** The text of a claim with the text of each claim that it depends on. */
export function claimWithParents(claims: ReadonlyMap<number, string>): (claim: number) => string {
  const joined = numberedClaims(claims);
  const parents = new Map(parseClaims(joined).map((parsed) => [parsed.number, parsed.parents]));
  return (claim) => {
    const seen = new Set<number>();
    const queue = [claim];
    for (let number = queue.pop(); number !== undefined; number = queue.pop()) {
      if (seen.has(number)) continue;
      seen.add(number);
      queue.push(...(parents.get(number) ?? []));
    }
    return [...seen].map((number) => claims.get(number) ?? '').join('\n');
  };
}

/**
 * Compares each tracked addition with the application as filed. It compares words only. It does
 * not say that an amendment is allowed, and it changes nothing.
 */
export function checkBasis(model: RedlineModel, source: BasisSource, choices: readonly BasisChoice[] = []): BasisCheckResult {
  if (source.sha256 !== source.markedSha256) return { ok: false, reason: 'source-changed' };
  const sourceText = source.text.kind === 'pdf' ? source.text.pages.map((page) => page.text).join('\n') : source.text.paragraphs.join('\n');
  if (!/\p{L}/u.test(sourceText)) return { ok: false, reason: 'source-has-no-text' };
  if (model.changes.length === 0) return { ok: false, reason: 'no-tracked-changes' };

  const claimsLanguage = detectBasisLanguage(acceptedText(model));
  const sourceLanguage = detectBasisLanguage(sourceText);
  if (claimsLanguage !== 'unknown' && sourceLanguage !== 'unknown' && claimsLanguage !== sourceLanguage) {
    return { ok: false, reason: 'different-languages', languages: { claims: claimsLanguage, source: sourceLanguage } };
  }
  const language = sourceLanguage === 'unknown' ? claimsLanguage : sourceLanguage;

  const index = indexFiled(source.text, language);
  const { items, uncompared, claims, renumbering } = readAmendments(model, language);
  const textOfClaim = claimWithParents(claims);

  const unnamedParts = (item: BasisAddition, match: Match) => {
    const claimText = item.claim === undefined ? item.paragraphText : textOfClaim(item.claim);
    const claimTokens = tokenize(claimText, language);
    const claimSigns = new Set([...claimText.matchAll(/\(([^()]*)\)/g)].flatMap((group) => group[1].split(/\s*[,;]\s*/).map((sign) => sign.trim())));
    return index.partsInSentence(match).filter(({ term, sign }) => !claimSigns.has(sign) && !holdsTerm(claimTokens, tokenize(term, language)));
  };

  const keys = new Map<string, number>();
  const keyOf = (item: BasisAddition): string => {
    const words = (tokens: readonly Token[]) => tokens.map((token) => token.forms[0]).join(' ');
    const identity = [item.claim ?? '', words(item.before), words(item.addition), words(item.after)].join('\n');
    const count = keys.get(identity) ?? 0;
    keys.set(identity, count + 1);
    return hashDocxText(`${identity}\n${count}`).slice(0, 32);
  };
  const chosenPlaces = new Map(
    choices.flatMap((choice) => {
      if (choice.sha256 !== source.sha256) return [];
      const passages = [choice, ...(choice.more ?? [])];
      const places = passages.flatMap((passage) => index.placeOfQuote(passage) ?? []);
      // With one passage lost, the rest can be too little. The row is then open, so the person sees it.
      return places.length === passages.length ? [[choice.key, places] as const] : [];
    }),
  );

  const compare = (item: BasisAddition): BasisItem => {
    const phrase = [...item.before, ...item.addition, ...item.after];
    const row: BasisAdditionRow = {
      ...(item.claim === undefined ? {} : { claim: item.claim }),
      paraId: item.paraId,
      changeIds: item.changeIds,
      authors: item.authors,
      text: item.text.replace(/\s+/gu, ' '),
      key: keyOf(item),
      range: item.range,
      replaces: item.replaces,
      phrase: phraseText(item.paragraphText, phrase),
      before: contextText(item.paragraphText, phrase[0].start, item.range.start),
      after: contextText(item.paragraphText, item.range.end, phrase[phrase.length - 1].end),
    };
    const isSingleWord = phrase.filter((token) => token.kind !== 'mark').length < 2;
    const matches = isSingleWord ? [] : index.find(phrase, MAX_PLACES);
    if (matches.length > 0) {
      return { ...row, result: 'same-words', places: matches.map((match) => ({ ...index.placeOf(match, phrase), alsoInSentence: unnamedParts(item, match) })) };
    }
    const chosen = chosenPlaces.get(row.key);
    if (chosen) return { ...row, result: 'chosen', places: chosen };
    const longest = longestPart(item, index);
    if (longest) return { ...row, result: 'different-context', longest };

    const { parts, words } = divide(item.addition, index);
    const found = [...new Map(words.map((token) => [token.forms[0], token])).values()].map((token) => ({ word: item.paragraphText.slice(token.start, token.end), matches: index.find([token], 1000) }));
    const missing = found.filter(({ matches: places }) => places.length === 0);
    if (missing.length > 0) return { ...row, result: 'not-found', missingWords: missing.map(({ word }) => word) };
    return {
      ...row,
      result: 'different-context',
      parts: [
        ...[...new Map(parts.map((part) => [part.map((token) => token.forms[0]).join(' '), part])).values()]
          .sort((a, b) => wordCount(b) - wordCount(a))
          .map((part) => ({ text: phraseText(item.paragraphText, part), place: index.placeOf(index.find(part, 1)[0], part) })),
        ...found
          .sort((a, b) => a.matches.length - b.matches.length)
          .map(({ word, matches: places }) => ({ text: word, place: index.placeOf(places[0], item.addition) })),
      ].slice(0, MAX_PARTS),
    };
  };

  return {
    ok: true,
    items: items.map((item) => {
      if (item.kind === 'addition') return compare(item);
      const { kind: _kind, ...row } = item;
      return { ...row, result: 'deletion' };
    }),
    uncompared,
    ...(renumbering ? { renumbering } : {}),
    unreadSheets: index.unreadSheets,
    ...(index.laterClaimsSheet === undefined ? {} : { laterClaimsSheet: index.laterClaimsSheet }),
    ...(index.coverSheet === undefined ? {} : { coverSheet: index.coverSheet }),
    hasOcrText: index.hasOcr,
    language,
  };
}

function acceptedText(model: RedlineModel): string {
  const walk = (blocks: RedlineModel['blocks']): string =>
    blocks
      .map((block) =>
        block.kind === 'paragraph'
          ? block.runs.filter((run) => run.state !== 'del').map((run) => run.text).join('')
          : block.rows.map((row) => row.cells.map((cell) => walk(cell.blocks)).join('\n')).join('\n'),
      )
      .join('\n');
  return walk(model.blocks);
}

/** The place as the attorney reads it: `[0034], page 8`, `page 8, line 12`, `sheet 7 of the PDF`. */
export function describeBasisPlace(place: BasisPlace): string {
  return describePlaceIn(basisWords('en'), place);
}

export function describePlaceIn(words: BasisWords, place: BasisPlace): string {
  const { paragraph, printedPage, line, documentParagraph } = place;
  const names: string[] = [];
  if (paragraph !== undefined) names.push(`[${paragraph}]`);
  if (printedPage !== undefined) names.push(`${words.page} ${printedPage}`);
  if (line !== undefined && printedPage !== undefined) names.push(`${words.line} ${line}`);
  if (names.length > 0) return names.join(', ');
  return documentParagraph === undefined ? words.sheetOfPdf(place.parts[0].sheet) : words.paragraphOfWord(documentParagraph);
}
