import { extractReferenceNumerals } from '../citations/parseCitations.js';
import { buildRedlineModel, type RedlineBlock } from '../ooxml/review.js';
import { BARRIER, joinedSpellings, tokenize, type BasisLanguage, type Token } from './tokens.js';

/** One page of the PDF as filed. `text` has a line feed at each line end, as `patbeam-mcp` builds it. */
export interface BasisSourcePage {
  /** The page of the file, from 1. It is not the printed page number. */
  sheet: number;
  text: string;
  fromOcr?: boolean;
}

export type BasisSourceText =
  | { kind: 'pdf'; pages: BasisSourcePage[] }
  | {
      kind: 'docx';
      /** The paragraphs of the Word file, with the list number that Word shows. */
      paragraphs: string[];
    };

export interface BasisPlacePart {
  /** Absent for a Word file. */
  sheet?: number;
  /** The words of the source, with each run of white space as one space. */
  quote: string;
  /**
   * The quote for a letter, when it is different: no margin numbers, and no hyphen where only the
   * line end divides a word. A word with no proof of its spelling stays as printed.
   */
  reading?: string;
  /** The text before and after the quote. With it, a reader finds the correct one of equal quotes. */
  prefix?: string;
  suffix?: string;
}

const CONTEXT_CHARS = 64;

/** Where a passage is. A number that is not certain is absent. */
export interface BasisPlace {
  /** The printed paragraph number, for example `0034`. */
  paragraph?: string;
  /** The printed page number of the first part. */
  printedPage?: number;
  /** The line of the printed page. Only when the page prints line numbers. */
  line?: number;
  /** The place of the paragraph in a Word file, from 1. */
  documentParagraph?: number;
  /** One part for each page that the passage is on. */
  parts: BasisPlacePart[];
  fromOcr: boolean;
}

export interface Match {
  /** `[first, last]` in the tokens of the source. */
  first: number;
  last: number;
}

interface Line {
  start: number;
  end: number;
  text: string;
}

interface IndexedPage {
  sheet?: number;
  text: string;
  lines: Line[];
  fromOcr: boolean;
  printedPage?: number;
  /** The line indexes that hold a page number or a running title. */
  furniture: Set<number>;
  /** Offsets of the line numbers in the margin. */
  margin: Set<number>;
  /** The printed line number by line index, where two margin numbers prove it. */
  lineNumbers: Map<number, number>;
}

interface ParagraphMark {
  token: number;
  page: number;
  number?: string;
}

export interface SourceIndex {
  tokens: Token[];
  language: BasisLanguage;
  unreadSheets: number[];
  /** The first page with claims from after the filing, when the file has them. They are not in the index. */
  laterClaimsSheet?: number;
  hasOcr: boolean;
  /** The text of each page, or of each paragraph of a Word file, without the claims from after the filing. */
  filedPages: { sheet?: number; text: string }[];
  find(phrase: readonly Token[], limit?: number): Match[];
  /** The words of the phrase show how to join a word that a line end divides. */
  placeOf(match: Match, phrase: readonly Token[]): BasisPlace;
  /** The place of words that the person selected, or `undefined` when they are not in the source. */
  placeOfQuote(selected: { sheet?: number; quote: string }): BasisPlace | undefined;
  /** The parts with a reference sign in the sentence of the match. */
  partsInSentence(match: Match): { term: string; sign: string }[];
}

const PAGE_NUMBER_RE = /^[\s\-–—]*(?:(?:page|seite|p\.|s\.)\s*)?(\d{1,4})(?:\s*(?:\/|of|von|sur)\s*\d{1,4})?[\s\-–—]*$/i;
const PART_HEADING_RE =
  /^\s*(?:(?:what|that which) is claimed(?: is)?|we claim|i claim|claims?|(?:patent)?ansprüche|(?:patent)?anspruch|revendications?|abstract|zusammenfassung|abrégé)\s*[.:]?\s*$/i;
/**
 * An A1 or a WO publication can print claims from after the filing (Rule 137(2) EPC, Article 19
 * PCT) below the claims as filed. They are not a basis. The heading can go over a line end.
 */
