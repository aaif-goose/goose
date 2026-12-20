import { act, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { PDFDocumentProxy } from 'pdfjs-dist/types/src/display/api';
import { readTextLayer } from '../annotations/quoteAnchor';
import type { DarklineOcrPageResult } from '../tools/darkline';

const pdfMocks = vi.hoisted(() => {
  const openPdfMock = vi.fn();

  class FakeTextLayer {
    private textContentSource: { items?: Array<{ str?: string }> };
    private container: HTMLElement;

    constructor(params: { textContentSource: { items?: Array<{ str?: string }> }; container: HTMLElement }) {
      this.textContentSource = params.textContentSource;
      this.container = params.container;
    }

    async render(): Promise<void> {
      const items = this.textContentSource?.items ?? [];
      for (const item of items) {
        if (typeof item.str === 'string' && item.str.length > 0) {
          const span = this.container.ownerDocument.createElement('span');
          span.textContent = item.str;
          this.container.append(span);
        }
      }
    }

    cancel(): void {}
  }

  return { openPdfMock, FakeTextLayer };
});

vi.mock('pdfjs-dist', () => ({
  TextLayer: pdfMocks.FakeTextLayer,
}));

vi.mock('./pdfDocument', () => ({
  openPdf: pdfMocks.openPdfMock,
  isRenderCancelled: () => false,
  describePdfFailure: () => ({ kind: 'load-error', detail: 'error' }),
  drawingSourceOf: () => ({ numPages: 0, page: async () => ({ textLength: 0, imageOps: 0 }) }),
  whenIdle: async () => {},
}));

import { PdfPage } from './PdfPage';
import { PdfPane } from './PdfPane';

interface FakePageSpec {
  width?: number;
  height?: number;
  textItems: Array<{ str: string }>;
}

function createFakePdfDoc(pages: readonly FakePageSpec[]): PDFDocumentProxy {
  const getPage = vi.fn(async (pageNumber: number) => {
    const spec = pages[pageNumber - 1] ?? { textItems: [] };
    const width = spec.width ?? 595;
    const height = spec.height ?? 842;
    return {
      getViewport: ({ scale }: { scale: number }) => ({
        width: width * scale,
        height: height * scale,
      }),
      getTextContent: vi.fn(async () => ({ items: spec.textItems })),
      render: vi.fn(() => ({ promise: Promise.resolve(), cancel: vi.fn() })),
      cleanup: vi.fn(),
    };
  });

  return {
    numPages: pages.length,
    getPage,
    loadingTask: { destroy: vi.fn(async () => {}) },
  } as unknown as PDFDocumentProxy;
}

class ControlledIntersectionObserver {
  static instances: ControlledIntersectionObserver[] = [];
  callback: globalThis.IntersectionObserverCallback;
  observed = new Set<Element>();

  constructor(callback: globalThis.IntersectionObserverCallback) {
    this.callback = callback;
    ControlledIntersectionObserver.instances.push(this);
  }

  observe(element: Element): void {
    this.observed.add(element);
  }

  unobserve(element: Element): void {
    this.observed.delete(element);
  }

  disconnect(): void {
    this.observed.clear();
  }

  emitPages(visiblePages: readonly number[]): void {
    const visibleSet = new Set(visiblePages);
    const entries: globalThis.IntersectionObserverEntry[] = [];
    for (const element of this.observed) {
      const pageNum = Number((element as HTMLElement).dataset.pageNumber);
      entries.push({
        target: element,
        isIntersecting: visibleSet.has(pageNum),
      } as globalThis.IntersectionObserverEntry);
    }
    this.callback(entries, this as unknown as globalThis.IntersectionObserver);
  }
}

beforeEach(() => {
  ControlledIntersectionObserver.instances = [];
  vi.stubGlobal('IntersectionObserver', ControlledIntersectionObserver);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    }
  );
  vi.stubGlobal(
    'matchMedia',
    vi.fn(() => ({
      matches: false,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    }))
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
  pdfMocks.openPdfMock.mockReset();
});

