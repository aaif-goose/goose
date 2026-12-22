import {
  type PaneTabKind,
  type PatentCitation,
  type ReferenceNumeralOccurrence,
  type SameWords,
  type WordFinder,
  countWords,
  createWordFinder,
  extractReferenceNumerals,
  parseClaims,
  parsePatentCitations,
} from '@patbeam/craft';
import { extractSourceChips } from '../../components/workspace/extractMentionedFiles';
import { ANCHOR_CONTEXT_CHARS, normalizeQuoteText } from '../annotations/quoteAnchor';
import { readPageText } from '../pdf/pdfUtils';

/**
 * The place link between two panes (ADR 0002, Ticket 6).
 *
 * `resolvePlaceLink` goes from the place in front of one document to the matching place of the
 * document beside it. It is pure and reads only text: it changes no file.
 *
 * A link exists only where the two texts state it:
 * - an annotation whose thread links to the other document (`patbeam://open`),
 * - a citation with a document (`D1, [0042]`) whose place is in the text of that document,
 * - a figure label or a reference numeral that is in the text of the two documents,
 * - a claim that one text names and the other text holds,
 * - the same words in the two documents, with the rules of the basis check.
 *
 * Each other case gives `null`. A numeral that is only pixels is not in the text, so it gives
 * `null`. The claims, citations and numerals come from the parsers of `@patbeam/craft`.
 */

/** One open document, with the text that the pane already has. */
export interface PlaceLinkDocument {
  /** The path relative to the matter folder. */
  path: string;
  title: string;
  kind: PaneTabKind;
  /** The page in front, from 1. Only for a document with pages. */
  page?: number;
  /** The text that the person selected in the pane. It is the place in front when it is set. */
  activeText?: string;
  /**
   * The paragraphs on the screen, for a document with no pages. The first one is the paragraph
   * that the person reads: it is the place in front when nothing is selected.
   */
  visibleParagraphs?: readonly string[];
  /** The text of a document with no pages (Word, Markdown), one paragraph on each line. */
  fullText?: string;
  /** The pdf.js text of each page, with a line feed at each line end. A scanned page is empty. */
  pageTexts?: ReadonlyMap<number, string>;
}

/** The part of an annotation that the resolver reads. `AnnotationRecord` has this shape. */
export interface PlaceLinkAnnotation {
  id: string;
  document: string;
  anchor: { page: number; quote?: string };
  thread: readonly { body: string }[];
}

export type PlaceLinkKind = 'annotation' | 'citation' | 'figure' | 'numeral' | 'claim' | 'words';

/** A place in the target document that the texts state. */
export interface PlaceLinkTarget {
  kind: PlaceLinkKind;
  /** The path of the target document. */
  path: string;
  /** The page of the place. Absent for a document with no pages. */
  page?: number;
  /** The text to show at the place, exactly as the target has it, with its context. */
  quote?: string;
  prefix?: string;
  suffix?: string;
  /** The annotation to show, when the place is an annotation. */
  annotationId?: string;
  /** What the place is, for the arrow: `[0042]`, `numeral 14 of Fig. 2`, `claim 1`. */
  label: string;
  /** A fault of the source text that the person must know, for example one numeral with two terms. */
  note?: string;
}

export interface PlaceLinks {
  leftToRight: PlaceLinkTarget | null;
  rightToLeft: PlaceLinkTarget | null;
}

export const NO_PLACE_LINK = 'No linked place here';

/** The sentence of an arrow: where it goes, or that it has no place. */
export function describePlaceLink(link: PlaceLinkTarget | null, targetTitle: string): string {
  if (!link) return NO_PLACE_LINK;
  const where = link.page !== undefined ? `${targetTitle} (p. ${link.page})` : targetTitle;
  return `Go to ${link.label} in ${where}${link.note ? `. ${link.note}` : ''}`;
}

// ───── The text of a document ─────

/** One page of a document, or the full text of a document with no pages. */
interface Unit {
  page?: number;
  /** With line feeds: the claim parser and the drawing check read lines. */
  raw: string;
  /** After the white space rule of the quote anchors: a quote is a part of this text. */
  flat: string;
}

/** A run of characters in the flat text of a unit. */
interface Found {
  unit: Unit;
  start: number;
  end: number;
}