const LATER_CLAIMS_RE =
  /^[ \t]*(?:(?:Amended|AMENDED)\s+(?:claims|CLAIMS)|(?:Geänderte|GEÄNDERTE)\s+(?:(?:Patent)?[Aa]nsprüche|(?:PATENT)?ANSPRÜCHE)|(?:Revendications|REVENDICATIONS)\s+(?:modifiées|MODIFIÉES))\s+(?:[^.]{0,60}?\b(?:[Rr]ule|[Rr]egel|[Rr]ègle)\s+(?:137|86)\b|received\s+by\s+the\s+International\s+Bureau|beim\s+Internationalen\s+Büro\s+eingegangen|reçues\s+par\s+le\s+Bureau\s+international)/mu;
/**
 * The cover page gives each field a code, for example "(43) Date of publication". It looks like a
 * reference sign after the last word of the field before it. The abstract is the last field, and
 * a number in parentheses at the start of its lines can be a real reference sign.
 */
const FIELD_CODE_RE = /^[ \t]*\(\d{2}\)/gm;
const ABSTRACT_CODE_RE = /^[ \t]*\(57\)/m;
const MIN_FIELD_CODES = 4;
const PARAGRAPH_AT_LINE_START_RE = /^\s*\[(\d{3,5})\]/;

/** After a number, these words show that the number is complete, and is not "20 to 40" or "20 kg". */
const AFTER_NUMBER = new Set([
  ...['and', 'or', 'is', 'are', 'was', 'were', 'has', 'have', 'by', 'on', 'at', 'with', 'for', 'which', 'that', 'when', 'as', 'of', 'from', 'can', 'may'],
  ...['und', 'oder', 'ist', 'sind', 'hat', 'mit', 'bei', 'für', 'auf', 'von', 'an', 'kann', 'durch', 'aus', 'im'],
  ...['et', 'ou', 'est', 'sont', 'par', 'dans', 'sur', 'avec', 'pour', 'qui', 'de', 'du', 'peut'],
]);
const NUMBER_PREFIXES = new Set(['-', '±', '+', '<', '>', '≤', '≥', '~', '≈', '/']);

/** The text with a paragraph end in place of each field code. The length stays, so each offset is correct. */
function withoutFieldCodes(text: string): string {
  const abstract = ABSTRACT_CODE_RE.exec(text);
  if (!abstract) return text;
  const end = abstract.index + abstract[0].length;
  const fields = text.slice(0, end);
  if ((fields.match(FIELD_CODE_RE) ?? []).length < MIN_FIELD_CODES) return text;
  return fields.replace(FIELD_CODE_RE, (code) => '\n\n'.padEnd(code.length)) + text.slice(end);
}

function linesOf(text: string): Line[] {
  const lines: Line[] = [];
  let start = 0;
  for (const part of text.split('\n')) {
    lines.push({ start, end: start + part.length, text: part });
    start += part.length + 1;
  }
  return lines;
}

/** The first two and the last two lines with text: where page numbers and running titles are. */
function edgeLines(page: IndexedPage): number[] {
  const filled = page.lines.flatMap((line, index) => (line.text.trim() ? [index] : []));
  return [...new Set([...filled.slice(0, 2), ...filled.slice(-2)])];
}

function findFurniture(pages: IndexedPage[]): void {
  const offsets = new Map<number, Set<number>>();
  const titles = new Map<string, Set<IndexedPage>>();
  const titleOf = (line: Line) => line.text.trim().replace(/\d+/g, '#').replace(/\s+/g, ' ');
  for (const page of pages) {
    for (const index of edgeLines(page)) {
      const number = PAGE_NUMBER_RE.exec(page.lines[index].text);
      if (number && page.sheet !== undefined) {
        const offset = Number(number[1]) - page.sheet;
        offsets.set(offset, (offsets.get(offset) ?? new Set()).add(page.sheet));
      }
      const title = titleOf(page.lines[index]);
      if (/\p{L}/u.test(title)) titles.set(title, (titles.get(title) ?? new Set()).add(page));
    }
  }
  for (const page of pages) {
    const numbered = edgeLines(page).flatMap((index) => {
      const number = PAGE_NUMBER_RE.exec(page.lines[index].text);
      if (!number || page.sheet === undefined) return [];
      const support = offsets.get(Number(number[1]) - page.sheet)?.size ?? 0;
      return support >= 2 ? [{ index, value: Number(number[1]), support }] : [];
    });
    numbered.sort((a, b) => b.support - a.support);
    if (numbered.length === 1 || (numbered.length > 1 && numbered[0].support > numbered[1].support)) {
      page.printedPage = numbered[0].value;
      page.furniture.add(numbered[0].index);
    }
    for (const index of edgeLines(page)) {
      if ((titles.get(titleOf(page.lines[index]))?.size ?? 0) >= 3) page.furniture.add(index);
    }
  }
}

