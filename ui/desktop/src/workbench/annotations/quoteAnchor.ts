import { type QuadRect, rectToQuad } from './annotationTypes';

/**
 * Quote anchors on the text of a PDF page.
 *
 * The text of a page is the list of the spans of its pdf.js text layer, in their order. This is
 * the one text source of the app (ADR 0002). `patbeam-mcp` builds its page text from the same
 * pdf.js items with the same rule (`buildPageTextFromPdfItems`), so a quote that `find_passage`
 * gives is found here, and a quote made here is found by `read_annotation`.
 *
 * The rule: adjacent spans are apart by one space, each run of white space is one space, and a
 * soft hyphen is not text.
 *
 * M1 finds a quote exactly (after that white space rule). A quote that is not on the page, or
 * that is there twice with nothing to tell the two apart, is "not found". No function here
 * guesses a place.
 */

/** One span of the text layer: the text of one pdf.js text item. */
export interface TextSpan {
  text: string;
  /** True when a line ends after this span (a `<br>` follows it in the text layer). */
  eol?: boolean;
}

/** A span with its box in PDF points, origin at the top left of the page. */
export interface PageTextSpan extends TextSpan {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** A run of characters in one span: `start` to `end` are offsets in the text of the span. */
export interface TextSegment {
  span: number;
  start: number;
  end: number;
}

export interface QuoteTarget {
  quote: string;
  prefix?: string;
  suffix?: string;
}

export type QuoteMatchMode = 'exact' | 'whitespace-normalized';

export type QuoteMissReason = 'empty-quote' | 'not-found' | 'ambiguous';

export type QuoteLocation =
  | { found: true; mode: QuoteMatchMode; segments: TextSegment[] }
  | {
      found: false;
      reason: QuoteMissReason;
      /** Each place of the quote when it is there more than once. Empty for the other reasons. */
      candidates: TextSegment[][];
    };

export type QuoteMatch =
  | { found: true; mode: QuoteMatchMode; quads: number[][]; segments: TextSegment[] }
  | { found: false; reason: QuoteMissReason };

/** The length of `prefix` and `suffix` of an anchor. `patbeam-mcp` uses the same length. */
export const ANCHOR_CONTEXT_CHARS = 64;

const MAX_OCCURRENCES = 500;
const MAX_CANDIDATES = 20;
const SOFT_HYPHEN = 0x00ad;

/** The white space of the JavaScript `\s` class, as `patbeam-mcp` uses it. */
function isWhiteSpaceCode(code: number): boolean {
  if (code === 32 || (code >= 9 && code <= 13)) return true;
  if (code < 0xa0) return false;
  return (
    code === 0xa0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000 ||
    code === 0xfeff
  );
}

/** Each run of white space becomes one space, a soft hyphen goes, the ends are trimmed. */
export function normalizeQuoteText(value: string): string {
  return value.replace(/­/g, '').replace(/\s+/gu, ' ').trim();
}

interface PageTextIndex {
  /** The page text as `patbeam-mcp` builds it: a space between spans, a line feed at a line end. */
  raw: string;
  /** The raw text after the white space rule. A match is a position in this text. */
  text: string;
  /** For each character of `text`: its span, or -1 for a space. */
  spanOf: Int32Array;
  /** For each character of `text`: its offset in the text of its span. */
  offsetOf: Int32Array;
  /** For each character of `text`: its position in `raw`. */
  rawOf: Int32Array;
}

const indexCache = new WeakMap<readonly TextSpan[], PageTextIndex>();

function buildIndex(spans: readonly TextSpan[]): PageTextIndex {
  let capacity = 0;
  for (const span of spans) capacity += span.text.length + 2;

  const rawSpan = new Int32Array(capacity);
  const rawOffset = new Int32Array(capacity);
  const parts: string[] = [];
  let rawLength = 0;
  let lastCode = -1;

  for (let index = 0; index < spans.length; index += 1) {
    const { text, eol } = spans[index];
    if (text.length > 0) {
      if (lastCode !== -1 && !isWhiteSpaceCode(lastCode) && !isWhiteSpaceCode(text.charCodeAt(0))) {
        parts.push(' ');
        rawSpan[rawLength] = -1;
        rawLength += 1;
      }
      parts.push(text);
      for (let offset = 0; offset < text.length; offset += 1) {
        rawSpan[rawLength] = index;
        rawOffset[rawLength] = offset;
        rawLength += 1;
      }
      lastCode = text.charCodeAt(text.length - 1);
    }
    if (eol && lastCode !== -1 && lastCode !== 10) {
      parts.push('\n');
      rawSpan[rawLength] = -1;
      rawLength += 1;
      lastCode = 10;
    }
  }
  const raw = parts.join('');

  const spanOf = new Int32Array(rawLength);
  const offsetOf = new Int32Array(rawLength);
  const rawOf = new Int32Array(rawLength);
  const codes: number[] = [];
  let length = 0;
  let pendingSpaceAt = -1;

  for (let at = 0; at < rawLength; at += 1) {
    const code = raw.charCodeAt(at);
    if (code === SOFT_HYPHEN) continue;
    if (isWhiteSpaceCode(code)) {
      if (length > 0 && pendingSpaceAt === -1) pendingSpaceAt = at;
      continue;
    }
    if (pendingSpaceAt !== -1) {
      codes.push(32);
      spanOf[length] = -1;
      rawOf[length] = pendingSpaceAt;
      length += 1;
      pendingSpaceAt = -1;
    }
    codes.push(code);
    spanOf[length] = rawSpan[at];
    offsetOf[length] = rawOffset[at];
    rawOf[length] = at;
    length += 1;
  }

  // `String.fromCharCode` takes a limited number of arguments: join the text in parts.
  let text = '';
  for (let at = 0; at < codes.length; at += 8192) {
    text += String.fromCharCode(...codes.slice(at, at + 8192));
  }

  return {
    raw,
    text,
    spanOf: spanOf.subarray(0, length),
    offsetOf: offsetOf.subarray(0, length),
    rawOf: rawOf.subarray(0, length),
  };
}

function indexOf(spans: readonly TextSpan[]): PageTextIndex {
  let index = indexCache.get(spans);
  if (!index) {
    index = buildIndex(spans);
    indexCache.set(spans, index);
  }
  return index;
}

/** The text of a page after the white space rule: the text that a quote is found in. */
export function pageTextOfSpans(spans: readonly TextSpan[]): string {
  return indexOf(spans).text;
}

function segmentsOfRange(index: PageTextIndex, start: number, end: number): TextSegment[] {
  const segments: TextSegment[] = [];
  let current: TextSegment | null = null;
  for (let at = start; at < end; at += 1) {
    const span = index.spanOf[at];
    if (span < 0) continue;
    const offset = index.offsetOf[at];
    if (current && current.span === span) {
      current.end = offset + 1;
    } else {
      current = { span, start: offset, end: offset + 1 };
      segments.push(current);
    }
  }
  return segments;
}

/** How many characters before `at` agree with the end of `prefix`. */
function agreementBefore(text: string, at: number, prefix: string): number {
  let textAt = at - 1;
  if (textAt >= 0 && text.charCodeAt(textAt) === 32) textAt -= 1;
  let prefixAt = prefix.length - 1;
  let count = 0;
  while (textAt >= 0 && prefixAt >= 0 && text.charCodeAt(textAt) === prefix.charCodeAt(prefixAt)) {
    textAt -= 1;
    prefixAt -= 1;
    count += 1;
  }
  return count;
}

/** How many characters from `at` agree with the start of `suffix`. */
function agreementAfter(text: string, at: number, suffix: string): number {
  let textAt = at;
  if (textAt < text.length && text.charCodeAt(textAt) === 32) textAt += 1;
  let suffixAt = 0;
  while (
    textAt < text.length &&
    suffixAt < suffix.length &&
    text.charCodeAt(textAt) === suffix.charCodeAt(suffixAt)
  ) {
    textAt += 1;
    suffixAt += 1;
  }
  return suffixAt;
}

/**
 * Finds the quote in the text of a page and gives the characters of each span that it covers.
 *
 * - One place: found.
 * - More than one place: `prefix` and `suffix` choose. The place with the most agreement wins.
 *   With no context, or with two places that agree equally, the answer is `ambiguous`.
 * - No place: `not-found`.
 */
export function locateQuoteInSpans(spans: readonly TextSpan[], target: QuoteTarget): QuoteLocation {
  const quote = normalizeQuoteText(target.quote ?? '');
  if (!quote) return { found: false, reason: 'empty-quote', candidates: [] };

  const index = indexOf(spans);
  const { text } = index;
  const places: number[] = [];
  for (
    let at = text.indexOf(quote);
    at !== -1 && places.length < MAX_OCCURRENCES;
    at = text.indexOf(quote, at + 1)
  ) {
    places.push(at);
  }
  if (places.length === 0) return { found: false, reason: 'not-found', candidates: [] };

  let chosen = places[0];
  if (places.length > 1) {
    const prefix = normalizeQuoteText(target.prefix ?? '');
    const suffix = normalizeQuoteText(target.suffix ?? '');
    let best = -1;
    let bestScore = 0;
    let isTie = true;
    if (prefix || suffix) {
      for (const at of places) {
        const score =
          agreementBefore(text, at, prefix) + agreementAfter(text, at + quote.length, suffix);
        if (score > bestScore) {
          best = at;
          bestScore = score;
          isTie = false;
        } else if (score === bestScore) {
          isTie = true;
        }
      }
    }
    if (best === -1 || isTie) {
      return {
        found: false,
        reason: 'ambiguous',
        candidates: places
          .slice(0, MAX_CANDIDATES)
          .map((at) => segmentsOfRange(index, at, at + quote.length)),
      };
    }
    chosen = best;
  }

  const end = chosen + quote.length;
  const rawSlice = index.raw.slice(index.rawOf[chosen], index.rawOf[end - 1] + 1);
  const mode: QuoteMatchMode =
    rawSlice === target.quote || rawSlice === target.quote.trim()
      ? 'exact'
      : 'whitespace-normalized';
  return { found: true, mode, segments: segmentsOfRange(index, chosen, end) };
}

/** True when the two boxes are parts of the same line, the second after the first. */
function isSameLine(a: QuadRect, b: QuadRect): boolean {
  const overlap = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y);
  if (overlap < Math.min(a.height, b.height) * 0.5) return false;
  const gap = b.x - (a.x + a.width);
  const lineHeight = Math.max(a.height, b.height);
  return gap <= lineHeight * 2 && b.x + b.width >= a.x - lineHeight * 0.5;
}