interface Token {
  text: string;
  start: number;
  end: number;
}

type FigureCitation = Extract<PatentCitation, { kind: 'figure' }>;

function makeUnit(text: string, page?: number): Unit {
  const raw = text.replace(/\r\n?/g, '\n');
  return { page, raw, flat: normalizeQuoteText(raw) };
}

function lazy<K extends object, V>(compute: (key: K) => V): (key: K) => V {
  const cache = new WeakMap<K, V>();
  return (key) => {
    let value = cache.get(key);
    if (value === undefined) {
      value = compute(key);
      cache.set(key, value);
    }
    return value;
  };
}

/** A string is not a key of a `WeakMap`: keep the last few. */
function recent<V>(size: number, compute: (key: string) => V): (key: string) => V {
  const cache = new Map<string, V>();
  return (key) => {
    let value = cache.get(key);
    if (value === undefined) {
      value = compute(key);
      if (cache.size >= size) cache.delete(cache.keys().next().value as string);
      cache.set(key, value);
    }
    return value;
  };
}

const NO_UNITS: readonly Unit[] = [];

const unitsOfPages = lazy((pages: ReadonlyMap<number, string>): readonly Unit[] =>
  [...pages.keys()].sort((a, b) => a - b).map((page) => makeUnit(pages.get(page) ?? '', page))
);
const unitsOfText = recent(8, (text): readonly Unit[] => [makeUnit(text)]);
const unitOfSelection = recent(8, (text) => makeUnit(text));

function unitsOf(document: PlaceLinkDocument): readonly Unit[] {
  if (document.pageTexts) return unitsOfPages(document.pageTexts);
  return document.fullText !== undefined ? unitsOfText(document.fullText) : NO_UNITS;
}

const linesOf = lazy((unit: Unit): readonly string[] => unit.raw.split('\n'));
const citationsOf = lazy((unit: Unit) => parsePatentCitations(unit.flat));
const numeralsOf = lazy((unit: Unit) => extractReferenceNumerals(unit.flat));
const figuresOf = lazy((unit: Unit) =>
  citationsOf(unit).filter((citation): citation is FigureCitation => citation.kind === 'figure')
);

// A drawing page has labels and numerals. A page of description has 400 words or more. This is
// the limit of `detectFirstDrawingPage` for a page with a figure label.
const MAX_WORDS_ON_DRAWING_PAGE = 220;

const drawingFactsOf = lazy((unit: Unit) => {
  const facts = readPageText(linesOf(unit));
  return { isDrawing: facts.hasDrawingMark && facts.wordCount <= MAX_WORDS_ON_DRAWING_PAGE };
});

function isDrawing(unit: Unit): boolean {
  return drawingFactsOf(unit).isDrawing;
}

/** The sheet counter of a drawing page, for example `2/5`. Its numbers are not numerals. */
const SHEET_COUNTER = /\d+\s*\/\s*\d+/g;

/** The words of a page that are not part of a figure label or a sheet counter. */
const tokensOf = lazy((unit: Unit): readonly Token[] => {
  let text = unit.flat;
  const blank = (start: number, end: number) => {
    text = text.slice(0, start) + ' '.repeat(end - start) + text.slice(end);
  };
  for (const figure of figuresOf(unit)) blank(figure.start, figure.end);
  for (const counter of text.matchAll(SHEET_COUNTER)) {
    blank(counter.index, counter.index + counter[0].length);
  }
  const tokens: Token[] = [];
  for (const word of text.matchAll(/[\p{L}\p{N}]+/gu)) {
    tokens.push({ text: word[0], start: word.index, end: word.index + word[0].length });
  }
  return tokens;
});

// ───── Which document a file is ─────

/**
 * The document reference in a file name (`D1` in `D1 WO 2016-041573 A1.pdf`), or null. The
 * citation parser decides what a reference is, so the file name and the citation use one rule.
 */
const documentRefOfName = recent(64, (name): string | null => {
  for (const word of name.split(/[^\p{L}\p{N}]+/u)) {
    if (!word) continue;
    const ref = word.toUpperCase();
    const isRef = parsePatentCitations(`${ref}, [0001]`).some(
      (citation) => citation.kind === 'paragraph' && citation.document.toUpperCase() === ref
    );
    if (isRef) return ref;
  }
  return null;
});

