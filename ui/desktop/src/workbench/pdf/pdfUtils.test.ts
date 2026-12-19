import { describe, expect, it } from 'vitest';
import {
  MAX_CANVAS_PIXELS,
  MAX_DRAWN_PAGES,
  type DrawingPageSource,
  type OutlineEntryLike,
  canvasBitmapSize,
  computePageWindow,
  detectFirstDrawingPage,
  linesFromTextItems,
} from './pdfUtils';

const DESCRIPTION_PAGE = Array.from(
  { length: 45 },
  (_, line) =>
    `[00${10 + line}] The polishing pad (14) of Fig. 2 is held on the platen (12) and turns about the axis`
);
const CLAIMS_PAGE = Array.from(
  { length: 30 },
  (_, line) =>
    `${line + 1}. The apparatus of claim 1, wherein the pad comprises a groove of a given depth`
);
const SEARCH_REPORT_PAGE = Array.from(
  { length: 40 },
  (_, line) => `X WO 2016/041573 A1 figures 1-3, paragraph [00${line + 10}] relevant to claims 1-15`
);
const FRONT_PAGE = [
  '(19) Europäisches Patentamt (11) EP 3 000 000 A1',
  '(54) POLISHING APPARATUS',
  ...Array.from(
    { length: 12 },
    () => '(57) A polishing apparatus comprises a platen, a pad and a carrier head for a substrate'
  ),
  'Fig. 1',
];
const DRAWING_PAGE = ['EP 3 000 000 A1', '10', '12', '14', '16', 'Fig. 1', '18', '20', 'Fig. 2'];
const FLOW_CHART_PAGE = [
  'FIG. 5',
  'S1 Receive the substrate',
  'S2 Measure the thickness of the layer',
  'S3 Compare the thickness with the target value',
  'S4 Change the pressure of the carrier head',
  'S5 End',
];
const US_DRAWING_PAGE = [
  'U.S. Patent Jan. 7, 2020 Sheet 1 of 12 US 10,525,000 B2',
  '100',
  '102',
  '104',
];
const SCANNED_PAGE: string[] = [];

interface Entry extends OutlineEntryLike {
  page?: number | null;
  items?: Entry[];
}

/** A PDF as the detection sees it: its bookmarks and the text lines of each page. */
function pdf(pages: string[][], outline: Entry[] = []) {
  const readPages: number[] = [];
  const source: DrawingPageSource<Entry> = {
    pageCount: pages.length,
    getOutline: async () => outline,
    resolveOutlinePage: async (entry) => entry.page ?? null,
    getPageLines: async (pageNumber) => {
      readPages.push(pageNumber);
      return pages[pageNumber - 1];
    },
  };
  return { source, readPages };
}

function patent(options: { description: number; drawings: string[][]; after?: string[][] }) {
  return [
    FRONT_PAGE,
    ...Array.from({ length: options.description }, () => DESCRIPTION_PAGE),
    CLAIMS_PAGE,
    ...options.drawings,
    ...(options.after ?? []),
  ];
}