/** Joins the boxes of one line into one quad. The boxes come in reading order. */
export function mergeRectsIntoLineQuads(rects: readonly QuadRect[]): number[][] {
  const lines: QuadRect[] = [];
  for (const rect of rects) {
    if (!(rect.width > 0 && rect.height > 0)) continue;
    const line = lines[lines.length - 1];
    if (line && isSameLine(line, rect)) {
      const left = Math.min(line.x, rect.x);
      const top = Math.min(line.y, rect.y);
      line.width = Math.max(line.x + line.width, rect.x + rect.width) - left;
      line.height = Math.max(line.y + line.height, rect.y + rect.height) - top;
      line.x = left;
      line.y = top;
    } else {
      lines.push({ ...rect });
    }
  }
  return lines.map(rectToQuad);
}

/**
 * The quads of segments from the boxes of their spans. A part of a span gets its share of the
 * width of the span by characters. In the page, `measureSegmentsInTextLayer` gives exact boxes.
 */
export function quadsFromSegments(
  spans: readonly PageTextSpan[],
  segments: readonly TextSegment[]
): number[][] {
  const rects: QuadRect[] = [];
  for (const segment of segments) {
    const span = spans[segment.span];
    if (!span || span.text.length === 0) continue;
    const from = Math.max(0, segment.start) / span.text.length;
    const to = Math.min(span.text.length, segment.end) / span.text.length;
    rects.push({
      x: span.x + span.width * from,
      y: span.y,
      width: span.width * (to - from),
      height: span.height,
    });
  }
  return mergeRectsIntoLineQuads(rects);
}