/** Line numbers are 5, 10, 15 … down the page. A single "5" at a line start is text. */
function findMarginNumbers(page: IndexedPage): void {
  const found: { index: number; value: number; offset: number; isAlone: boolean }[] = [];
  page.lines.forEach((line, index) => {
    const match = /^(\s*)(\d{1,2})(?:\s+\S|\s*$)/.exec(line.text);
    if (!match || page.furniture.has(index)) return;
    if (Number(match[2]) !== (found.length + 1) * 5) return;
    found.push({ index, value: Number(match[2]), offset: line.start + match[1].length, isAlone: line.text.trim() === match[2] });
  });
  if (found.length < 3) return;
  for (const { offset } of found) page.margin.add(offset);
  for (let at = 1; at < found.length; at += 1) {
    const [above, below] = [found[at - 1], found[at]];
    if (above.isAlone || below.isAlone || below.index - above.index !== 5) continue;
    for (let step = 0; step <= 5; step += 1) page.lineNumbers.set(above.index + step, above.value + step);
  }
}

function lineIndexAt(page: IndexedPage, offset: number): number {
  let low = 0;
  let high = page.lines.length - 1;
  while (low < high) {
    const middle = (low + high + 1) >> 1;
    if (page.lines[middle].start <= offset) low = middle;
    else high = middle - 1;
  }
  return low;
}

function isPlainNumberEnd(next: Token | undefined): boolean {
  if (!next) return true;
  if (next.kind === 'mark') return ['.', ',', ';', ':', ')', ']', '"', BARRIER].includes(next.forms[0]) || next.forms[0].startsWith('[');
  return next.kind === 'word' && next.forms.some((form) => AFTER_NUMBER.has(form.toLowerCase()));
}

function sameForm(a: Token, b: Token): boolean {
  return a.forms.some((form) => b.forms.includes(form));
}

function oneSpace(text: string): string {
  return text.replace(/\u00ad/g, '').replace(/\s+/gu, ' ');
}

function quoteOf(text: string): string {
  return oneSpace(text).trim();
}

interface ParagraphCandidate {
  page: number;
  offset: number;
  value: number;
  number: string;
}

/**
 * A cited paragraph of another document can also start a line. So a number is a mark only when it
 * is the next one, or when the number after it follows. A mark before a gap is not certain.
 */
function certainMarks(candidates: ParagraphCandidate[]): (ParagraphCandidate & { isCertain: boolean })[] {
  const marks: (ParagraphCandidate & { isCertain: boolean })[] = [];
  candidates.forEach((candidate, index) => {
    const last = marks.at(-1);
    const isNext = last ? candidate.value === last.value + 1 : candidate.value === 1 || candidates.length === 1;
    const isFollowed = candidates[index + 1]?.value === candidate.value + 1;
    if (!isNext && !(isFollowed && (!last || candidate.value > last.value))) return;
    if (last && !isNext) last.isCertain = false;
    marks.push({ ...candidate, isCertain: true });
  });
  return marks;
}

interface LaterClaims {
  page: number;
  offset: number;
  /** The first page after them. The drawings follow the claims, and they are part of the filing. */
  endPage: number;
}

function hasOwnText(page: IndexedPage): boolean {
  return page.lines.some((line, index) => !page.furniture.has(index) && /\p{L}/u.test(line.text));
}

function findLaterClaims(pages: IndexedPage[]): LaterClaims | undefined {
  for (const [page, { text, fromOcr }] of pages.entries()) {
    const heading = LATER_CLAIMS_RE.exec(text);
    // The cover page of an A1 has the same sentence as a remark. No claims start there.
    if (!heading || page === 0) continue;
    // In a scan each page is from OCR, so nothing shows where the drawings start.
    const drawings = fromOcr ? -1 : pages.findIndex((other, index) => index > page && (other.fromOcr || !hasOwnText(other)));
    return { page, offset: heading.index, endPage: drawings === -1 ? pages.length : drawings };
  }
  return undefined;
}