describe('detectFirstDrawingPage', () => {
  it('uses a "Drawings" bookmark, and does not read the text of any page', async () => {
    const { source, readPages } = pdf(patent({ description: 280, drawings: [DRAWING_PAGE] }), [
      { title: 'Bibliography', page: 1 },
      { title: 'Description', page: 2 },
      { title: 'Claims', page: 282 },
      { title: 'Drawings', page: 283 },
    ]);

    expect(await detectFirstDrawingPage(source)).toEqual({ page: 283, reason: 'bookmark' });
    expect(readPages).toEqual([]);
  });

  it('finds a nested "Figures" or "Zeichnungen" bookmark, but not "Brief description of the drawings"', async () => {
    const nested = pdf(patent({ description: 3, drawings: [DRAWING_PAGE] }), [
      {
        title: 'EP 3 000 000 A1',
        page: 1,
        items: [
          { title: 'Brief description of the drawings', page: 2 },
          { title: 'Zeichnungen', page: 6 },
        ],
      },
    ]);
    expect(await detectFirstDrawingPage(nested.source)).toEqual({ page: 6, reason: 'bookmark' });
  });

  it('falls back to the text when a bookmark points to no page', async () => {
    const { source } = pdf(patent({ description: 3, drawings: [DRAWING_PAGE] }), [
      { title: 'Drawings', page: null },
    ]);
    expect(await detectFirstDrawingPage(source)).toEqual({ page: 6, reason: 'figure-label' });
  });

  it('finds the first page with a figure label, past text pages that only mention "Fig. 2"', async () => {
    const { source } = pdf(
      patent({
        description: 20,
        drawings: [DRAWING_PAGE, FLOW_CHART_PAGE],
        after: [SEARCH_REPORT_PAGE],
      })
    );
    // Page 1 is the front page (abstract and one figure): it is not the drawings.
    expect(await detectFirstDrawingPage(source)).toEqual({ page: 23, reason: 'figure-label' });
  });

  it('knows a US drawing sheet ("Sheet 1 of 12") and a "DRAWINGS" heading', async () => {
    const us = pdf(patent({ description: 4, drawings: [US_DRAWING_PAGE] }));
    expect(await detectFirstDrawingPage(us.source)).toEqual({ page: 7, reason: 'figure-label' });

    const heading = pdf(patent({ description: 4, drawings: [['DRAWINGS', '1/3', '10', '12']] }));
    expect(await detectFirstDrawingPage(heading.source)).toEqual({
      page: 7,
      reason: 'figure-label',
    });
  });

  it('opens a drawings-only file at page 1', async () => {
    const { source } = pdf([DRAWING_PAGE, DRAWING_PAGE]);
    expect(await detectFirstDrawingPage(source)).toEqual({ page: 1, reason: 'figure-label' });
  });

  it('falls back to the first page with almost no text: scanned drawings in a text PDF', async () => {
    const { source, readPages } = pdf(
      patent({
        description: 10,
        drawings: [SCANNED_PAGE, ['3/3'], SCANNED_PAGE],
        after: Array.from({ length: 280 }, () => SEARCH_REPORT_PAGE),
      })
    );
    expect(await detectFirstDrawingPage(source)).toEqual({ page: 13, reason: 'low-text' });
    // It does not read the 280 pages that come after: the search stops a few pages past its find.
    expect(Math.max(...readPages)).toBeLessThanOrEqual(16);
  });

  it('prefers a labelled page that comes just after an empty page', async () => {
    const { source } = pdf(patent({ description: 5, drawings: [SCANNED_PAGE, DRAWING_PAGE] }));
    expect(await detectFirstDrawingPage(source)).toEqual({ page: 9, reason: 'figure-label' });
  });

  it('gives no page for a file with no text at all, and for a file with no drawings', async () => {
    const allScanned = pdf(Array.from({ length: 40 }, () => SCANNED_PAGE));
    expect(await detectFirstDrawingPage(allScanned.source)).toBeNull();

    const textOnly = pdf([FRONT_PAGE, DESCRIPTION_PAGE, DESCRIPTION_PAGE, CLAIMS_PAGE]);
    expect(await detectFirstDrawingPage(textOnly.source)).toBeNull();
  });

  it('survives a page or bookmarks that cannot be read, and stops when told to', async () => {
    const pages = patent({ description: 3, drawings: [DRAWING_PAGE] });
    const source: DrawingPageSource = {
      pageCount: pages.length,
      getOutline: async () => {
        throw new Error('damaged outline');
      },
      resolveOutlinePage: async () => null,
      getPageLines: async (pageNumber) => {
        if (pageNumber === 3) throw new Error('damaged page');
        return pages[pageNumber - 1];
      },
    };
    expect(await detectFirstDrawingPage(source)).toEqual({ page: 6, reason: 'figure-label' });

    const stopped = new AbortController();
    stopped.abort();
    expect(await detectFirstDrawingPage(source, { signal: stopped.signal })).toBeNull();
  });

  it('builds lines from pdf.js text items, so that "Fig." and "1" on one line make one label', () => {
    expect(
      linesFromTextItems([
        { str: 'Fig.' },
        { str: ' ' },
        { str: '1', hasEOL: true },
        { str: '12', hasEOL: true },
        { str: '' },
      ])
    ).toEqual(['Fig. 1', '12']);
  });
});

describe('computePageWindow', () => {
  const PAGE_COUNT = 300;

  it('draws at most 5 pages of a 300-page PDF at every scroll place, and always the visible ones', () => {
    for (let first = 1; first <= PAGE_COUNT; first += 1) {
      for (const visibleCount of [1, 2, 3]) {
        const last = Math.min(PAGE_COUNT, first + visibleCount - 1);
        const window = computePageWindow({ visible: { first, last }, pageCount: PAGE_COUNT });

        expect(window).not.toBeNull();
        const drawn = window!.last - window!.first + 1;
        expect(drawn).toBeLessThanOrEqual(MAX_DRAWN_PAGES);
        expect(window!.first).toBeLessThanOrEqual(first);
        expect(window!.last).toBeGreaterThanOrEqual(last);
        expect(window!.first).toBeGreaterThanOrEqual(1);
        expect(window!.last).toBeLessThanOrEqual(PAGE_COUNT);
      }
    }
  });

  it('gives one visible page two pages on each side, and fewer at the ends of the file', () => {
    expect(computePageWindow({ visible: { first: 150, last: 150 }, pageCount: 300 })).toEqual({
      first: 148,
      last: 152,
    });
    expect(computePageWindow({ visible: { first: 1, last: 1 }, pageCount: 300 })).toEqual({
      first: 1,
      last: 3,
    });
    expect(computePageWindow({ visible: { first: 300, last: 300 }, pageCount: 300 })).toEqual({
      first: 298,
      last: 300,
    });
  });

  it('never leaves a visible page blank when more than 5 pages show at a small zoom', () => {
    expect(computePageWindow({ visible: { first: 10, last: 17 }, pageCount: 300 })).toEqual({
      first: 10,
      last: 17,
    });
  });

  it('draws nothing when no page shows (a hidden tab), so that its canvases are released', () => {
    expect(computePageWindow({ visible: null, pageCount: 300 })).toBeNull();
  });
});

describe('canvasBitmapSize', () => {
  it('is sharp on a HiDPI screen and stays under the pixel limit at a high zoom', () => {
    expect(canvasBitmapSize(600, 848, 2)).toEqual({ width: 1200, height: 1696, outputScale: 2 });

    const huge = canvasBitmapSize(4000, 5657, 2);
    expect(huge.width * huge.height).toBeLessThanOrEqual(MAX_CANVAS_PIXELS);
    expect(huge.outputScale).toBeLessThan(2);
  });
});