/**
 * Finds a quote in the spans of a page: exactly, then with each run of white space as one space
 * (a line wrap is such a run). `prefix` and `suffix` tell a repeated phrase apart.
 * It gives `{ found: false }` when the quote is gone or when its place is not certain.
 */
export function matchQuoteInSpans(spans: readonly PageTextSpan[], target: QuoteTarget): QuoteMatch {
  const location = locateQuoteInSpans(spans, target);
  if (!location.found) return { found: false, reason: location.reason };
  return {
    found: true,
    mode: location.mode,
    quads: quadsFromSegments(spans, location.segments),
    segments: location.segments,
  };
}

export interface SegmentAnchor {
  quote: string;
  prefix: string;
  suffix: string;
  /** The segments of the quote with no white space at its two ends. */
  segments: TextSegment[];
}

/** The quote of selected segments, with the text before and after it. Null for white space only. */
export function anchorFromSegments(
  spans: readonly TextSpan[],
  segments: readonly TextSegment[]
): SegmentAnchor | null {
  if (segments.length === 0) return null;
  const index = indexOf(spans);
  const first = segments[0];
  const last = segments[segments.length - 1];
  const count = index.text.length;

  let start = -1;
  for (let at = 0; at < count; at += 1) {
    const span = index.spanOf[at];
    if (span > first.span || (span === first.span && index.offsetOf[at] >= first.start)) {
      start = at;
      break;
    }
  }
  let end = -1;
  for (let at = count - 1; at >= 0; at -= 1) {
    const span = index.spanOf[at];
    if (span < 0) continue;
    if (span < last.span || (span === last.span && index.offsetOf[at] < last.end)) {
      end = at + 1;
      break;
    }
  }
  if (start === -1 || end <= start) return null;

  return {
    quote: index.text.slice(start, end),
    prefix: index.text.slice(Math.max(0, start - ANCHOR_CONTEXT_CHARS), start).trim(),
    suffix: index.text.slice(end, end + ANCHOR_CONTEXT_CHARS).trim(),
    segments: segmentsOfRange(index, start, end),
  };
}

