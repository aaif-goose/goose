import { type CSSProperties, type ReactNode, memo, useEffect, useRef } from 'react';
import { TextLayer } from 'pdfjs-dist';
import type { PDFDocumentProxy, RenderTask } from 'pdfjs-dist/types/src/display/api';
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
  renderOverlay?: (page: PdfPageOverlayContext) => ReactNode;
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
  useEffect(() => {
    const container = textLayerRef.current;
    if (!draw || !container) return undefined;

    let cancelled = false;
    let textLayer: TextLayer | null = null;

    const buildText = async () => {
      const page = await pdfDoc.getPage(pageNumber);
      if (cancelled) return;
      textLayer = new TextLayer({
        textContentSource: page.streamTextContent(),
        container,
        viewport: page.getViewport({ scale: 1 }),
      });
      await textLayer.render();
      if (cancelled) return;
      const endOfContent = document.createElement('div');
      endOfContent.className = 'endOfContent';
      container.append(endOfContent);
      onTextReady?.(pageNumber, container);
    };

    buildText().catch((error) => {
      if (!cancelled && !isRenderCancelled(error)) {
        console.error(`The text of PDF page ${pageNumber} could not be read`, error);
      }
    });

    return () => {
      cancelled = true;
      textLayer?.cancel();
      container.replaceChildren();
    };
  }, [pdfDoc, pageNumber, draw, onTextReady]);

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