function documentRefOf(document: PlaceLinkDocument): string | null {
  const name = document.path.slice(document.path.lastIndexOf('/') + 1);
  return documentRefOfName(name) ?? documentRefOfName(document.title);
}

/** A citation of `D1` goes to a file that is `D1`, or to a file whose name gives no reference. */
function citesDocument(reference: string, document: PlaceLinkDocument): boolean {
  const ref = documentRefOf(document);
  return ref === null || ref === reference.toUpperCase();
}

/**
 * True when the names do not say that the two files are different documents. `claims.docx` and
 * `D1.pdf` are different: a numeral, a figure or a claim of one is not that of the other.
 */
function sameDocumentByName(a: PlaceLinkDocument, b: PlaceLinkDocument): boolean {
  return a.path === b.path || documentRefOf(a) === documentRefOf(b);
}

// ───── The place in front ─────

interface Front {
  document: PlaceLinkDocument;
  /** The page in front, or the full text. Null while the text is not read. */
  pageUnit: Unit | null;
  /** The selection when there is one, else the paragraph on the screen, else `pageUnit`. */
  passage: Unit | null;
  hasSelection: boolean;
  /** True when `passage` is only a part of `pageUnit`. */
  isPart: boolean;
}

function frontOf(document: PlaceLinkDocument, visible?: string): Front {
  const units = unitsOf(document);
  const pageUnit = document.pageTexts
    ? (units.find((unit) => unit.page === (document.page ?? 1)) ?? null)
    : (units[0] ?? null);
  const selection = document.activeText?.trim();
  const part = selection || visible;
  const passage = part ? unitOfSelection(part) : pageUnit;
  return { document, pageUnit, passage, hasSelection: Boolean(selection), isPart: Boolean(part) };
}

/** True when a place of the source document is the place in front, or a part of it. */
function isInFront(front: Front, place: Found): boolean {
  const marker = place.unit.flat.slice(place.start, place.end);
  const selected = front.isPart ? (front.passage?.flat ?? '') : '';
  if (selected && marker) {
    return selected.includes(marker) || (selected.length >= 3 && marker.includes(selected));
  }
  return place.unit === front.pageUnit;
}

// ───── From a place to a link ─────

const SHOWN_CHARS = 120;

/** The link to a place. With `extend`, the shown text goes on to the start of the paragraph. */
function linkTo(
  kind: PlaceLinkKind,
  target: PlaceLinkDocument,
  place: Found,
  label: string,
  options: { extend?: boolean; note?: string } = {}
): PlaceLinkTarget {
  const { unit, start } = place;
  let end = place.end;
  if (options.extend) {
    end = Math.min(unit.flat.length, Math.max(end, start + SHOWN_CHARS));
    const lastSpace = unit.flat.lastIndexOf(' ', end);
    if (end < unit.flat.length && lastSpace > place.end) end = lastSpace;
  }
  const link: PlaceLinkTarget = { kind, path: target.path, label };
  if (unit.page !== undefined) link.page = unit.page;
  if (end > start) {
    link.quote = unit.flat.slice(start, end);
    link.prefix = unit.flat.slice(Math.max(0, start - ANCHOR_CONTEXT_CHARS), start);
    link.suffix = unit.flat.slice(end, end + ANCHOR_CONTEXT_CHARS);
  }
  if (options.note) link.note = options.note;
  return link;
}

function firstOf<T, R>(items: Iterable<T>, pick: (item: T) => R | null): R | null {
  for (const item of items) {
    const result = pick(item);
    if (result !== null) return result;
  }
  return null;
}

// ───── Annotations ─────