// ───── The text layer of pdf.js ─────

/** The spans of a text layer, with the text node of each span. */
export interface TextLayerText {
  layer: HTMLElement;
  spans: TextSpan[];
  nodes: Text[];
}

/**
 * Reads the spans of a pdf.js text layer in their order. It reads text only, no layout.
 * pdf.js makes one `<span>` with one text node for each text item, and a `<br>` at a line end.
 */
export function readTextLayer(layer: HTMLElement): TextLayerText {
  const spans: TextSpan[] = [];
  const nodes: Text[] = [];
  for (const element of layer.querySelectorAll('span, br')) {
    if (element.tagName === 'BR') {
      const previous = spans[spans.length - 1];
      if (previous) previous.eol = true;
      continue;
    }
    const node = element.firstChild;
    if (!node || node.nodeType !== 3 || element.childNodes.length !== 1) continue;
    const text = node.nodeValue ?? '';
    if (text.length === 0) continue;
    spans.push({ text });
    nodes.push(node as Text);
  }
  return { layer, spans, nodes };
}

function pageElementOf(layer: HTMLElement): Element {
  return layer.closest('.pb-pdf-page') ?? layer;
}

/**
 * The exact boxes of segments, read from the layout of the text layer, as line quads in PDF
 * points. `pageScale` is the CSS pixels for one PDF point of the page (`PdfPaneHandle.getPageScale`).
 */
export function measureSegmentsInTextLayer(
  pageText: TextLayerText,
  segments: readonly TextSegment[],
  pageScale: number
): number[][] {
  if (!(pageScale > 0) || segments.length === 0) return [];
  const origin = pageElementOf(pageText.layer).getBoundingClientRect();
  const range = pageText.layer.ownerDocument.createRange();
  if (typeof range.getClientRects !== 'function') return [];

  const rects: QuadRect[] = [];
  for (const segment of segments) {
    const node = pageText.nodes[segment.span];
    if (!node || !node.isConnected) continue;
    const length = node.length;
    range.setStart(node, Math.min(length, Math.max(0, segment.start)));
    range.setEnd(node, Math.min(length, Math.max(0, segment.end)));
    for (const rect of range.getClientRects()) {
      rects.push({
        x: (rect.left - origin.left) / pageScale,
        y: (rect.top - origin.top) / pageScale,
        width: rect.width / pageScale,
        height: rect.height / pageScale,
      });
    }
  }
  return mergeRectsIntoLineQuads(rects);
}

/** The minimal part of a DOM range that the anchor code uses. */
interface RangeLike {
  readonly collapsed: boolean;
  readonly startContainer: Node;
  readonly startOffset: number;
  readonly endContainer: Node;
  readonly endOffset: number;
  comparePoint(node: Node, offset: number): number;
}

interface SelectionLike {
  readonly rangeCount: number;
  getRangeAt(index: number): RangeLike;
}

/** The characters of each span of the layer that the range covers. */
export function segmentsOfRangeInTextLayer(
  pageText: TextLayerText,
  range: RangeLike
): TextSegment[] {
  const segments: TextSegment[] = [];
  if (range.collapsed) return segments;
  for (let span = 0; span < pageText.nodes.length; span += 1) {
    const node = pageText.nodes[span];
    const length = node.length;
    let isBefore: boolean;
    let isAfter: boolean;
    try {
      isBefore = range.comparePoint(node, length) < 0;
      isAfter = range.comparePoint(node, 0) > 0;
    } catch {
      // The node is not in the document of the range.
      continue;
    }
    if (isBefore) continue;
    if (isAfter) break;
    const start = range.startContainer === node ? range.startOffset : 0;
    const end = range.endContainer === node ? range.endOffset : length;
    if (end > start) segments.push({ span, start, end });
  }
  return segments;
}

