/**
 * The pure math of the PDF pane: which pages to draw, at which scale, and where the drawings start.
 * No import of pdf.js at runtime, so that it runs in a plain unit test.
 */

// ───── Which pages to draw ─────

/** Pages are 1-based and both ends are included. */
export interface PageRange {
  first: number;
  last: number;
}

export const PAGE_OVERSCAN = 2;
export const MAX_DRAWN_PAGES = 5;

export function visiblePageRange(visiblePages: Iterable<number>): PageRange | null {
  let first = Infinity;
  let last = -Infinity;
  for (const page of visiblePages) {
    if (page < first) first = page;
    if (page > last) last = page;
  }
  return first === Infinity ? null : { first, last };
}

/**
 * The pages to draw: every visible page, plus pages before and after it while the total stays
 * within `maxPages`. A visible page is never left out, also when more than `maxPages` show at once.
 */
export function computePageWindow(input: {
  visible: PageRange | null;
  pageCount: number;
  overscan?: number;
  maxPages?: number;
}): PageRange | null {
  const { visible, pageCount, overscan = PAGE_OVERSCAN, maxPages = MAX_DRAWN_PAGES } = input;
  if (!visible || pageCount < 1) return null;
  let first = Math.max(1, Math.min(visible.first, pageCount));
  let last = Math.max(first, Math.min(visible.last, pageCount));
  let budget = Math.max(0, maxPages - (last - first + 1));

  for (let step = 0; step < overscan && budget > 0; step += 1) {
    if (last < pageCount) {
      last += 1;
      budget -= 1;
    }
    if (first > 1 && budget > 0) {
      first -= 1;
      budget -= 1;
    }
  }
  return { first, last };
}

export function isInRange(range: PageRange | null, page: number): boolean {
  return range !== null && page >= range.first && page <= range.last;
}

/** The page that shows the most of itself. The earlier page wins a tie. */
export function mostVisiblePage(visibleHeights: ReadonlyMap<number, number>): number | null {
  let best: number | null = null;
  let bestHeight = 0;
  for (const [page, height] of visibleHeights) {
    if (height <= 0) continue;
    if (best === null || height > bestHeight || (height === bestHeight && page < best)) {
      best = page;
      bestHeight = height;
    }
  }
  return best;
}

// ───── Scale ─────

/** CSS pixels for one PDF point at true size (96 dpi over 72 dpi). */
export const TRUE_SIZE_SCALE = 96 / 72;
export const MIN_SCALE = 0.25 * TRUE_SIZE_SCALE;
export const MAX_SCALE = 5 * TRUE_SIZE_SCALE;
const ZOOM_STOPS = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 2.5, 3, 4, 5];

export function clampScale(scale: number): number {
  if (!Number.isFinite(scale)) return TRUE_SIZE_SCALE;
  return Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale));
}

/** The scale (CSS pixels for one PDF point) at which a page fills the width of the pane. */
export function fitWidthScale(paneWidth: number, pageWidth: number, sidePadding: number): number {
  if (pageWidth <= 0) return TRUE_SIZE_SCALE;
  return clampScale(Math.max(120, paneWidth - 2 * sidePadding) / pageWidth);
}

/** The zoom that the toolbar shows: 100 is the true size of the paper. */
export function zoomPercent(scale: number): number {
  return Math.round((scale / TRUE_SIZE_SCALE) * 100);
}

/** The next zoom stop above or below the scale. */
export function nextZoomScale(scale: number, direction: 'in' | 'out'): number {
  const zoom = scale / TRUE_SIZE_SCALE;
  const tolerance = 0.005;
  const stop =
    direction === 'in'
      ? ZOOM_STOPS.find((candidate) => candidate > zoom + tolerance)
      : [...ZOOM_STOPS].reverse().find((candidate) => candidate < zoom - tolerance);
  return clampScale((stop ?? zoom) * TRUE_SIZE_SCALE);
}

/** About 4096 × 4096. A larger canvas costs too much memory and some GPUs refuse it. */
export const MAX_CANVAS_PIXELS = 16_777_216;

/**
 * The bitmap size of a page canvas: sharp on a HiDPI screen, but never above the pixel limit.
 * `outputScale` is the number of bitmap pixels for one CSS pixel.
 */
export function canvasBitmapSize(
  cssWidth: number,
  cssHeight: number,
  devicePixelRatio: number,
  maxPixels: number = MAX_CANVAS_PIXELS
): { width: number; height: number; outputScale: number } {
  const wanted = Math.max(1, devicePixelRatio);
  const largest = Math.sqrt(maxPixels / Math.max(1, cssWidth * cssHeight));
  const outputScale = Math.min(wanted, largest);
  return {
    width: Math.max(1, Math.floor(cssWidth * outputScale)),
    height: Math.max(1, Math.floor(cssHeight * outputScale)),
    outputScale,
  };
}

// ───── Where the drawings start ─────

export interface TextItemLike {
  str: string;
  hasEOL?: boolean;
}

/** The lines of a page, from the text items of pdf.js. */
export function linesFromTextItems(items: readonly TextItemLike[]): string[] {
  const lines: string[] = [];
  let line = '';
  for (const item of items) {
    line += item.str;
    if (item.hasEOL) {
      lines.push(line);
      line = '';
    }
  }
  if (line) lines.push(line);
  return lines.map((text) => text.trim()).filter(Boolean);
}

// "Drawings", "Figures", "Fig. 1", and the same in German and French (the EPO languages).
const DRAWINGS_BOOKMARK =
  /^\s*(drawings?|figures?|figs?\.?|zeichnung(en)?|figur(en)?|abbildung(en)?|dessins?|planches?)(\b|$)/i;
