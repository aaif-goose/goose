import { type CSSProperties, type ReactNode, memo, useEffect, useRef } from 'react';
import { TextLayer } from 'pdfjs-dist';
import type { PDFDocumentProxy, RenderTask } from 'pdfjs-dist/types/src/display/api';
import type { DarklineOcrPageData, DarklineOcrPageResult } from '../tools/darkline';
import { isRenderCancelled } from './pdfDocument';
import { canvasBitmapSize } from './pdfUtils';

/** What an overlay (annotations, M1-T3) gets for one page. */
export interface PdfPageOverlayContext {
  pageNumber: number;
  /**
   * The size of the page in PDF points, as it shows (after its rotation), origin at the top left.
   * Place a child with `calc(var(--pdf-scale) * <points>px)`: it then follows each zoom with no
   * new render. (`--pdf-scale` is the CSS pixels for one PDF point on this page.)
   */
  width: number;
  height: number;
}

/**
 * Pages with at least this many non-whitespace embedded PDF characters are treated as native-text
 * pages and never trigger OCR. Pages with fewer characters (e.g. a scanned page carrying only a
 * Bates stamp or date stamp) render their native text immediately and opportunistically check
 * Darkline for a scanned body.
 */
export const SPARSE_EMBEDDED_TEXT_THRESHOLD = 60;

/** Minimum OCR words required before replacing a sparse native text layer with OCR spans. */
const SPARSE_OCR_MIN_WORDS = 10;

export type PdfPageOcrStatus = 'idle' | 'loading' | 'ready';

interface PdfPageProps {
  pdfDoc: PDFDocumentProxy;
  pageNumber: number;
  width: number;
  height: number;
  /** The width of page 1 over the width of this page: with "Fit width" each page fills the pane. */
  fitFactor: number;
  /** False for a page outside the window: it keeps its place and holds no canvas and no text. */
  draw: boolean;
  /** CSS pixels for one PDF point of this page at which the bitmap is drawn. */
  renderScale: number;
  devicePixelRatio: number;
  onPageSize: (pageNumber: number, width: number, height: number) => void;
  onPageDrawn: (pageNumber: number) => void;
  onTextReady?: (pageNumber: number, textLayer: HTMLElement) => void;
  /** Optional lazy OCR loader, called for image-only or sparsely stamped pages (< 60 embedded chars). */
  loadOcrPage?: (pageNumber: number) => Promise<DarklineOcrPageResult | null>;
  /** Called as local OCR transitions between `'loading'`, `'ready'`, and `'idle'` on this page. */
  onOcrStatusChange?: (pageNumber: number, status: PdfPageOcrStatus) => void;
  /** Called when an OCR word overlay has been rendered onto this page. */
  onOcrReady?: (pageNumber: number) => void;
  renderOverlay?: (page: PdfPageOverlayContext) => ReactNode;
}

function countEmbeddedChars(items: readonly unknown[]): number {
  let count = 0;
  for (const item of items) {
    if (
      item &&
      typeof item === 'object' &&
      'str' in item &&
      typeof (item as { str?: unknown }).str === 'string'
    ) {
      count += (item as { str: string }).str.replace(/\s+/g, '').length;
    }
  }
  return count;
}

function isSameOcrLine(
  a: readonly [number, number, number, number],
  b: readonly [number, number, number, number]
): boolean {
  const aHeight = Math.max(1, a[3] - a[1]);
  const bHeight = Math.max(1, b[3] - b[1]);
  const verticalOverlap = Math.min(a[3], b[3]) - Math.max(a[1], b[1]);
  return verticalOverlap >= Math.min(aHeight, bHeight) * 0.4 && b[0] >= a[0] - aHeight * 0.5;
}