export interface SelectionAnchor extends SegmentAnchor {
  /** One `[x, y, width, height]` for each line, in PDF points, origin at the top left of the page. */
  quads: number[][];
}

/**
 * The anchor of the selected text of one page: the quote with each run of white space as one
 * space, the text before and after it, and the line quads in PDF points.
 *
 * `pageScale` is the CSS pixels for one PDF point of the page. A selection that goes on to the
 * next page ends at the end of this page. Null when the selection has no text of this layer.
 */
export function anchorFromSelection(
  selection: SelectionLike | RangeLike,
  textLayer: HTMLElement,
  pageScale: number,
  pageText: TextLayerText = readTextLayer(textLayer)
): SelectionAnchor | null {
  let range: RangeLike;
  if ('getRangeAt' in selection) {
    if (selection.rangeCount === 0) return null;
    range = selection.getRangeAt(0);
  } else {
    range = selection;
  }
  const anchor = anchorFromSegments(pageText.spans, segmentsOfRangeInTextLayer(pageText, range));
  if (!anchor) return null;
  return {
    ...anchor,
    quads: measureSegmentsInTextLayer(pageText, anchor.segments, pageScale),
  };
}

// ───── The crop of a figure box ─────

export interface CanvasRegion {
  sx: number;
  sy: number;
  sw: number;
  sh: number;
}

/**
 * The pixels of a canvas that a box in PDF points covers, kept inside the canvas.
 * Null for a box with no size, or one that is fully outside the page.
 */
export function canvasRegionOfRect(
  canvasWidth: number,
  canvasHeight: number,
  rect: QuadRect,
  pixelsPerPoint: number
): CanvasRegion | null {
  const values = [rect.x, rect.y, rect.width, rect.height, pixelsPerPoint];
  if (!values.every((value) => Number.isFinite(value)) || !(pixelsPerPoint > 0)) return null;
  // A box that the person drew to the left or up has a negative size.
  const left = Math.min(rect.x, rect.x + rect.width) * pixelsPerPoint;
  const top = Math.min(rect.y, rect.y + rect.height) * pixelsPerPoint;
  const right = Math.max(rect.x, rect.x + rect.width) * pixelsPerPoint;
  const bottom = Math.max(rect.y, rect.y + rect.height) * pixelsPerPoint;

  const sx = Math.min(canvasWidth, Math.max(0, Math.floor(left)));
  const sy = Math.min(canvasHeight, Math.max(0, Math.floor(top)));
  const sw = Math.min(canvasWidth, Math.max(0, Math.ceil(right))) - sx;
  const sh = Math.min(canvasHeight, Math.max(0, Math.ceil(bottom))) - sy;
  if (!(sw >= 1 && sh >= 1)) return null;
  return { sx, sy, sw, sh };
}

/** The longest side of a crop. A larger region is made smaller: the agent gets a light image. */
export const MAX_CROP_EDGE = 1600;

/**
 * The region of a drawn page as a PNG data URL, for a figure box.
 *
 * `rectPdfPoints` is the box in PDF points (origin at the top left of the page). `pageScale` is
 * the pixels of the canvas bitmap for one PDF point: `canvas.width / <page width in points>`.
 * The box is kept inside the canvas. Null for a box with no size, or when the canvas has no data.
 * It does not change the canvas of the page.
 */
export function cropCanvasRegionToPng(
  canvas: HTMLCanvasElement,
  rectPdfPoints: QuadRect,
  pageScale: number,
  maxEdge: number = MAX_CROP_EDGE
): string | null {
  const region = canvasRegionOfRect(canvas.width, canvas.height, rectPdfPoints, pageScale);
  if (!region) return null;
  const shrink = Math.min(1, maxEdge / Math.max(region.sw, region.sh));
  const width = Math.max(1, Math.round(region.sw * shrink));
  const height = Math.max(1, Math.round(region.sh * shrink));
  try {
    const target = canvas.ownerDocument.createElement('canvas');
    target.width = width;
    target.height = height;
    const context = target.getContext('2d');
    if (!context) return null;
    context.fillStyle = '#fff';
    context.fillRect(0, 0, width, height);
    context.imageSmoothingQuality = 'high';
    context.drawImage(canvas, region.sx, region.sy, region.sw, region.sh, 0, 0, width, height);
    const url = target.toDataURL('image/png');
    target.width = 0;
    target.height = 0;
    return url.startsWith('data:image/png') ? url : null;
  } catch {
    return null;
  }
}