export function indexSource(source: BasisSourceText, language: BasisLanguage): SourceIndex {
  const pages: IndexedPage[] = (
    source.kind === 'pdf'
      ? [...source.pages].sort((a, b) => a.sheet - b.sheet)
      : source.paragraphs.map((text) => ({ sheet: undefined, text, fromOcr: false }))
  ).map((page) => ({
    ...(page.sheet === undefined ? {} : { sheet: page.sheet }),
    text: page.text.replace(/\r\n?/g, '\n'),
    lines: linesOf(page.text.replace(/\r\n?/g, '\n')),
    fromOcr: page.fromOcr ?? false,
    furniture: new Set<number>(),
    margin: new Set<number>(),
    lineNumbers: new Map<number, number>(),
  }));
  if (source.kind === 'pdf') {
    findFurniture(pages);
    pages.forEach(findMarginNumbers);
  }

  const laterClaims = source.kind === 'pdf' ? findLaterClaims(pages) : undefined;
  const isInLaterClaims = (page: number, offset: number) =>
    laterClaims !== undefined && page < laterClaims.endPage && (page > laterClaims.page || (page === laterClaims.page && offset >= laterClaims.offset));

  const candidates: ParagraphCandidate[] = [];
  pages.forEach((page, pageIndex) => {
    for (const line of page.lines) {
      const match = PARAGRAPH_AT_LINE_START_RE.exec(line.text);
      if (match) candidates.push({ page: pageIndex, offset: line.start + line.text.indexOf('['), value: Number(match[1]), number: match[1] });
    }
  });
  const paragraphMarks = new Map(certainMarks(candidates).map((mark) => [`${mark.page}:${mark.offset}`, mark]));

  const tokens: Token[] = [];
  const pageOf: number[] = [];
  const marks: ParagraphMark[] = [];
  const unreadSheets: number[] = [];
  const signs: { token: number; term: string; sign: string }[] = [];
  const push = (token: Token, page: number) => {
    tokens.push(token);
    pageOf.push(page);
  };

  pages.forEach((page, pageIndex) => {
    const previous = pages[pageIndex - 1];
    const isJoined = source.kind === 'pdf' && previous?.sheet !== undefined && page.sheet === previous.sheet + 1;
    if (previous && !isJoined) push({ kind: 'mark', forms: [BARRIER], start: 0, end: 0 }, pageIndex);
    if (!hasOwnText(page)) {
      if (page.sheet !== undefined) unreadSheets.push(page.sheet);
      push({ kind: 'mark', forms: [BARRIER], start: 0, end: 0 }, pageIndex);
      return;
    }
    const text = source.kind === 'pdf' && pageIndex === 0 ? withoutFieldCodes(page.text) : page.text;
    const signAt = new Map<number, { term: string; sign: string }[]>();
    for (const { end, numeral, term, style } of extractReferenceNumerals(text.replace(/\n/g, ' ')).occurrences) {
      const at = style === 'bare' ? end - numeral.length : end;
      if (isInLaterClaims(pageIndex, at)) continue;
      signAt.set(at, [...(signAt.get(at) ?? []), { term, sign: numeral }]);
    }
    const parenthesized = [...signAt.keys()].filter((at) => text[at - 1] === ')').sort((a, b) => a - b);
    let nextParenthesized = 0;

    for (const token of tokenize(text, language)) {
      if (isInLaterClaims(pageIndex, token.start)) {
        push({ kind: 'mark', forms: [BARRIER], start: token.start, end: token.start }, pageIndex);
        break;
      }
      while (nextParenthesized < parenthesized.length && parenthesized[nextParenthesized] <= token.start) {
        for (const sign of signAt.get(parenthesized[nextParenthesized]) ?? []) signs.push({ token: tokens.length - 1, ...sign });
        nextParenthesized += 1;
      }
      const lineIndex = lineIndexAt(page, token.start);
      if (page.furniture.has(lineIndex)) continue;
      const mark = paragraphMarks.get(`${pageIndex}:${token.start}`);
      if (mark) {
        marks.push({ token: tokens.length, page: pageIndex, ...(mark.isCertain ? { number: mark.number } : {}) });
        push({ ...token, forms: [BARRIER] }, pageIndex);
        continue;
      }
      if (PART_HEADING_RE.test(page.lines[lineIndex].text)) {
        if (marks.at(-1)?.number !== undefined) marks.push({ token: tokens.length, page: pageIndex });
        push({ ...token, forms: [BARRIER] }, pageIndex);
        continue;
      }
      if (page.margin.has(token.start)) {
        push({ ...token, skippable: true }, pageIndex);
        continue;
      }
      if (token.kind !== 'mark') {
        for (const sign of signAt.get(token.start) ?? []) signs.push({ token: tokens.length, ...sign });
      }
      push(token, pageIndex);
    }
    while (nextParenthesized < parenthesized.length) {
      for (const sign of signAt.get(parenthesized[nextParenthesized]) ?? []) signs.push({ token: tokens.length - 1, ...sign });
      nextParenthesized += 1;
    }
  });

  // "Comprising 5 layers" looks like a part with its sign. A real sign also stands before a
  // punctuation mark or a function word: "the pad 14 is". One such place proves it for all.
  const headOf = (sign: { term: string; sign: string }) => `${sign.term.toLowerCase().split(' ').at(-1)} ${sign.sign}`;
  const isSignToken = (sign: { token: number; sign: string }) => tokens[sign.token]?.forms[0] === sign.sign.toLowerCase();
  const proven = new Set(signs.filter((sign) => !isSignToken(sign) || isPlainNumberEnd(tokens[sign.token + 1])).map(headOf));
  for (const sign of signs) if (isSignToken(sign) && proven.has(headOf(sign))) tokens[sign.token].skippable = true;
  const provenSigns = signs.filter((sign) => proven.has(headOf(sign)));

  const positions = new Map<string, number[]>();
  tokens.forEach((token, index) => {
    for (const form of token.forms) {
      const list = positions.get(form);
      if (list) list.push(index);
      else positions.set(form, [index]);
    }
  });

  /** A match must not cut "silicone-free", "1.5 to 20", "10 m²" or "-5" into a part that means something else. */
  const isWhole = (phrase: readonly Token[], { first, last }: Match): boolean => {
    const before = tokens[first - 1];
    const after = tokens[last + 1];
    const touchesBefore = before && pageOf[first - 1] === pageOf[first] && before.end === tokens[first].start;
    const touchesAfter = after && pageOf[last + 1] === pageOf[last] && after.start === tokens[last].end;
    if (touchesBefore && ['-', '/'].includes(before.forms[0])) return false;
    if (touchesAfter && ['-', '/'].includes(after.forms[0])) return false;
    if (after?.forms[0].startsWith('^')) return false;
    if (phrase[0].kind === 'number' && before && ((before.kind === 'number' && !before.skippable) || NUMBER_PREFIXES.has(before.forms[0]))) return false;
    const end = phrase[phrase.length - 1];
    if (end.kind === 'number' && !tokens[last].skippable && !isPlainNumberEnd(after)) return false;
    const isUnit = phrase.length > 1 && phrase[phrase.length - 2].kind === 'number';
    return !(isUnit && after?.kind === 'number' && !after.skippable);
  };

  const matchAt = (phrase: readonly Token[], first: number): number | undefined => {
    let at = first;
    for (let index = 0; index < phrase.length; index += 1) {
      if (index > 0) at += 1;
      while (index > 0 && tokens[at]?.skippable && !sameForm(tokens[at], phrase[index])) at += 1;
      if (!tokens[at] || !sameForm(tokens[at], phrase[index])) return undefined;
    }
    return at;
  };

  const find = (phrase: readonly Token[], limit = 50): Match[] => {
    if (phrase.length === 0) return [];
    const starts = [...new Set(phrase[0].forms.flatMap((form) => positions.get(form) ?? []))].sort((a, b) => a - b);
    const matches: Match[] = [];
    for (const first of starts) {
      const last = matchAt(phrase, first);
      if (last === undefined || !isWhole(phrase, { first, last })) continue;
      matches.push({ first, last });
      if (matches.length === limit) break;
    }
    return matches;
  };

  const paragraphAt = (token: number): string | undefined => {
    let found = -1;
    for (let index = 0; index < marks.length && marks[index].token <= token; index += 1) found = index;
    const mark = marks[found];
    // Nothing shows where the last paragraph ends, so its number holds only on its own page.
    if (!mark || (found === marks.length - 1 && mark.page !== pageOf[token])) return undefined;
    return mark.number;
  };

  const certainForms = new Set(tokens.flatMap((token) => (token.kind === 'word' && token.forms.length === 1 ? [token.forms[0].toLowerCase()] : [])));

  const readingOf = (pageIndex: number, start: number, end: number, phrase: readonly Token[]): { reading?: string } => {
    const page = pages[pageIndex];
    const phraseForms = new Set(phrase.flatMap((token) => (token.forms.length === 1 ? [token.forms[0].toLowerCase()] : [])));
    let reading = '';
    let done = start;
    tokens.forEach((token, at) => {
      if (pageOf[at] !== pageIndex || token.start < start || token.end > end || token.forms[0] === BARRIER) return;
      const spellings = joinedSpellings(page.text.slice(token.start, token.end));
      const provedBy = (forms: ReadonlySet<string>) => spellings.filter((spelling) => spelling.forms.some((form) => forms.has(form)));
      const fromPhrase = provedBy(phraseForms);
      const proved = fromPhrase.length > 0 ? fromPhrase : provedBy(certainForms);
      const isMargin = page.margin.has(token.start);
      if (!isMargin && proved.length !== 1) return;
      reading += page.text.slice(done, token.start) + (isMargin ? '' : proved[0].text);
      done = token.end;
    });
    const text = quoteOf(reading + page.text.slice(done, end));
    return text === quoteOf(page.text.slice(start, end)) ? {} : { reading: text };
  };

  const placeOf = ({ first, last }: Match, phrase: readonly Token[]): BasisPlace => {
    const parts: BasisPlacePart[] = [];
    let isFromOcr = false;
    for (let page = pageOf[first]; page <= pageOf[last]; page += 1) {
      let from = first;
      while (pageOf[from] < page) from += 1;
      let to = last;
      while (pageOf[to] > page) to -= 1;
      const { sheet, text, fromOcr } = pages[page];
      const { start } = tokens[from];
      const { end } = tokens[to];
      parts.push({
        ...(sheet === undefined ? {} : { sheet }),
        quote: quoteOf(text.slice(start, end)),
        ...readingOf(page, start, end, phrase),
        prefix: oneSpace(text.slice(Math.max(0, start - CONTEXT_CHARS), start)),
        suffix: oneSpace(text.slice(end, end + CONTEXT_CHARS)),
      });
      isFromOcr ||= fromOcr;
    }
    const page = pages[pageOf[first]];
    const paragraph = paragraphAt(first);
    const line = page.lineNumbers.get(lineIndexAt(page, tokens[first].start));
    return {
      ...(paragraph === undefined ? {} : { paragraph }),
      ...(page.printedPage === undefined ? {} : { printedPage: page.printedPage }),
      ...(line === undefined ? {} : { line }),
      ...(source.kind === 'docx' ? { documentParagraph: pageOf[first] + 1 } : {}),
      parts,
      fromOcr: isFromOcr,
    };
  };

  const placeOfQuote = ({ sheet, documentParagraph, quote }: { sheet?: number; documentParagraph?: number; quote: string }): BasisPlace | undefined => {
    const isGivenPage = (page: IndexedPage, at: number) =>
      source.kind === 'docx' ? documentParagraph === undefined || documentParagraph === at + 1 : sheet === undefined || page.sheet === sheet;
    const found = pages.filter((page, at) => isGivenPage(page, at) && quoteOf(page.text).includes(quoteOf(quote)));
    if (!quoteOf(quote) || found.length === 0 || (sheet === undefined && found.length > 1)) return undefined;
    const [page] = found;
    const pageIndex = pages.indexOf(page);
    // A selection can start or end inside a word, so the first full word gives the paragraph.
    const offsets: number[] = [];
    const isInWord = (offset: number) => /^[\p{L}\p{N}]{2}$/u.test(page.text.slice(offset - 1, offset + 1));
    let wholeWords = '';
    let reading: { reading?: string } = {};
    // `quoteOf` takes out soft hyphens, so the page can have one inside a word.
    const parts = quoteOf(quote).split(' ').map((part) => [...part].map((char) => char.replace(/[.*+?^${}()|[\]\\]/, '\\$&')).join('\u00ad*'));
    const matches = [...page.text.matchAll(new RegExp(parts.join('[\\s\u00ad]+'), 'gu'))].filter((match) => !isInLaterClaims(pageIndex, match.index));
    // "adhesive" is also in "nonadhesive", so a place with whole words comes first.
    const whole = matches.filter((match) => !isInWord(match.index) && !isInWord(match.index + match[0].length));
    for (const match of whole.length > 0 ? whole : matches) {
      offsets.push(match.index);
      let start = match.index;
      let end = start + match[0].length;
      while (isInWord(start)) start -= 1;
      while (isInWord(end)) end += 1;
      if (!wholeWords) reading = readingOf(pageIndex, start, end, []);
      wholeWords ||= quoteOf(page.text.slice(start, end));
    }
    if (offsets.length === 0) return undefined;
    const paragraphs = new Set(
      offsets.map((offset) => {
        const token = tokens.findIndex((candidate, at) => pageOf[at] === pageIndex && candidate.end > offset);
        return token === -1 ? undefined : paragraphAt(token);
      }),
    );
    const [paragraph] = paragraphs;
    return {
      ...(paragraphs.size === 1 && paragraph !== undefined ? { paragraph } : {}),
      ...(page.printedPage === undefined ? {} : { printedPage: page.printedPage }),
      ...(source.kind === 'docx' ? { documentParagraph: pageIndex + 1 } : {}),
      parts: [{ ...(page.sheet === undefined ? {} : { sheet: page.sheet }), quote: wholeWords || quoteOf(quote), ...reading }],
      fromOcr: page.fromOcr,
    };
  };

  const isSentenceEnd = (index: number): boolean => {
    const form = tokens[index].forms[0];
    if (form === BARRIER || form === ';') return form === BARRIER;
    if (!['.', '!', '?'].includes(form)) return false;
    const next = tokens[index + 1];
    if (!next) return true;
    const nextText = pages[pageOf[index + 1]].text.slice(next.start, next.end);
    return next.forms[0] === BARRIER || /^\p{Lu}/u.test(nextText);
  };

  const partsInSentence = ({ first, last }: Match) => {
    let from = first;
    while (from > 0 && !isSentenceEnd(from - 1)) from -= 1;
    let to = last;
    while (to < tokens.length - 1 && !isSentenceEnd(to)) to += 1;
    const parts = new Map<string, { term: string; sign: string }>();
    for (const { token, term, sign } of provenSigns) if (token >= from && token <= to && !parts.has(sign)) parts.set(sign, { term, sign });
    return [...parts.values()];
  };

  return {
    tokens,
    language,
    unreadSheets,
    ...(laterClaims ? { laterClaimsSheet: pages[laterClaims.page].sheet } : {}),
    hasOcr: pages.some((page) => page.fromOcr),
    filedPages: pages.map(({ sheet, text }, page) => ({
      ...(sheet === undefined ? {} : { sheet }),
      text: isInLaterClaims(page, text.length) ? text.slice(0, page === laterClaims?.page ? laterClaims.offset : 0) : text,
    })),
    find,
    placeOf,
    placeOfQuote,
    partsInSentence,
  };
}