function populateOcrTextLayer(
  container: HTMLElement,
  ocr: DarklineOcrPageData,
  viewportWidth: number,
  viewportHeight: number,
  minValidWords = 1
): number {
  const ocrWidth = ocr.width && ocr.width > 0 ? ocr.width : viewportWidth;
  const ocrHeight = ocr.height && ocr.height > 0 ? ocr.height : viewportHeight;
  if (!(ocrWidth > 0 && ocrHeight > 0)) {
    return 0;
  }

  const validWords = ocr.words.filter((word) => {
    if (!word.text || word.text.trim().length === 0) return false;
    const [x0, y0, x1, y1] = word.bbox;
    return (
      Number.isFinite(x0) &&
      Number.isFinite(y0) &&
      Number.isFinite(x1) &&
      Number.isFinite(y1) &&
      x1 > x0 &&
      y1 > y0
    );
  });

  if (validWords.length < minValidWords) {
    return 0;
  }

  const doc = container.ownerDocument;
  const fragment = doc.createDocumentFragment();
  const yScaleToPt = viewportHeight > 0 ? viewportHeight / ocrHeight : 1;

  for (let index = 0; index < validWords.length; index += 1) {
    const word = validWords[index];
    const next = validWords[index + 1];
    const [x0, y0, x1, y1] = word.bbox;

    const leftPct = (x0 / ocrWidth) * 100;
    const topPct = (y0 / ocrHeight) * 100;
    const widthPct = ((x1 - x0) / ocrWidth) * 100;
    const heightPct = ((y1 - y0) / ocrHeight) * 100;
    const fontHeightPt = Math.max(4, (y1 - y0) * yScaleToPt * 0.85);

    const span = doc.createElement('span');
    span.className = 'pb-ocr-word';
    span.dataset.ocrWord = 'true';
    span.style.left = `${leftPct}%`;
    span.style.top = `${topPct}%`;
    span.style.width = `${widthPct}%`;
    span.style.height = `${heightPct}%`;
    span.style.setProperty('--ocr-font-height', `${fontHeightPt}px`);

    const sameLine = next !== undefined && isSameOcrLine(word.bbox, next.bbox);
    span.textContent = sameLine ? `${word.text} ` : word.text;
    fragment.append(span);

    if (next !== undefined && !sameLine) {
      fragment.append(doc.createElement('br'));
    }
  }

  container.replaceChildren(fragment);
  return validWords.length;
}

function releaseCanvas(canvas: Element | null) {
  if (canvas instanceof HTMLCanvasElement) {
    // A canvas of size zero gives its bitmap memory back at once, before the garbage collector.
    canvas.width = 0;
    canvas.height = 0;
  }
  canvas?.remove();
}