// A line that is only a figure label: "Fig. 1", "FIG. 2A", "Figure 3(b)", "Figur 4".
const FIGURE_LABEL_LINE = /^(fig(ure|ur)?s?\.?)\s*\d+\s*\(?[a-z]?\)?\s*[.:]?$/i;
// A line that is only the heading of the drawings.
const DRAWINGS_HEADING_LINE = /^(drawings|zeichnungen|dessins)$/i;
// The sheet line of a US drawing page: "Sheet 3 of 12".
const SHEET_MARKER = /\bsheet\s+\d+\s+of\s+\d+\b/i;

export interface PageTextFacts {
  wordCount: number;
  /** A figure label, a "Drawings" heading or a sheet line, alone on its line. */
  hasDrawingMark: boolean;
}

export function readPageText(lines: readonly string[]): PageTextFacts {
  let wordCount = 0;
  let hasDrawingMark = false;
  for (const line of lines) {
    const text = line.trim();
    if (!text) continue;
    wordCount += text.split(/\s+/).length;
    if (
      FIGURE_LABEL_LINE.test(text) ||
      DRAWINGS_HEADING_LINE.test(text) ||
      SHEET_MARKER.test(text)
    ) {
      hasDrawingMark = true;
    }
  }
  return { wordCount, hasDrawingMark };
}

// A drawing page has labels and numerals, and a flow chart has short texts in its boxes.
// A page of description or claims has 400 words or more.
const MAX_WORDS_ON_DRAWING_PAGE = 220;
// The front page has the abstract and can show one figure with its label. Be stricter there.
const MAX_WORDS_ON_FIRST_PAGE_DRAWING = 60;
const MAX_WORDS_ON_LOW_TEXT_PAGE = 12;
const MIN_WORDS_ON_TEXT_PAGE = 120;
// After a low-text page, look this many pages further for a page with a figure label.
const LOW_TEXT_LOOKAHEAD = 3;

export interface OutlineEntryLike {
  title: string;
  items?: readonly OutlineEntryLike[];
}

export interface DrawingPageSource<TEntry extends OutlineEntryLike = OutlineEntryLike> {
  pageCount: number;
  /** The bookmarks of the file, or an empty list. */
  getOutline(): Promise<readonly TEntry[]>;
  /** The page a bookmark points to, or null. */
  resolveOutlinePage(entry: TEntry): Promise<number | null>;
  /** The text lines of a page. A scanned page gives an empty list. */
  getPageLines(pageNumber: number): Promise<readonly string[]>;
}

export interface DrawingPage {
  page: number;
  reason: 'bookmark' | 'figure-label' | 'low-text';
}

export interface DetectDrawingOptions {
  signal?: AbortSignal;
  /** Called between two pages, so that the search gives way to the drawing of visible pages. */
  pause?: () => Promise<void>;
}

async function drawingPageFromOutline<TEntry extends OutlineEntryLike>(
  source: DrawingPageSource<TEntry>,
  entries: readonly TEntry[]
): Promise<number | null> {
  for (const entry of entries) {
    if (DRAWINGS_BOOKMARK.test(entry.title)) {
      const page = await source.resolveOutlinePage(entry);
      if (page !== null && page >= 1 && page <= source.pageCount) return page;
    }
    if (entry.items?.length) {
      const page = await drawingPageFromOutline(source, entry.items as readonly TEntry[]);
      if (page !== null) return page;
    }
  }
  return null;
}

/**
 * Finds the first drawing page of a patent PDF. It tries, in this order:
 * 1. a bookmark "Drawings" or "Figures",
 * 2. the first page with little text and a figure label ("Fig. 1"), a "Drawings" heading or a sheet line,
 * 3. the first page with almost no text after a page of text (scanned drawings in a text PDF).
 *
 * It returns null when it finds none. It never guesses in a file that has no text at all.
 * A failure to read the bookmarks or a page is not an error: the search goes on without it.
 */
export async function detectFirstDrawingPage<TEntry extends OutlineEntryLike>(
  source: DrawingPageSource<TEntry>,
  options: DetectDrawingOptions = {}
): Promise<DrawingPage | null> {
  const { signal, pause } = options;

  try {
    const page = await drawingPageFromOutline(source, await source.getOutline());
    if (page !== null) return { page, reason: 'bookmark' };
  } catch {
    // Damaged bookmarks: use the text of the pages.
  }

  let sawTextPage = false;
  let lowTextCandidate: number | null = null;
  let lookahead = 0;

  for (let page = 1; page <= source.pageCount; page += 1) {
    if (signal?.aborted) return null;
    let facts: PageTextFacts;
    try {
      facts = readPageText(await source.getPageLines(page));
    } catch {
      continue;
    }

    const wordLimit = page === 1 ? MAX_WORDS_ON_FIRST_PAGE_DRAWING : MAX_WORDS_ON_DRAWING_PAGE;
    if (facts.hasDrawingMark && facts.wordCount <= wordLimit) {
      return { page, reason: 'figure-label' };
    }

    if (lowTextCandidate !== null) {
      lookahead -= 1;
      if (lookahead === 0) break;
    } else if (sawTextPage && facts.wordCount <= MAX_WORDS_ON_LOW_TEXT_PAGE) {
      lowTextCandidate = page;
      lookahead = LOW_TEXT_LOOKAHEAD;
    }
    if (facts.wordCount >= MIN_WORDS_ON_TEXT_PAGE) sawTextPage = true;

    if (pause) await pause();
  }

  return lowTextCandidate !== null ? { page: lowTextCandidate, reason: 'low-text' } : null;
}
