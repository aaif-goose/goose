import { parseClaims } from '../claims/parseClaims.js';
import { hashDocxText } from '../ooxml/paragraphs.js';
import type { RedlineModel } from '../ooxml/review.js';
import { readAmendments, type BasisAddition, type BasisUncompared } from './additions.js';
import { indexSource, type BasisPlace, type BasisSourceText, type Match, type SourceIndex } from './source.js';
import { basisWords, type BasisWords } from './words.js';
import { detectBasisLanguage, tokenize, type BasisLanguage, type Token } from './tokens.js';

const MAX_PLACES = 20;
const MAX_WORD_PLACES = 6;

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

/** A passage that the person chose for an addition with no exact words. */
export interface BasisChoice {
  key: string;
  /** SHA-256 of the source that holds the passage. For another version of the file it does not count. */
  sha256: string;
  /** The page of the file. Absent for a Word file. */
  sheet?: number;
  quote: string;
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
      /** Present when only the single words are in the source, the rarest first. */
      words?: { word: string; place: BasisPlace }[];
    })
  | (BasisAdditionRow & { result: 'not-found'; missingWords: string[] })
  | (BasisAdditionRow & { result: 'chosen'; place: BasisPlace })
  | (BasisRow & { result: 'deletion' });

export type BasisCheckRefusal = 'source-changed' | 'source-has-no-text' | 'different-languages' | 'no-tracked-changes';

export type BasisCheckResult =
  | {
      ok: true;
      items: BasisItem[];
      /** Additions with no words to compare. They are listed, so that no addition is lost. */
      uncompared: BasisUncompared[];
      /** Pages of the source with no text. When there is one, "not found" means "in the text that was read". */
      unreadSheets: number[];
      /** The first page with claims from after the filing. The check did not use them. */
      laterClaimsSheet?: number;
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

function holdsTerm(text: readonly Token[], term: readonly Token[]): boolean {
  return text.some((_token, at) => term.every((token, index) => text[at + index]?.forms.some((form) => token.forms.includes(form))));
}

/** The text of a claim with the text of each claim that it depends on. */
function claimWithParents(claims: ReadonlyMap<number, string>): (claim: number) => string {
  const joined = [...claims].map(([number, text]) => (/^\s*(?:\p{L}+\s+)?\d{1,3}\s*[.):]/u.test(text) ? text : `${number}. ${text}`)).join('');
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

  const index = indexSource(source.text, language);
  const { items, uncompared, claims } = readAmendments(model, language);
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
      const place = choice.sha256 === source.sha256 ? index.placeOfQuote(choice) : undefined;
      return place ? [[choice.key, place] as const] : [];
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
    const place = chosenPlaces.get(row.key);
    if (place) return { ...row, result: 'chosen', place };
    const longest = longestPart(item, index);
    if (longest) return { ...row, result: 'different-context', longest };

    const words = new Map(item.addition.filter((token) => token.kind !== 'mark').map((token) => [token.forms[0], token]));
    const found = [...words.values()].map((token) => ({ word: item.paragraphText.slice(token.start, token.end), matches: index.find([token], 1000) }));
    const missing = found.filter(({ matches: places }) => places.length === 0);
    if (missing.length > 0) return { ...row, result: 'not-found', missingWords: missing.map(({ word }) => word) };
    return {
      ...row,
      result: 'different-context',
      words: found
        .sort((a, b) => a.matches.length - b.matches.length)
        .slice(0, MAX_WORD_PLACES)
        .map(({ word, matches: places }) => ({ word, place: index.placeOf(places[0], item.addition) })),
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
    unreadSheets: index.unreadSheets,
    ...(index.laterClaimsSheet === undefined ? {} : { laterClaimsSheet: index.laterClaimsSheet }),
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