function annotationLink(
  from: Front,
  target: PlaceLinkDocument,
  annotations: readonly PlaceLinkAnnotation[]
): PlaceLinkTarget | null {
  const source = from.document;
  const byId = new Map(annotations.map((annotation) => [annotation.id, annotation]));
  const linkToAnnotation = (annotation: PlaceLinkAnnotation): PlaceLinkTarget => ({
    kind: 'annotation',
    path: target.path,
    page: annotation.anchor.page,
    annotationId: annotation.id,
    label: 'the linked annotation',
  });
  const chipsOf = (annotation: PlaceLinkAnnotation) =>
    extractSourceChips(annotation.thread.map((entry) => entry.body).join('\n'));
  const pageInFront = source.page ?? 1;
  const hasPages = source.kind === 'pdf';

  // An annotation at the place in front, whose thread links to a place of the target.
  for (const annotation of annotations) {
    if (annotation.document !== source.path) continue;
    if (hasPages && annotation.anchor.page !== pageInFront) continue;
    if (from.hasSelection) {
      const quote = normalizeQuoteText(annotation.anchor.quote ?? '');
      const selected = from.passage?.flat ?? '';
      if (!quote || !(selected.includes(quote) || quote.includes(selected))) continue;
    }
    for (const chip of chipsOf(annotation)) {
      if (chip.doc !== target.path) continue;
      const other = chip.anchor ? byId.get(chip.anchor) : undefined;
      if (other?.document === target.path) return linkToAnnotation(other);
      if (chip.page === undefined) continue;
      const pages = target.pageTexts;
      if (pages && pages.size > 0 && !pages.has(chip.page)) continue;
      return {
        kind: 'annotation',
        path: target.path,
        page: chip.page,
        ...(chip.quote ? { quote: chip.quote } : {}),
        label: 'the linked passage',
      };
    }
  }

  // The way back: an annotation of the target, whose thread links to the place in front.
  for (const annotation of annotations) {
    if (annotation.document !== target.path) continue;
    for (const chip of chipsOf(annotation)) {
      if (chip.doc !== source.path) continue;
      const other = chip.anchor ? byId.get(chip.anchor) : undefined;
      const page = other?.document === source.path ? other.anchor.page : chip.page;
      if (page === undefined || (hasPages && page !== pageInFront)) continue;
      return linkToAnnotation(annotation);
    }
  }
  return null;
}

// ───── Citations ─────

function paragraphMarkers(citation: Extract<PatentCitation, { kind: 'paragraph' }>): string[] {
  const padded = `[${String(citation.paragraphStart).padStart(4, '0')}]`;
  const written = `[${citation.raw.slice(citation.raw.indexOf('[') + 1, citation.raw.indexOf(']'))}]`;
  return citation.raw.includes('[') && written !== padded ? [written, padded] : [padded];
}

function findParagraph(units: readonly Unit[], markers: readonly string[]): Found | null {
  const at = (unit: Unit, marker: string): Found | null => {
    const start = unit.flat.indexOf(marker);
    return start === -1 ? null : { unit, start, end: start + marker.length };
  };
  for (const marker of markers) {
    // The paragraph itself starts a line. A mention of it in another paragraph does not.
    const atLineStart = firstOf(units, (unit) =>
      linesOf(unit).some((line) => line.trimStart().startsWith(marker))
        ? at(unit, marker)
        : null
    );
    const found = atLineStart ?? firstOf(units, (unit) => at(unit, marker));
    if (found) return found;
  }
  return null;
}

/** The drawing page that has the label of the figure in its text. */
function findFigure(units: readonly Unit[], figure: string): Found | null {
  const wanted = figure.toUpperCase();
  return firstOf(units, (unit) => {
    if (!isDrawing(unit)) return null;
    const label = figuresOf(unit).find((item) =>
      item.figures.some((id) => id.toUpperCase() === wanted)
    );
    return label ? { unit, start: label.start, end: label.end } : null;
  });
}

const HEADER_LINES = 3;
const FOOTER_LINES = 2;
const PRINTED_NUMBER = /^[-–—\s]*(\d+)[-–—\s]*$/;

/**
 * The one page that prints this number alone on a line at its top (a column, a page) or at its
 * bottom (a page). No such page, or more than one: null. The number of a PDF page is never used.
 */
function findPrintedNumber(
  units: readonly Unit[],
  wanted: number,
  options: { footer: boolean }
): Found | null {
  const pages = units.filter((unit) => {
    // A numeral of a drawing is alone on its line too: it is not a page number.
    if (unit.page === undefined || isDrawing(unit)) return false;
    const lines = linesOf(unit).filter((line) => line.trim() !== '');
    const edge = [
      ...lines.slice(0, HEADER_LINES),
      ...(options.footer ? lines.slice(-FOOTER_LINES) : []),
    ];
    return edge.some((line) => Number(PRINTED_NUMBER.exec(line)?.[1]) === wanted);
  });
  return pages.length === 1 ? { unit: pages[0], start: 0, end: 0 } : null;
}