describe('Lazy Darkline OCR overlay', () => {
  it('renders native pdf.js text and NEVER calls loadOcrPage on native-text pages (>= 60 chars)', async () => {
    const pdfDoc = createFakePdfDoc([
      {
        textItems: [
          { str: 'Claim 1. A pressure-regulating valve assembly comprising a housing ' },
          { str: 'with an inlet port, an outlet port, and a spring-biased diaphragm.' },
        ],
      },
    ]);
    pdfMocks.openPdfMock.mockReturnValue({
      promise: Promise.resolve(pdfDoc),
      cancel: vi.fn(),
    });

    const loadOcrPage = vi.fn(async (): Promise<DarklineOcrPageResult> => ({
      available: true,
      schema: 'reader.ocr/1',
      page: 1,
      width: 595,
      height: 842,
      text: 'should not be used',
      words: [{ text: 'wrong', bbox: [10, 10, 50, 20] }],
    }));
    const onPageTextReady = vi.fn();

    const { container } = render(
      <PdfPane
        title="Native Claims.pdf"
        loadBytes={async () => new Uint8Array([37, 80, 68, 70])}
        loadOcrPage={loadOcrPage}
        onPageTextReady={onPageTextReady}
      />
    );

    await waitFor(() => expect(ControlledIntersectionObserver.instances.length).toBe(1));
    act(() => {
      ControlledIntersectionObserver.instances[0].emitPages([1]);
    });

    await waitFor(() => expect(onPageTextReady).toHaveBeenCalledWith(1, expect.any(HTMLElement)));

    const textLayer = container.querySelector('.pb-pdf-page[data-page-number="1"] .textLayer')!;
    expect(textLayer.textContent).toContain('Claim 1.');
    expect(textLayer.textContent).toContain('spring-biased diaphragm.');
    expect(textLayer.querySelectorAll('[data-ocr-word="true"]')).toHaveLength(0);
    expect(loadOcrPage).not.toHaveBeenCalled();
    expect(screen.queryByText('OCR')).not.toBeInTheDocument();
    expect(screen.queryByText('OCR…')).not.toBeInTheDocument();
  });

  it('calls loadOcrPage once on a scanned page, positions selectable word spans in %, and shows the subtle OCR badge', async () => {
    const pdfDoc = createFakePdfDoc([
      { width: 500, height: 1000, textItems: [{ str: '   ' }] },
    ]);
    pdfMocks.openPdfMock.mockReturnValue({
      promise: Promise.resolve(pdfDoc),
      cancel: vi.fn(),
    });

    const loadOcrPage = vi.fn(async (pageNumber: number): Promise<DarklineOcrPageResult> => ({
      available: true,
      schema: 'reader.ocr/1',
      page: pageNumber,
      width: 500,
      height: 1000,
      engine: 'vision:VNRecognizeTextRequest-r3',
      text: 'valve housing\nclaim 1',
      words: [
        { text: 'valve', bbox: [50, 100, 150, 120], confidence: 0.99 },
        { text: 'housing', bbox: [160, 100, 260, 120], confidence: 0.97 },
        { text: 'claim', bbox: [50, 200, 150, 220], confidence: 0.98 },
      ],
    }));

    const onPageTextReady = vi.fn();

    const { container } = render(
      <PdfPane
        title="19.pdf"
        loadBytes={async () => new Uint8Array([37, 80, 68, 70])}
        loadOcrPage={loadOcrPage}
        onPageTextReady={onPageTextReady}
      />
    );

    await waitFor(() => expect(ControlledIntersectionObserver.instances.length).toBe(1));
    act(() => {
      ControlledIntersectionObserver.instances[0].emitPages([1]);
    });

    await waitFor(() => expect(onPageTextReady).toHaveBeenCalledWith(1, expect.any(HTMLElement)));
    expect(loadOcrPage).toHaveBeenCalledTimes(1);
    expect(loadOcrPage).toHaveBeenCalledWith(1);

    const textLayer = container.querySelector<HTMLElement>(
      '.pb-pdf-page[data-page-number="1"] .textLayer'
    )!;
    expect(textLayer.dataset.ocrLayer).toBe('true');

    const wordSpans = Array.from(textLayer.querySelectorAll<HTMLElement>('[data-ocr-word="true"]'));
    expect(wordSpans).toHaveLength(3);

    // Percentage coordinates derived from bbox / (ocrWidth, ocrHeight).
    expect(wordSpans[0].style.left).toBe('10%');
    expect(wordSpans[0].style.top).toBe('10%');
    expect(wordSpans[0].style.width).toBe('20%');
    expect(wordSpans[0].style.height).toBe('2%');
    // Same-line word has trailing space so copy produces readable words; EOL word is followed by <br>.
    expect(wordSpans[0].textContent).toBe('valve ');
    expect(wordSpans[1].textContent).toBe('housing');
    expect(wordSpans[1].nextElementSibling?.tagName).toBe('BR');
    expect(wordSpans[2].textContent).toBe('claim');

    // Existing quoteAnchor reader indexes OCR spans seamlessly for annotations & Ask agent.
    const parsedLayer = readTextLayer(textLayer);
    expect(parsedLayer.spans).toEqual([
      { text: 'valve ' },
      { text: 'housing', eol: true },
      { text: 'claim' },
    ]);

    // Subtle OCR pill badge appears in toolbar with calm tooltip.
    const badge = await screen.findByText('OCR');
    expect(badge).toHaveAttribute(
      'title',
      'Text recognized locally via Darkline — select, copy, annotate, or ask agent'
    );
  });

  it('upgrades a Bates/date-stamped sparse scanned page to selectable OCR spans and transitions OCR… to OCR', async () => {
    // 9 non-whitespace chars ("FEB-92016"), mimicking a date-stamped scanned letter.
    const pdfDoc = createFakePdfDoc([
      { width: 612, height: 792, textItems: [{ str: 'FEB - 9 2016' }] },
    ]);
    pdfMocks.openPdfMock.mockReturnValue({
      promise: Promise.resolve(pdfDoc),
      cancel: vi.fn(),
    });

    let resolveOcr!: (result: DarklineOcrPageResult) => void;
    const loadOcrPage = vi.fn(
      () =>
        new Promise<DarklineOcrPageResult>((resolve) => {
          resolveOcr = resolve;
        })
    );
    const onPageTextReady = vi.fn();

    const { container } = render(
      <PdfPane
        title="epa_sample_letter_sent_to_commissioners_dated_february_29_2015.pdf"
        loadBytes={async () => new Uint8Array([37, 80, 68, 70])}
        loadOcrPage={loadOcrPage}
        onPageTextReady={onPageTextReady}
      />
    );

    await waitFor(() => expect(ControlledIntersectionObserver.instances.length).toBe(1));
    act(() => {
      ControlledIntersectionObserver.instances[0].emitPages([1]);
    });

    // Native stamp text renders immediately with zero delay while Darkline OCR is in flight.
    await waitFor(() => expect(onPageTextReady).toHaveBeenCalledTimes(1));
    const textLayer = container.querySelector<HTMLElement>(
      '.pb-pdf-page[data-page-number="1"] .textLayer'
    )!;
    expect(textLayer.textContent).toContain('FEB - 9 2016');
    expect(textLayer.dataset.ocrLayer).toBeUndefined();

    // Calm OCR… loading indicator appears while Darkline Vision runs.
    const loadingBadge = await screen.findByText('OCR…');
    expect(loadingBadge).toHaveAttribute(
      'title',
      'Recognizing scanned text locally via Darkline…'
    );

    const ocrWords = [
      'UNITED',
      'STATES',
      'ENVIRONMENTAL',
      'PROTECTION',
      'AGENCY',
      'Dear',
      'Commissioner,',
      'we',
      'are',
      'writing',
      'regarding',
      'water',
      'quality',
      'monitoring',
      'standards',
    ];
    act(() => {
      resolveOcr({
        available: true,
        schema: 'reader.ocr/1',
        page: 1,
        width: 612,
        height: 792,
        engine: 'vision:VNRecognizeTextRequest-r3',
        text: ocrWords.join(' '),
        words: ocrWords.map((word, index) => ({
          text: word,
          bbox: [40 + (index % 5) * 90, 100 + Math.floor(index / 5) * 24, 120 + (index % 5) * 90, 118 + Math.floor(index / 5) * 24],
        })),
      });
    });

    // Upgrades cleanly to OCR spans, re-notifies onPageTextReady, and flips OCR… -> OCR.
    await waitFor(() => expect(onPageTextReady).toHaveBeenCalledTimes(2));
    expect(textLayer.dataset.ocrLayer).toBe('true');
    expect(textLayer.querySelectorAll('[data-ocr-word="true"]')).toHaveLength(ocrWords.length);
    expect(textLayer.querySelectorAll('.endOfContent')).toHaveLength(1);
    expect(textLayer.textContent).toContain('ENVIRONMENTAL');
    expect(screen.queryByText('OCR…')).not.toBeInTheDocument();
    const readyBadge = await screen.findByText('OCR');
    expect(readyBadge).toHaveAttribute(
      'title',
      'Text recognized locally via Darkline — select, copy, annotate, or ask agent'
    );
  });

  it('keeps native text untouched and shows no OCR badge on a sparse native drawing page when Darkline returns no words', async () => {
    // 5 non-whitespace chars ("FIG.1"), mimicking a vector patent drawing sheet.
    const pdfDoc = createFakePdfDoc([
      { width: 595, height: 842, textItems: [{ str: 'FIG. 1' }] },
    ]);
    pdfMocks.openPdfMock.mockReturnValue({
      promise: Promise.resolve(pdfDoc),
      cancel: vi.fn(),
    });

    const loadOcrPage = vi.fn(async (): Promise<DarklineOcrPageResult> => ({
      available: true,
      schema: 'reader.ocr/1',
      page: 1,
      width: 595,
      height: 842,
      text: '',
      words: [],
    }));
    const onPageTextReady = vi.fn();

    const { container } = render(
      <PdfPane
        title="DrawingSheet.pdf"
        loadBytes={async () => new Uint8Array([37, 80, 68, 70])}
        loadOcrPage={loadOcrPage}
        onPageTextReady={onPageTextReady}
      />
    );

    await waitFor(() => expect(ControlledIntersectionObserver.instances.length).toBe(1));
    act(() => {
      ControlledIntersectionObserver.instances[0].emitPages([1]);
    });

    await waitFor(() => expect(loadOcrPage).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.queryByText('OCR…')).not.toBeInTheDocument());

    const textLayer = container.querySelector<HTMLElement>(
      '.pb-pdf-page[data-page-number="1"] .textLayer'
    )!;
    expect(textLayer.dataset.ocrLayer).toBeUndefined();
    expect(textLayer.textContent).toContain('FIG. 1');
    expect(textLayer.querySelectorAll('[data-ocr-word="true"]')).toHaveLength(0);
    expect(onPageTextReady).toHaveBeenCalledTimes(1);
    expect(screen.queryByText('OCR')).not.toBeInTheDocument();
  });

  it('shows the OCR… loading pill while a pure scanned page is recognizing and switches to OCR when done', async () => {
    const pdfDoc = createFakePdfDoc([{ width: 500, height: 1000, textItems: [] }]);
    pdfMocks.openPdfMock.mockReturnValue({
      promise: Promise.resolve(pdfDoc),
      cancel: vi.fn(),
    });

    let resolveOcr!: (result: DarklineOcrPageResult) => void;
    const loadOcrPage = vi.fn(
      () =>
        new Promise<DarklineOcrPageResult>((resolve) => {
          resolveOcr = resolve;
        })
    );

    render(
      <PdfPane
        title="ScanOnly.pdf"
        loadBytes={async () => new Uint8Array([37, 80, 68, 70])}
        loadOcrPage={loadOcrPage}
      />
    );

    await waitFor(() => expect(ControlledIntersectionObserver.instances.length).toBe(1));
    act(() => {
      ControlledIntersectionObserver.instances[0].emitPages([1]);
    });

    expect(await screen.findByText('OCR…')).toBeInTheDocument();
    expect(screen.queryByText('OCR')).not.toBeInTheDocument();

    act(() => {
      resolveOcr({
        available: true,
        schema: 'reader.ocr/1',
        page: 1,
        width: 500,
        height: 1000,
        text: 'valve housing',
        words: [
          { text: 'valve', bbox: [50, 100, 150, 120] },
          { text: 'housing', bbox: [160, 100, 260, 120] },
        ],
      });
    });

    expect(await screen.findByText('OCR')).toBeInTheDocument();
    expect(screen.queryByText('OCR…')).not.toBeInTheDocument();
  });

  it('falls back to unscaled PDF viewport dimensions when OCR width/height are omitted', async () => {
    const pdfDoc = createFakePdfDoc([{ width: 400, height: 800, textItems: [] }]);
    const loadOcrPage = vi.fn(async (): Promise<DarklineOcrPageResult> => ({
      available: true,
      schema: 'reader.ocr/1',
      page: 1,
      text: 'sensor',
      words: [{ text: 'sensor', bbox: [40, 80, 120, 100] }],
    }));
    const onTextReady = vi.fn();

    const { container } = render(
      <PdfPage
        pdfDoc={pdfDoc}
        pageNumber={1}
        width={400}
        height={800}
        fitFactor={1}
        draw={true}
        renderScale={1}
        devicePixelRatio={1}
        onPageSize={() => {}}
        onPageDrawn={() => {}}
        onTextReady={onTextReady}
        loadOcrPage={loadOcrPage}
      />
    );

    await waitFor(() => expect(onTextReady).toHaveBeenCalledWith(1, expect.any(HTMLElement)));
    const span = container.querySelector<HTMLElement>('[data-ocr-word="true"]')!;
    expect(span).not.toBeNull();
    expect(span.style.left).toBe('10%');
    expect(span.style.top).toBe('10%');
    expect(span.style.width).toBe('20%');
    expect(span.style.height).toBe('2.5%');
  });

  it('silently stops requesting OCR on subsequent pages when Darkline is not installed', async () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});

    // 10 scanned pages so pages 1..3 draw initially, and scrolling to page 9 draws later pages.
    const pdfDoc = createFakePdfDoc(Array.from({ length: 10 }, () => ({ textItems: [] })));
    pdfMocks.openPdfMock.mockReturnValue({
      promise: Promise.resolve(pdfDoc),
      cancel: vi.fn(),
    });

    const loadOcrPage = vi.fn(async (): Promise<DarklineOcrPageResult> => ({
      available: false,
      fallbackReason: 'not-installed',
      message: 'darkline not found',
    }));
    const onPageTextReady = vi.fn();

    render(
      <PdfPane
        title="Scanned.pdf"
        loadBytes={async () => new Uint8Array([37, 80, 68, 70])}
        loadOcrPage={loadOcrPage}
        onPageTextReady={onPageTextReady}
      />
    );

    await waitFor(() => expect(ControlledIntersectionObserver.instances.length).toBe(1));
    act(() => {
      ControlledIntersectionObserver.instances[0].emitPages([1]);
    });

    await waitFor(() => expect(onPageTextReady).toHaveBeenCalledWith(1, expect.any(HTMLElement)));
    const callsAfterFirstWindow = loadOcrPage.mock.calls.length;
    expect(callsAfterFirstWindow).toBeGreaterThanOrEqual(1);

    // Zero error UI, zero OCR badge, zero console noise.
    expect(screen.queryByText('OCR')).not.toBeInTheDocument();
    expect(screen.queryByText(/darkline|error|not found|failed/i)).not.toBeInTheDocument();
    expect(errorSpy).not.toHaveBeenCalled();
    expect(warnSpy).not.toHaveBeenCalled();

    // Now scroll far ahead to page 9 (outside initial window): must make 0 additional OCR calls.
    act(() => {
      ControlledIntersectionObserver.instances[0].emitPages([9]);
    });

    await waitFor(() => expect(onPageTextReady).toHaveBeenCalledWith(9, expect.any(HTMLElement)));
    expect(loadOcrPage).toHaveBeenCalledTimes(callsAfterFirstWindow);
    expect(errorSpy).not.toHaveBeenCalled();
    expect(warnSpy).not.toHaveBeenCalled();

    errorSpy.mockRestore();
    warnSpy.mockRestore();
  });

  it('ignores stale OCR results that resolve after unmount', async () => {
    const pdfDoc = createFakePdfDoc([{ textItems: [] }]);
    let resolveOcr!: (result: DarklineOcrPageResult) => void;
    const loadOcrPage = vi.fn(
      () =>
        new Promise<DarklineOcrPageResult>((resolve) => {
          resolveOcr = resolve;
        })
    );
    const onOcrReady = vi.fn();
    const onTextReady = vi.fn();

    const { unmount } = render(
      <PdfPage
        pdfDoc={pdfDoc}
        pageNumber={1}
        width={595}
        height={842}
        fitFactor={1}
        draw={true}
        renderScale={1}
        devicePixelRatio={1}
        onPageSize={() => {}}
        onPageDrawn={() => {}}
        onTextReady={onTextReady}
        loadOcrPage={loadOcrPage}
        onOcrReady={onOcrReady}
      />
    );

    await waitFor(() => expect(loadOcrPage).toHaveBeenCalledTimes(1));
    unmount();

    resolveOcr({
      available: true,
      schema: 'reader.ocr/1',
      page: 1,
      width: 595,
      height: 842,
      text: 'stale',
      words: [{ text: 'stale', bbox: [10, 10, 50, 20] }],
    });

    await Promise.resolve();
    await Promise.resolve();
    expect(onOcrReady).not.toHaveBeenCalled();
    expect(onTextReady).not.toHaveBeenCalled();
  });
});