/** Each publication gives the application number, the filing date and the title these codes. */
const COVER_CODES = [21, 22, 54].map((code) => new RegExp(`^[ \\t]*\\(${code}\\)`, 'm'));

function coverSheetOf(source: BasisSourceText): number | undefined {
  if (source.kind !== 'pdf' || source.pages.length === 0) return undefined;
  const first = source.pages.reduce((a, b) => (b.sheet < a.sheet ? b : a));
  return COVER_CODES.every((code) => code.test(first.text)) ? first.sheet : undefined;
}

/**
 * The index of an application as filed. The cover page of a publication is not in it: the abstract
 * is only technical information (Article 85 EPC), so it is not a basis. For another use of the
 * file, for example as prior art, `indexSource` has all pages.
 */
export function indexFiled(source: BasisSourceText, language: BasisLanguage): SourceIndex & { coverSheet?: number } {
  const coverSheet = coverSheetOf(source);
  if (source.kind !== 'pdf' || coverSheet === undefined) return indexSource(source, language);
  return { ...indexSource({ ...source, pages: source.pages.filter(({ sheet }) => sheet !== coverSheet) }, language), coverSheet };
}

/** The text of a Word file as filed, or `undefined` when it holds tracked changes and so has no single text. */
export function basisSourceFromDocx(docx: Uint8Array): BasisSourceText | undefined {
  const model = buildRedlineModel(docx);
  if (model.changes.length > 0) return undefined;
  const paragraphs: string[] = [];
  const walk = (blocks: RedlineBlock[]) => {
    for (const block of blocks) {
      if (block.kind === 'table') for (const row of block.rows) for (const cell of row.cells) walk(cell.blocks);
      else {
        const text = block.runs.map((run) => run.text).join('');
        paragraphs.push(block.list?.label ? `${block.list.label} ${text}` : text);
      }
    }
  };
  walk(model.blocks);
  return { kind: 'docx', paragraphs };
}