function citationLabel(citation: PatentCitation): string {
  if (citation.kind === 'paragraph') {
    const [first] = paragraphMarkers(citation);
    if (citation.paragraphEnd === citation.paragraphStart) return first;
    return `${first}–[${String(citation.paragraphEnd).padStart(first.length - 2, '0')}]`;
  }
  if (citation.kind === 'figure') return `Fig. ${citation.figures[0]}`;
  const lines =
    citation.lineEnd === citation.lineStart
      ? `l. ${citation.lineStart}`
      : `l. ${citation.lineStart}–${citation.lineEnd}`;
  return citation.kind === 'column-line'
    ? `col. ${citation.column}, ${lines}`
    : `p. ${citation.page}, ${lines}`;
}

/** The place that a citation names, when the text of the document has it. */
function findCitedPlace(citation: PatentCitation, units: readonly Unit[]): Found | null {
  switch (citation.kind) {
    case 'paragraph':
      return findParagraph(units, paragraphMarkers(citation));
    case 'figure':
      return firstOf(citation.figures, (figure) => findFigure(units, figure));
    case 'column-line':
      return findPrintedNumber(units, citation.column, { footer: false });
    case 'page-line':
      return findPrintedNumber(units, citation.page, { footer: true });
  }
}

function citationLink(from: Front, target: PlaceLinkDocument): PlaceLinkTarget | null {
  const source = from.document;
  const targetUnits = unitsOf(target);

  // A citation at the place in front that names the target.
  if (from.passage) {
    for (const citation of citationsOf(from.passage)) {
      if (!citation.document || !citesDocument(citation.document, target)) continue;
      const place = findCitedPlace(citation, targetUnits);
      if (!place) continue;
      return linkTo(citation.kind === 'figure' ? 'figure' : 'citation', target, place, citationLabel(citation), {
        extend: citation.kind === 'paragraph',
      });
    }
  }

  // The way back: a citation of the target that names the place in front.
  const sourceUnits = unitsOf(source);
  return firstOf(targetUnits, (unit) =>
    firstOf(citationsOf(unit), (citation) => {
      if (!citation.document || !citesDocument(citation.document, source)) return null;
      const place = findCitedPlace(citation, sourceUnits);
      if (!place || !isInFront(from, place)) return null;
      const cited = { unit, start: citation.start, end: citation.end };
      return linkTo('citation', target, cited, `“${normalizeQuoteText(citation.raw)}”`);
    })
  );
}

/** A figure with no document (`Fig. 3`) is a figure of the document itself. */
function figureLink(from: Front, target: PlaceLinkDocument): PlaceLinkTarget | null {
  const { passage, pageUnit, document: source } = from;
  if (!passage || !sameDocumentByName(source, target)) return null;
  // The label of a drawing page is the figure, not a citation of it.
  if (pageUnit && isDrawing(pageUnit)) return null;
  const targetUnits = unitsOf(target);
  return firstOf(figuresOf(passage), (citation) => {
    if (citation.document) return null;
    return firstOf(citation.figures, (figure) => {
      const place = findFigure(targetUnits, figure);
      return place ? linkTo('figure', target, place, `Fig. ${figure}`) : null;
    });
  });
}

// ───── Reference numerals ─────

/** The last word of a term: "compliant pad" and "pad" name the same part. */
function headWord(normalizedTerm: string): string {
  return normalizedTerm.slice(normalizedTerm.lastIndexOf(' ') + 1);
}

/** For each numeral of a document: the parts that its text gives the numeral to. */
const termsByNumeralOf = lazy((units: readonly Unit[]) => {
  const terms = new Map<string, Set<string>>();
  for (const unit of units) {
    for (const occurrence of numeralsOf(unit).occurrences) {
      const heads = terms.get(occurrence.numeral) ?? new Set<string>();
      heads.add(headWord(occurrence.normalizedTerm));
      terms.set(occurrence.numeral, heads);
    }
  }
  return terms;
});

/**
 * True when the two documents can mean one part with this numeral: their names do not say that
 * they are different documents, and where the two texts name the numeral, a term agrees. A
 * document with drawings only names no term.
 */
