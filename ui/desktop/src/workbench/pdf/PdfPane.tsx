import {
  type ReactNode,
  type Ref,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { LoaderCircle } from 'lucide-react';
import { cn } from '../../utils';
import type { DarklineOcrPageData, DarklineOcrPageResult } from '../tools/darkline';
import { deskClass } from '../panes/paneStyles';
import {
  type PDFDocumentProxy,
  type PdfFailure,
  describePdfFailure,
  drawingSourceOf,
  openPdf,
  whenIdle,
} from './pdfDocument';
import { PdfPage, type PdfPageOcrStatus, type PdfPageOverlayContext } from './PdfPage';
import { PdfToolbar } from './PdfToolbar';
import {
  type DrawingPage,
  type PageRange,
  clampScale,
  computePageWindow,
  detectFirstDrawingPage,
  fitWidthScale,
  isInRange,
  mostVisiblePage,
  nextZoomScale,
  visiblePageRange,
  zoomPercent,
} from './pdfUtils';
import './pdfPane.css';

/** A request to go to a page. A new `requestId` goes there again, also to the same page. */
export interface PdfJumpRequest {
  page: number;
  requestId: number;
}

/** For the annotation layer (M1-T3) and source chips: the live parts of the pane. */
export interface PdfPaneHandle {
  scrollToPage: (page: number) => void;
  /**
   * CSS pixels for one PDF point on a page, now. Divide a pixel distance on that page by it to get
   * PDF points. With "Fit width" a page of a different size has a different scale.
   */
  getPageScale: (page: number) => number;
  /** The element of a page. Its text layer is the child with the class `textLayer`. */
  getPageElement: (page: number) => HTMLElement | null;
  getDocument: () => PDFDocumentProxy | null;
}

export interface PdfPaneProps {
  /** The name of the document, for assistive technology. */
  title: string;
  /**
   * Give a minimum of one of the two. `fileUrl` is a URL that the main process serves (range
   * requests let the first page show before the file is complete). `loadBytes` gives the bytes from
   * IPC. With the two, the pane reads the URL, and reads the bytes only if the URL cannot be read.
   * Keep the identity of `loadBytes` stable (`useCallback`): a new function loads the file again.
   */
  fileUrl?: string;
  loadBytes?: () => Promise<Uint8Array>;
  /** Change it when the file changes on disk: the pane loads it again and stays on its page. */
  revisionKey?: string | number;
  /** True while the tab is not in front: the pane keeps its place and releases every canvas. */
  hidden?: boolean;
  initialPage?: number;
  jumpToPage?: PdfJumpRequest;
  onPageChange?: (page: number) => void;
  /**
   * "Figures". The page is the first drawing page, or the page in front when the file has no
   * drawing that the pane can find (`detected` is then false). Without this prop, no button shows.
   */
  onOpenFiguresBeside?: (page: number, detail: { detected: boolean }) => void;
  /** Content on top of a drawn page: annotations, marks, a selection box. */
  renderPageOverlay?: (page: PdfPageOverlayContext) => ReactNode;
  /** The selectable text of a page is in the DOM. Keep its identity stable. */
  onPageTextReady?: (pageNumber: number, textLayer: HTMLElement) => void;
  /**
   * Optional lazy local OCR loader for image-only or sparsely stamped scanned pages. Keep its
   * identity stable.
   */
  loadOcrPage?: (pageNumber: number) => Promise<DarklineOcrPageResult>;
  /** Optional controls placed at the end of the PDF toolbar. */
  toolbarEnd?: ReactNode;
  onDocumentReady?: (pdfDoc: PDFDocumentProxy) => void;
  ref?: Ref<PdfPaneHandle>;
}

interface LoadedPdf {
  pdfDoc: PDFDocumentProxy;
  /** The size of page 1 in PDF points. Each other page has this size until it is read. */
  baseWidth: number;
  baseHeight: number;
}

type Zoom = { mode: 'fit-width' } | { mode: 'custom'; scale: number };

const SIDE_PADDING = 16;
const PAGE_GAP = 12;
// A resize or a pinch stretches the drawn pages at once. The sharp redraw waits for a pause.
const SHARPEN_DELAY_MS = 140;
const WINDOW_SETTLE_MS = 80;

const FAILURE_TEXT: Record<PdfFailure['kind'], { title: string; text: string }> = {
  password: {
    title: 'This PDF has a password',
    text: 'Open it in your PDF reader, or save a copy with no password in the matter folder.',
  },
  damaged: {
    title: 'This PDF cannot show here',
    text: 'The file is damaged, or it is not a PDF. Open it in your PDF reader to check it.',
  },
  'load-error': {
    title: 'This PDF did not load',
    text: 'PatBeam could not read the file. Close the tab, then open the file again.',
  },
};

function sameRange(a: PageRange | null, b: PageRange | null): boolean {
  return a === b || (a !== null && b !== null && a.first === b.first && a.last === b.last);
}

export function PdfPane({
  title,
  fileUrl,
  loadBytes,
  revisionKey,
  hidden = false,
  initialPage,
  jumpToPage,
  onPageChange,
  onOpenFiguresBeside,
  renderPageOverlay,
  onPageTextReady,
  loadOcrPage,
  toolbarEnd,
  onDocumentReady,
  ref,
}: PdfPaneProps) {
  const scrollerRef = useRef<HTMLDivElement | null>(null);
  const pagesRef = useRef<HTMLDivElement | null>(null);

  const [loaded, setLoaded] = useState<LoadedPdf | null>(null);
  const [failure, setFailure] = useState<PdfFailure | null>(null);
  const [pageSizes, setPageSizes] = useState<Record<number, { width: number; height: number }>>({});
  const [visible, setVisible] = useState<PageRange | null>(null);
  const [currentPage, setCurrentPage] = useState(1);
  const [zoom, setZoom] = useState<Zoom>({ mode: 'fit-width' });
  const [renderScale, setRenderScale] = useState(0);
  const [devicePixelRatio, setDevicePixelRatio] = useState(() => window.devicePixelRatio || 1);
  const [figuresBusy, setFiguresBusy] = useState(false);
  const [ocrLoadingPages, setOcrLoadingPages] = useState<ReadonlySet<number>>(() => new Set());
  const [ocrReadyPages, setOcrReadyPages] = useState<ReadonlySet<number>>(() => new Set());
  const ocrCacheRef = useRef(new Map<number, DarklineOcrPageData>());

  const scaleRef = useRef(0);
  const sharpenTimerRef = useRef<number | null>(null);
  const zoomRef = useRef(zoom);
  zoomRef.current = zoom;
  const loadedRef = useRef(loaded);
  loadedRef.current = loaded;
  const pageSizesRef = useRef(pageSizes);
  pageSizesRef.current = pageSizes;
  const currentPageRef = useRef(1);
  const pendingPageRef = useRef(initialPage ?? 1);
  const visiblePagesRef = useRef(new Set<number>());
  const handledJumpRef = useRef(jumpToPage?.requestId);
  const drawingSearchRef = useRef<Promise<DrawingPage | null> | null>(null);
  const searchSignalRef = useRef<AbortSignal | null>(null);
  const onPageChangeRef = useRef(onPageChange);
  onPageChangeRef.current = onPageChange;
  const onDocumentReadyRef = useRef(onDocumentReady);
  onDocumentReadyRef.current = onDocumentReady;
  const wantsFigures = onOpenFiguresBeside !== undefined;

  // ───── Open the file ─────

  useEffect(() => {
    let cancelled = false;
    let opened = false;
    const opening = openPdf({ fileUrl, loadBytes });

    opening.promise
      .then(async (pdfDoc) => {
        opened = true;
        const firstPage = await pdfDoc.getPage(1);
        const viewport = firstPage.getViewport({ scale: 1 });
        if (cancelled) {
          void pdfDoc.loadingTask.destroy();
          return;
        }
        // A new revision of the file opens on the page that was in front.
        if (loadedRef.current) pendingPageRef.current = currentPageRef.current;
        setPageSizes({});
        setFailure(null);
        setLoaded({ pdfDoc, baseWidth: viewport.width, baseHeight: viewport.height });
        onDocumentReadyRef.current?.(pdfDoc);
      })
      .catch((error) => {
        if (cancelled) return;
        const nextFailure = describePdfFailure(error);
        console.error(
          `The PDF could not be opened (${nextFailure.kind})`,
          error instanceof Error ? `${error.name}: ${error.message}` : error
        );
        setFailure(nextFailure);
      });

    return () => {
      cancelled = true;
      // An opened file stays on screen until its replacement is ready; the effect below ends it.
      if (!opened) opening.cancel();
    };
  }, [fileUrl, loadBytes, revisionKey]);

  useEffect(() => {
    ocrCacheRef.current.clear();
    setOcrLoadingPages((previous) => (previous.size === 0 ? previous : new Set()));
    setOcrReadyPages((previous) => (previous.size === 0 ? previous : new Set()));
    if (!loaded) return undefined;
    const search = new AbortController();
    drawingSearchRef.current = null;
    searchSignalRef.current = search.signal;
    return () => {
      search.abort();
      void loaded.pdfDoc.loadingTask.destroy();
    };
  }, [loaded]);

  // ───── Scale: one CSS variable, written to the DOM ─────

  const applyScale = useCallback((nextScale: number) => {
    const scroller = scrollerRef.current;
    const scale = clampScale(nextScale);
    if (!scroller || scale === scaleRef.current) return;

    const before = scroller.scrollHeight > 0 ? scroller.scrollTop / scroller.scrollHeight : 0;
    scroller.style.setProperty('--pdf-zoom', String(scale));
    const isFirst = scaleRef.current === 0;
    scaleRef.current = scale;
    if (before > 0) scroller.scrollTop = before * scroller.scrollHeight;

    if (sharpenTimerRef.current !== null) window.clearTimeout(sharpenTimerRef.current);
    if (isFirst) {
      setRenderScale(scale);
    } else {
      sharpenTimerRef.current = window.setTimeout(() => {
        sharpenTimerRef.current = null;
        setRenderScale(scale);
      }, SHARPEN_DELAY_MS);
    }
  }, []);

  const applyZoom = useCallback(() => {
    const scroller = scrollerRef.current;
    const pdf = loadedRef.current;
    if (!scroller || !pdf || scroller.clientWidth === 0) return;
    const current = zoomRef.current;
    applyScale(
      current.mode === 'custom'
        ? current.scale
        : fitWidthScale(scroller.clientWidth, pdf.baseWidth, SIDE_PADDING)
    );
  }, [applyScale]);

  const scrollToPage = useCallback((page: number) => {
    const scroller = scrollerRef.current;
    const pdf = loadedRef.current;
    if (!scroller || !pdf) {
      pendingPageRef.current = page;
      return;
    }
    const target = Math.min(pdf.pdfDoc.numPages, Math.max(1, Math.round(page)));
    const element = pagesRef.current?.children[target - 1];
    if (element instanceof HTMLElement) scroller.scrollTop = element.offsetTop - PAGE_GAP;
  }, []);

  useLayoutEffect(() => {
    if (!loaded) return;
    applyZoom();
    if (pendingPageRef.current > 1) scrollToPage(pendingPageRef.current);
    pendingPageRef.current = 1;
  }, [loaded, applyZoom, scrollToPage]);

  useLayoutEffect(applyZoom, [zoom, applyZoom]);

  useEffect(() => {
    const scroller = scrollerRef.current;
    if (!scroller) return undefined;
    let rafId: number | null = null;
    const observer = new ResizeObserver(() => {
      if (rafId !== null) window.cancelAnimationFrame(rafId);
      rafId = window.requestAnimationFrame(() => {
        rafId = null;
        applyZoom();
      });
    });
    observer.observe(scroller);
    return () => {
      if (rafId !== null) window.cancelAnimationFrame(rafId);
      observer.disconnect();
    };
  }, [applyZoom]);

  useEffect(
    () => () => {
      if (sharpenTimerRef.current !== null) window.clearTimeout(sharpenTimerRef.current);
    },
    []
  );

  useEffect(() => {
    const media = window.matchMedia(`(resolution: ${devicePixelRatio}dppx)`);
    const update = () => setDevicePixelRatio(window.devicePixelRatio || 1);
    media.addEventListener('change', update);
    return () => media.removeEventListener('change', update);
  }, [devicePixelRatio]);

  // Pinch, or the wheel with Ctrl or ⌘, zooms. The listener must not be passive to stop the page zoom.
  useEffect(() => {
    const scroller = scrollerRef.current;
    if (!scroller) return undefined;
    const onWheel = (event: globalThis.WheelEvent) => {
      if (!event.ctrlKey && !event.metaKey) return;
      event.preventDefault();
      if (scaleRef.current === 0) return;
      setZoom({
        mode: 'custom',
        scale: clampScale(scaleRef.current * Math.exp(-event.deltaY * 0.01)),
      });
    };
    scroller.addEventListener('wheel', onWheel, { passive: false });
    return () => scroller.removeEventListener('wheel', onWheel);
  }, []);

  // ───── Which pages show ─────

  const updateCurrentPage = useCallback(() => {
    const scroller = scrollerRef.current;
    const pages = pagesRef.current;
    if (!scroller || !pages) return;
    const view = scroller.getBoundingClientRect();
    const heights = new Map<number, number>();
    for (const page of visiblePagesRef.current) {
      const element = pages.children[page - 1];
      if (!element) continue;
      const rect = element.getBoundingClientRect();
      heights.set(page, Math.min(rect.bottom, view.bottom) - Math.max(rect.top, view.top));
    }
    const page = mostVisiblePage(heights);
    if (page !== null && page !== currentPageRef.current) {
      currentPageRef.current = page;
      setCurrentPage(page);
      onPageChangeRef.current?.(page);
    }
  }, []);

  useEffect(() => {
    const scroller = scrollerRef.current;
    const pages = pagesRef.current;
    if (!loaded || !scroller || !pages) return undefined;

    const visiblePages = visiblePagesRef.current;
    visiblePages.clear();
    let hasWindow = false;
    let windowTimer = 0;
    const observer = new window.IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          const page = Number((entry.target as HTMLElement).dataset.pageNumber);
          if (entry.isIntersecting) visiblePages.add(page);
          else visiblePages.delete(page);
        }
        updateCurrentPage();
        const range = visiblePageRange(visiblePages);
        const apply = () => {
          hasWindow = range !== null;
          setVisible((previous) => (sameRange(previous, range) ? previous : range));
        };
        window.clearTimeout(windowTimer);
        // The first pages draw at once. After that the window follows the scroll when it slows:
        // a fast scroll through many pages starts no drawing that the next frame would cancel.
        if (!hasWindow || range === null) apply();
        else windowTimer = window.setTimeout(apply, WINDOW_SETTLE_MS);
      },
      { root: scroller, threshold: 0 }
    );
    for (const element of pages.children) observer.observe(element);

    let frame = 0;
    const onScroll = () => {
      if (frame) return;
      frame = window.requestAnimationFrame(() => {
        frame = 0;
        updateCurrentPage();
      });
    };
    scroller.addEventListener('scroll', onScroll, { passive: true });

    return () => {
      observer.disconnect();
      window.clearTimeout(windowTimer);
      scroller.removeEventListener('scroll', onScroll);
      if (frame) window.cancelAnimationFrame(frame);
      visiblePages.clear();
      setVisible(null);
    };
  }, [loaded, updateCurrentPage]);

  // ───── Go to a page ─────

  useEffect(() => {
    if (!jumpToPage || jumpToPage.requestId === handledJumpRef.current) return;
    handledJumpRef.current = jumpToPage.requestId;
    scrollToPage(jumpToPage.page);
  }, [jumpToPage, scrollToPage]);

  useImperativeHandle(
    ref,
    () => ({
      scrollToPage,
      getPageScale: (page) => {
        const pdf = loadedRef.current;
        if (!pdf || zoomRef.current.mode !== 'fit-width') return scaleRef.current;
        const width = pageSizesRef.current[page]?.width ?? pdf.baseWidth;
        return scaleRef.current * (pdf.baseWidth / width);
      },
      getPageElement: (page) => {
        const element = pagesRef.current?.children[page - 1];
        return element instanceof HTMLElement ? element : null;
      },
      getDocument: () => loadedRef.current?.pdfDoc ?? null,
    }),
    [scrollToPage]
  );

  // ───── Figures ─────

  const findDrawings = useCallback((): Promise<DrawingPage | null> => {
    const pdf = loadedRef.current;
    if (!pdf) return Promise.resolve(null);
    drawingSearchRef.current ??= detectFirstDrawingPage(drawingSourceOf(pdf.pdfDoc), {
      signal: searchSignalRef.current ?? undefined,
      pause: whenIdle,
    }).catch(() => null);
    return drawingSearchRef.current;
  }, []);

  // The search starts after the first page is on screen, so that it never delays that page.
  const handlePageDrawn = useCallback(() => {
    if (wantsFigures) void findDrawings();
  }, [wantsFigures, findDrawings]);

  const handleFigures = useCallback(async () => {
    if (!onOpenFiguresBeside) return;
    const pdfDoc = loadedRef.current?.pdfDoc;
    setFiguresBusy(true);
    const found = await findDrawings();
    setFiguresBusy(false);
    if (loadedRef.current?.pdfDoc !== pdfDoc) return;
    onOpenFiguresBeside(found?.page ?? currentPageRef.current, { detected: found !== null });
  }, [onOpenFiguresBeside, findDrawings]);

  // ───── Draw ─────

  const handlePageSize = useCallback((pageNumber: number, width: number, height: number) => {
    setPageSizes((sizes) => {
      const known = sizes[pageNumber] ?? {
        width: loadedRef.current?.baseWidth,
        height: loadedRef.current?.baseHeight,
      };
      if (known.width === width && known.height === height) return sizes;
      return { ...sizes, [pageNumber]: { width, height } };
    });
  }, []);

  const requestOcrPage = useMemo(() => {
    if (!loadOcrPage) return undefined;
    let disabled = false;
    return async (pageNumber: number): Promise<DarklineOcrPageResult | null> => {
      if (disabled) return null;
      const cached = ocrCacheRef.current.get(pageNumber);
      if (cached) return cached;
      const activeDoc = loadedRef.current?.pdfDoc;
      try {
        const result = await loadOcrPage(pageNumber);
        if (!result.available) {
          if (result.fallbackReason === 'not-installed') {
            disabled = true;
          }
          return result;
        }
        if (loadedRef.current?.pdfDoc === activeDoc) {
          ocrCacheRef.current.set(pageNumber, result);
        }
        return result;
      } catch {
        return null;
      }
    };
  }, [loadOcrPage]);

  const handleOcrStatusChange = useCallback((pageNumber: number, status: PdfPageOcrStatus) => {
    setOcrLoadingPages((previous) => {
      const want = status === 'loading';
      if (previous.has(pageNumber) === want) return previous;
      const next = new Set(previous);
      if (want) next.add(pageNumber);
      else next.delete(pageNumber);
      return next;
    });
    setOcrReadyPages((previous) => {
      const want = status === 'ready';
      if (previous.has(pageNumber) === want) return previous;
      const next = new Set(previous);
      if (want) next.add(pageNumber);
      else next.delete(pageNumber);
      return next;
    });
  }, []);

  const currentPageOcrState: PdfPageOcrStatus = ocrReadyPages.has(currentPage)
    ? 'ready'
    : ocrLoadingPages.has(currentPage)
      ? 'loading'
      : 'idle';

  const pageCount = loaded?.pdfDoc.numPages ?? 0;
  const drawn = hidden ? null : computePageWindow({ visible, pageCount });
  const pageNumbers = useMemo(
    () => Array.from({ length: pageCount }, (_, index) => index + 1),
    [pageCount]
  );
  const shownScale = zoom.mode === 'custom' ? zoom.scale : renderScale;

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col">
      {loaded && (
        <PdfToolbar
          pageCount={pageCount}
          currentPage={currentPage}
          onGoToPage={scrollToPage}
          zoomPercent={zoomPercent(shownScale)}
          isFitWidth={zoom.mode === 'fit-width'}
          onFitWidth={() => setZoom({ mode: 'fit-width' })}
          onZoomIn={() => setZoom({ mode: 'custom', scale: nextZoomScale(scaleRef.current, 'in') })}
          onZoomOut={() =>
            setZoom({ mode: 'custom', scale: nextZoomScale(scaleRef.current, 'out') })
          }
          onFigures={wantsFigures ? handleFigures : undefined}
          figuresBusy={figuresBusy}
          ocrState={currentPageOcrState}
          endSlot={toolbarEnd}
        />
      )}
      <div
        ref={scrollerRef}
        tabIndex={0}
        role="region"
        aria-label={title}
        data-zoom={zoom.mode}
        className={cn(
          'pb-pdf-scroller relative min-h-0 flex-1 overflow-auto outline-none',
          deskClass
        )}
      >
        {loaded ? (
          <div
            ref={pagesRef}
            className="flex w-max min-w-full flex-col items-center"
            style={{ gap: PAGE_GAP, padding: `${PAGE_GAP}px ${SIDE_PADDING}px` }}
          >
            {pageNumbers.map((pageNumber) => {
              const size = pageSizes[pageNumber];
              const draw = isInRange(drawn, pageNumber);
              const fitFactor = size ? loaded.baseWidth / size.width : 1;
              const pageScale = zoom.mode === 'fit-width' ? renderScale * fitFactor : renderScale;
              return (
                <PdfPage
                  key={pageNumber}
                  pdfDoc={loaded.pdfDoc}
                  pageNumber={pageNumber}
                  width={size?.width ?? loaded.baseWidth}
                  height={size?.height ?? loaded.baseHeight}
                  fitFactor={fitFactor}
                  draw={draw}
                  renderScale={draw ? pageScale : 0}
                  devicePixelRatio={devicePixelRatio}
                  onPageSize={handlePageSize}
                  onPageDrawn={handlePageDrawn}
                  onTextReady={onPageTextReady}
                  loadOcrPage={requestOcrPage}
                  onOcrStatusChange={handleOcrStatusChange}
                  renderOverlay={renderPageOverlay}
                />
              );
            })}
          </div>
        ) : failure ? (
          <div className="flex h-full flex-col items-center justify-center gap-1 px-6 text-center">
            <p className="text-sm font-medium text-text-primary">
              {FAILURE_TEXT[failure.kind].title}
            </p>
            <p className="max-w-xs text-xs leading-relaxed text-text-secondary">
              {FAILURE_TEXT[failure.kind].text}
            </p>
            {failure.kind === 'load-error' && (
              <p className="mt-1 max-w-xs break-words text-[11px] leading-relaxed text-text-tertiary">
                {failure.detail}
              </p>
            )}
          </div>
        ) : (
          <div className="flex h-full items-center justify-center gap-2 text-xs text-text-secondary">
            <LoaderCircle className="size-3.5 animate-spin" />
            Opening…
          </div>
        )}
      </div>
    </div>
  );
}