function PdfPageInner({
  pdfDoc,
  pageNumber,
  width,
  height,
  fitFactor,
  draw,
  renderScale,
  devicePixelRatio,
  onPageSize,
  onPageDrawn,
  onTextReady,
  loadOcrPage,
  onOcrStatusChange,
  onOcrReady,
  renderOverlay,
}: PdfPageProps) {
  const canvasHostRef = useRef<HTMLDivElement | null>(null);
  const textLayerRef = useRef<HTMLDivElement | null>(null);

  // The bitmap. A new scale draws into a new canvas and swaps it in when it is complete, so the
  // page never flashes white: the old bitmap stays, stretched, until the sharp one is ready.
  useEffect(() => {
    const host = canvasHostRef.current;
    if (!draw || !host || renderScale <= 0) return undefined;

    let cancelled = false;
    let renderTask: RenderTask | null = null;
    let pending: HTMLCanvasElement | null = null;

    const drawPage = async () => {
      const page = await pdfDoc.getPage(pageNumber);
      if (cancelled) return;

      const base = page.getViewport({ scale: 1 });
      onPageSize(pageNumber, base.width, base.height);

      const bitmap = canvasBitmapSize(
        base.width * renderScale,
        base.height * renderScale,
        devicePixelRatio
      );
      const canvas = document.createElement('canvas');
      canvas.width = bitmap.width;
      canvas.height = bitmap.height;
      const context = canvas.getContext('2d', { alpha: false });
      if (!context) return;
      pending = canvas;

      renderTask = page.render({
        canvas,
        canvasContext: context,
        viewport: page.getViewport({ scale: renderScale * bitmap.outputScale }),
      });
      await renderTask.promise;
      if (cancelled) return;

      pending = null;
      const previous = host.firstElementChild;
      host.replaceChildren(canvas);
      releaseCanvas(previous);
      onPageDrawn(pageNumber);
    };

    drawPage().catch((error) => {
      if (!cancelled && !isRenderCancelled(error)) {
        console.error(`PDF page ${pageNumber} could not be drawn`, error);
      }
    });

    return () => {
      cancelled = true;
      renderTask?.cancel();
      releaseCanvas(pending);
    };
  }, [pdfDoc, pageNumber, draw, renderScale, devicePixelRatio, onPageSize, onPageDrawn]);

  // Leaving the window (or the pane) releases the bitmap and the page data of pdf.js.
  useEffect(() => {
    const host = canvasHostRef.current;
    if (!draw || !host) return undefined;
    return () => {
      releaseCanvas(host.firstElementChild);
      void pdfDoc
        .getPage(pageNumber)
        .then((page) => page.cleanup())
        .catch(() => {});
    };
  }, [pdfDoc, pageNumber, draw]);

  // The text layer. Its size follows --pdf-scale in CSS, so a zoom does not build it again.
  // Never overrides real native pdf.js text (>= 60 non-whitespace chars). For image-only pages
  // (0 chars) and sparsely stamped pages (< 60 chars, e.g. a Bates or date stamp on a scanned
  // exhibit), lazily queries Darkline and upgrades to OCR spans only when a real scanned body is
  // recognized.
  useEffect(() => {
    const container = textLayerRef.current;
    if (!draw || !container) return undefined;

    let cancelled = false;
    let textLayer: TextLayer | null = null;
    let reportedLoading = false;

    const reportOcrStatus = (status: PdfPageOcrStatus) => {
      reportedLoading = status === 'loading';
      onOcrStatusChange?.(pageNumber, status);
    };

    const finalizeTextLayer = () => {
      const endOfContent = document.createElement('div');
      endOfContent.className = 'endOfContent';
      container.append(endOfContent);
      onTextReady?.(pageNumber, container);
    };

    const buildText = async () => {
      const page = await pdfDoc.getPage(pageNumber);
      if (cancelled) return;
      const viewport = page.getViewport({ scale: 1 });
      const textContent = await page.getTextContent();
      if (cancelled) return;

      const embeddedChars = countEmbeddedChars(textContent.items);

      if (embeddedChars >= SPARSE_EMBEDDED_TEXT_THRESHOLD) {
        textLayer = new TextLayer({
          textContentSource: textContent,
          container,
          viewport,
        });
        await textLayer.render();
        if (cancelled) return;
        finalizeTextLayer();
        return;
      }

      if (embeddedChars > 0) {
        textLayer = new TextLayer({
          textContentSource: textContent,
          container,
          viewport,
        });
        await textLayer.render();
        if (cancelled) return;
        finalizeTextLayer();

        if (!loadOcrPage) return;

        reportOcrStatus('loading');
        let ocr: DarklineOcrPageResult | null = null;
        try {
          ocr = await loadOcrPage(pageNumber);
        } catch {
          // Darkline OCR is strictly optional; keep the native text layer untouched.
        }
        if (cancelled) return;

        const ocrChars = ocr && ocr.available ? ocr.text.replace(/\s+/g, '').length : 0;
        if (
          ocr &&
          ocr.available &&
          ocr.words.length >= SPARSE_OCR_MIN_WORDS &&
          ocrChars > embeddedChars * 2
        ) {
          const wordCount = populateOcrTextLayer(
            container,
            ocr,
            viewport.width,
            viewport.height,
            SPARSE_OCR_MIN_WORDS
          );
          if (wordCount >= SPARSE_OCR_MIN_WORDS) {
            textLayer.cancel();
            container.dataset.ocrLayer = 'true';
            finalizeTextLayer();
            reportOcrStatus('ready');
            onOcrReady?.(pageNumber);
            return;
          }
        }

        reportOcrStatus('idle');
        return;
      }

      if (loadOcrPage) {
        reportOcrStatus('loading');
        let ocr: DarklineOcrPageResult | null = null;
        try {
          ocr = await loadOcrPage(pageNumber);
        } catch {
          // Darkline OCR is strictly optional; fall back silently.
        }
        if (cancelled) return;
        if (ocr && ocr.available && ocr.words.length > 0) {
          const wordCount = populateOcrTextLayer(container, ocr, viewport.width, viewport.height);
          if (wordCount > 0) {
            container.dataset.ocrLayer = 'true';
            reportOcrStatus('ready');
            onOcrReady?.(pageNumber);
          } else {
            reportOcrStatus('idle');
          }
        } else {
          reportOcrStatus('idle');
        }
      }

      if (cancelled) return;
      finalizeTextLayer();
    };

    buildText().catch((error) => {
      if (!cancelled && !isRenderCancelled(error)) {
        console.error(`The text of PDF page ${pageNumber} could not be read`, error);
      }
    });

    return () => {
      cancelled = true;
      textLayer?.cancel();
      if (reportedLoading) {
        reportedLoading = false;
        onOcrStatusChange?.(pageNumber, 'idle');
      }
      delete container.dataset.ocrLayer;
      container.replaceChildren();
    };
  }, [pdfDoc, pageNumber, draw, onTextReady, loadOcrPage, onOcrStatusChange, onOcrReady]);

  return (
    <div
      className="pb-pdf-page"
      data-page-number={pageNumber}
      style={
        {
          '--pdf-page-fit': fitFactor,
          width: `calc(var(--pdf-scale) * ${width}px)`,
          height: `calc(var(--pdf-scale) * ${height}px)`,
        } as CSSProperties
      }
    >
      <div ref={canvasHostRef} className="pb-pdf-canvas-host" aria-hidden="true" />
      <div
        ref={textLayerRef}
        className="textLayer"
        onPointerDown={(event) => event.currentTarget.classList.add('selecting')}
        onPointerUp={(event) => event.currentTarget.classList.remove('selecting')}
        onPointerCancel={(event) => event.currentTarget.classList.remove('selecting')}
      />
      {draw && renderOverlay ? (
        <div className="pb-pdf-overlay">{renderOverlay({ pageNumber, width, height })}</div>
      ) : null}
    </div>
  );
}

export const PdfPage = memo(PdfPageInner);