function numeralAgrees(
  a: PlaceLinkDocument,
  b: PlaceLinkDocument,
  numeral: string,
  term?: string
): boolean {
  if (!sameDocumentByName(a, b)) return false;
  if (a.path === b.path) return true;
  const termsOfA = term ? new Set([term]) : termsByNumeralOf(unitsOf(a)).get(numeral);
  const termsOfB = termsByNumeralOf(unitsOf(b)).get(numeral);
  if (!termsOfA || !termsOfB) return true;
  for (const head of termsOfA) if (termsOfB.has(head)) return true;
  return false;
}

function numeralNote(passage: Unit, numeral: string): string | undefined {
  for (const warning of numeralsOf(passage).warnings) {
    if (warning.kind !== 'numeral-multiple-terms' || warning.numeral !== numeral) continue;
    const heads = new Set(warning.terms.map((term) => headWord(normalizeQuoteText(term).toLowerCase())));
    if (heads.size > 1) return `Numeral ${numeral} has more than one term here: ${warning.terms.join(', ')}`;
  }
  return undefined;
}

function numeralLink(from: Front, target: PlaceLinkDocument): PlaceLinkTarget | null {
  const { passage, pageUnit, document: source } = from;
  if (!passage) return null;
  const targetUnits = unitsOf(target);
  const isOwnPlace = (unit: Unit) => source.path === target.path && unit.page === pageUnit?.page;

  // A part with its numeral at the place in front: the numeral in a drawing, else in the text.
  const seen = new Set<string>();
  for (const occurrence of numeralsOf(passage).occurrences) {
    const { numeral } = occurrence;
    if (seen.has(numeral)) continue;
    seen.add(numeral);
    const head = headWord(occurrence.normalizedTerm);
    if (!numeralAgrees(source, target, numeral, head)) continue;
    const note = numeralNote(passage, numeral);

    const inDrawing = firstOf(targetUnits, (unit) => {
      if (!isDrawing(unit) || isOwnPlace(unit)) return null;
      const token = tokensOf(unit).find((item) => item.text === numeral);
      return token ? { unit, start: token.start, end: token.end } : null;
    });
    if (inDrawing) {
      const figures = figuresOf(inDrawing.unit).flatMap((figure) => figure.figures);
      const where = figures.length === 1 ? ` of Fig. ${figures[0]}` : '';
      return linkTo('numeral', target, inDrawing, `numeral ${numeral}${where}`, { note });
    }

    const inText = firstOf(targetUnits, (unit) => {
      if (isOwnPlace(unit)) return null;
      const match = numeralsOf(unit).occurrences.find(
        (item) => item.numeral === numeral && headWord(item.normalizedTerm) === head
      );
      return match ? { unit, start: match.start, end: match.end } : null;
    });
    if (inText) return linkTo('numeral', target, inText, `numeral ${numeral}`, { note });
  }

  // The way back: a numeral of the drawing in front, where the text of the target names its part.
  if (!pageUnit || !isDrawing(pageUnit)) return null;
  const tried = new Set<string>();
  return firstOf(tokensOf(passage), (token) => {
    if (tried.has(token.text)) return null;
    tried.add(token.text);
    if (!numeralAgrees(source, target, token.text)) return null;
    return firstOf(targetUnits, (unit) => {
      if (isDrawing(unit) || isOwnPlace(unit)) return null;
      const match: ReferenceNumeralOccurrence | undefined = numeralsOf(unit).occurrences.find(
        (item) => item.numeral === token.text
      );
      if (!match) return null;
      const named = { unit, start: match.start, end: match.end };
      return linkTo('numeral', target, named, `“${normalizeQuoteText(match.raw)}”`);
    });
  });
}

// ───── Claims ─────

interface ClaimPlace extends Found {
  number: number;
}

/** The claims of a document, each at the start of its text. */
const claimsOf = lazy((units: readonly Unit[]): readonly ClaimPlace[] => {
  const starts: number[] = [];
  let joined = '';
  for (const unit of units) {
    starts.push(joined.length);
    joined += `${unit.raw}\n`;
  }
  const places: ClaimPlace[] = [];
  for (const claim of parseClaims(joined)) {
    let index = starts.length - 1;
    while (index > 0 && starts[index] > claim.charStart) index -= 1;
    const unit = units[index];
    // The start of the claim as the text of its page has it. A claim that the page text does not
    // hold in this form has no place.
    const body = normalizeQuoteText(claim.text);
    const needle = [body.slice(0, 80), body.slice(0, 30)].find(
      (part) => part.length > 0 && unit.flat.includes(part)
    );
    if (!needle) continue;
    const start = unit.flat.indexOf(needle);
    places.push({ number: claim.number, unit, start, end: start + needle.length });
  }
  return places;
});

interface ClaimMention extends Found {
  claims: readonly number[];
}

const mentionCache = new WeakMap<Unit, Map<string, readonly ClaimMention[]>>();

/**
 * The sentences of a text that name a claim of `known`. The claim parser reads each sentence as a
 * claim that comes after the known claims: its parents are the claims that the sentence names.
 * A phrase that the parser does not know gives no mention, never a wrong claim.
 */
function claimMentionsOf(unit: Unit, known: readonly number[]): readonly ClaimMention[] {
  const key = known.join(',');
  const cached = mentionCache.get(unit)?.get(key);
  if (cached) return cached;

  const mentions: ClaimMention[] = [];
  if (known.length > 0) {
    const stubs = known.map((number) => `${number}. A.`).join('\n');
    const next = known[known.length - 1] + 1;
    let start = 0;
    for (const sentence of unit.flat.split(/(?<=[.!?;])\s/u)) {
      const end = start + sentence.length;
      if (/\d/.test(sentence)) {
        const parsed = parseClaims(`${stubs}\n${next}. ${sentence}`).find(
          (claim) => claim.number === next
        );
        if (parsed && parsed.dependencyStatus === 'parsed' && parsed.parents.length > 0) {
          mentions.push({ unit, start, end, claims: parsed.parents });
        }
      }
      start = end + 1;
    }
  }
  const byKey = mentionCache.get(unit) ?? new Map<string, readonly ClaimMention[]>();
  byKey.set(key, mentions);
  mentionCache.set(unit, byKey);
  return mentions;
}

/** The words that make "claim 1", selected alone, a phrase that the claim parser reads. */
const CLAIM_LEADS = ['Device according to ', 'Vorrichtung nach ', 'Dispositif selon '];

function claimMentionsIn(from: Front, passage: Unit, known: readonly number[]) {
  const mentions = claimMentionsOf(passage, known);
  if (mentions.length > 0 || !from.hasSelection) return mentions;
  return (
    firstOf(CLAIM_LEADS, (lead) => {
      const found = claimMentionsOf(unitOfSelection(lead + passage.flat), known);
      return found.length > 0 ? found : null;
    }) ?? mentions
  );
}

function claimLink(from: Front, target: PlaceLinkDocument): PlaceLinkTarget | null {
  const { passage, document: source } = from;
  if (!passage || !sameDocumentByName(source, target)) return null;
  const targetUnits = unitsOf(target);
  const numbersOf = (claims: readonly ClaimPlace[]) =>
    [...new Set(claims.map((claim) => claim.number))].sort((a, b) => a - b);

  // A sentence at the place in front that names a claim of the target.
  const targetClaims = claimsOf(targetUnits);
  const forward = firstOf(claimMentionsIn(from, passage, numbersOf(targetClaims)), (mention) =>
    firstOf(mention.claims, (number) => {
      const claim = targetClaims.find((item) => item.number === number);
      if (!claim || (source.path === target.path && isInFront(from, claim))) return null;
      return linkTo('claim', target, claim, `claim ${number}`, { extend: true });
    })
  );
  if (forward) return forward;

  // The way back: a claim at the place in front, where the text of the target names it.
  const sourceClaims = claimsOf(unitsOf(source));
  const inFront = new Set(
    sourceClaims.filter((claim) => isInFront(from, claim)).map((claim) => claim.number)
  );
  if (inFront.size === 0) return null;
  const known = numbersOf(sourceClaims);
  return firstOf(targetUnits, (unit) =>
    firstOf(claimMentionsOf(unit, known), (mention) => {
      const number = mention.claims.find((item) => inFront.has(item));
      if (number === undefined) return null;
      return linkTo('claim', target, mention, `the text on claim ${number}`);
    })
  );
}

// ───── The same words ─────

/** A text with this many words says more than the reference numerals in it. */
const MIN_WORDS_OF_PASSAGE = 4;
/** A shorter part of a passage can be in each text by chance: "at least one of the". */
const MIN_WORDS_OF_PART = 6;
const SHOWN_WORDS_CHARS = 60;

const finderOfPages = lazy((pages: ReadonlyMap<number, string>) =>
  createWordFinder({
    kind: 'pdf',
    pages: [...pages].map(([page, text]) => ({ sheet: page, text })),
  })
);
const finderOfText = recent(4, (text) =>
  createWordFinder({ kind: 'docx', paragraphs: text.split('\n') })
);

function finderOf(document: PlaceLinkDocument): WordFinder | null {
  if (document.pageTexts) return finderOfPages(document.pageTexts);
  return document.fullText !== undefined ? finderOfText(document.fullText) : null;
}

function shorten(text: string): string {
  if (text.length <= SHOWN_WORDS_CHARS) return text;
  return `${text.slice(0, text.lastIndexOf(' ', SHOWN_WORDS_CHARS))}…`;
}

function wordsLink(from: Front, target: PlaceLinkDocument, size: 'long' | 'short') {
  const { passage, document: source } = from;
  // A page in front holds many sentences. Only a selection or a paragraph is one place.
  if (!passage || !from.isPart || !sameDocumentByName(source, target)) return null;
  if (source.path === target.path && !target.pageTexts) return null;
  const isLong = countWords(passage.raw) >= MIN_WORDS_OF_PASSAGE;
  if (isLong !== (size === 'long')) return null;
  const finder = finderOf(target);
  if (!finder) return null;

  const link = (found: SameWords | undefined, isPart: boolean): PlaceLinkTarget | null => {
    const places = (found?.places ?? []).filter(
      ({ parts }) => source.path !== target.path || parts[0].sheet !== (source.page ?? 1)
    );
    if (!found || places.length === 0) return null;
    const { sheet, quote, prefix, suffix } = places[0].parts[0];
    return {
      kind: 'words',
      path: target.path,
      ...(sheet === undefined ? {} : { page: sheet }),
      quote,
      ...(prefix ? { prefix } : {}),
      ...(suffix ? { suffix } : {}),
      label: isPart ? `the same words “${shorten(found.words)}”` : 'the same words',
      ...(places.length > 1 ? { note: `The first of ${places.length} places` } : {}),
    };
  };
  const all = link(finder.find(passage.raw), false);
  if (all || !isLong) return all;
  return link(finder.findLongest(passage.raw, MIN_WORDS_OF_PART), true);
}

// ───── The resolver ─────

/**
 * The place of `target` that matches the place in front of `source`, or null. The order: an
 * annotation, a citation with a document, a figure, the same words of a sentence, a reference
 * numeral, a claim, the same words of a short selection.
 */
export function resolvePlaceLink(
  source: PlaceLinkDocument,
  target: PlaceLinkDocument,
  annotations: readonly PlaceLinkAnnotation[] = []
): PlaceLinkTarget | null {
  const [paragraph] = source.visibleParagraphs ?? [];
  if (paragraph && !source.activeText?.trim()) {
    return (
      linkFrom(frontOf(source, paragraph), target, annotations) ??
      linkFrom(frontOf(source, source.visibleParagraphs?.join('\n')), target, annotations)
    );
  }
  return linkFrom(frontOf(source), target, annotations);
}

function linkFrom(
  from: Front,
  target: PlaceLinkDocument,
  annotations: readonly PlaceLinkAnnotation[]
): PlaceLinkTarget | null {
  return (
    annotationLink(from, target, annotations) ??
    citationLink(from, target) ??
    figureLink(from, target) ??
    wordsLink(from, target, 'long') ??
    numeralLink(from, target) ??
    claimLink(from, target) ??
    wordsLink(from, target, 'short')
  );
}

/** The two arrows of the divider. A pane with no document gives no link. */
export function resolvePlaceLinks(
  left: PlaceLinkDocument | null,
  right: PlaceLinkDocument | null,
  annotations: readonly PlaceLinkAnnotation[] = []
): PlaceLinks {
  if (!left || !right) return { leftToRight: null, rightToLeft: null };
  return {
    leftToRight: resolvePlaceLink(left, right, annotations),
    rightToLeft: resolvePlaceLink(right, left, annotations),
  };
}
