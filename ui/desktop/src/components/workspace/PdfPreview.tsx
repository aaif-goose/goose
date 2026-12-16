import { useEffect, useRef, useState } from 'react';
import { LoaderCircle, ZoomIn, ZoomOut } from 'lucide-react';
import * as pdfjsLib from 'pdfjs-dist';
import pdfWorkerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
import type { PDFDocumentProxy, RenderTask } from 'pdfjs-dist/types/src/display/api';
import { Button } from '../ui/button';

pdfjsLib.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;

interface PdfPreviewProps {
  base64: string;
}

function PdfPageCanvas({
  pdfDoc,
  pageNumber,
  containerWidth,
  zoom,
}: {
  pdfDoc: PDFDocumentProxy;
  pageNumber: number;
  containerWidth: number;
  zoom: number;
}) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    let cancelled = false;
    let renderTask: RenderTask | null = null;

    const renderPage = async () => {
      const canvas = canvasRef.current;
      if (!canvas) return;

      try {
        const page = await pdfDoc.getPage(pageNumber);
        if (cancelled) return;

        const baseViewport = page.getViewport({ scale: 1 });
        const availableWidth = Math.max(280, containerWidth - 48);
        const fitScale = availableWidth / baseViewport.width;
        const cssScale = Math.max(0.4, Math.min(3, fitScale * zoom));
        const dpr = Math.min(window.devicePixelRatio || 1, 2);

        const cssViewport = page.getViewport({ scale: cssScale });
        const renderViewport = page.getViewport({ scale: cssScale * dpr });

        canvas.width = Math.floor(renderViewport.width);
        canvas.height = Math.floor(renderViewport.height);
        canvas.style.width = `${Math.floor(cssViewport.width)}px`;
        canvas.style.height = `${Math.floor(cssViewport.height)}px`;

        const ctx = canvas.getContext('2d');
        if (!ctx) return;

        renderTask = page.render({
          canvas,
          canvasContext: ctx,
          viewport: renderViewport,
        });
        await renderTask.promise;
      } catch (err) {
        if (!cancelled && !(err instanceof Error && err.name === 'RenderingCancelledException')) {
          console.error(`Failed to render PDF page ${pageNumber}:`, err);
        }
      }
    };

    void renderPage();

    return () => {
      cancelled = true;
      if (renderTask) {
        try {
          renderTask.cancel();
        } catch {
          // Ignore cancellation errors
        }
      }
    };
  }, [pdfDoc, pageNumber, containerWidth, zoom]);

  return (
    <div className="flex flex-col items-center">
      <canvas
        ref={canvasRef}
        className="rounded border border-border-primary bg-white shadow-sm"
      />
      <span className="mt-1.5 text-[11px] text-text-secondary">Page {pageNumber}</span>
    </div>
  );
}

export default function PdfPreview({ base64 }: PdfPreviewProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [containerWidth, setContainerWidth] = useState(560);
  const [pdfDoc, setPdfDoc] = useState<PDFDocumentProxy | null>(null);
  const [numPages, setNumPages] = useState(0);
  const [zoom, setZoom] = useState(1);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const updateWidth = () => {
      if (el.clientWidth > 0) {
        setContainerWidth(el.clientWidth);
      }
    };
    updateWidth();

    const observer = new ResizeObserver(updateWidth);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setPdfDoc(null);
    setNumPages(0);

    let loadingTask: ReturnType<typeof pdfjsLib.getDocument> | null = null;

    try {
      const binary = window.atob(base64);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) {
        bytes[i] = binary.charCodeAt(i);
      }

      loadingTask = pdfjsLib.getDocument({ data: bytes });
      loadingTask.promise
        .then((doc) => {
          if (cancelled) {
            void doc.cleanup();
            return;
          }
          setPdfDoc(doc);
          setNumPages(doc.numPages);
          setLoading(false);
        })
        .catch((err) => {
          if (!cancelled) {
            setError(err instanceof Error ? err.message : 'Unable to render PDF');
            setLoading(false);
          }
        });
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Unable to decode PDF');
      setLoading(false);
    }

    return () => {
      cancelled = true;
      if (loadingTask) {
        void loadingTask.destroy();
      }
    };
  }, [base64]);

  useEffect(() => {
    return () => {
      if (pdfDoc) {
        void pdfDoc.cleanup();
      }
    };
  }, [pdfDoc]);

  const pageNumbers = Array.from({ length: numPages }, (_, idx) => idx + 1);

  return (
    <div className="flex h-full flex-col">
      {/* Compact PDF zoom/page strip */}
      <div className="flex items-center justify-between border-b border-border-primary/60 bg-background-primary/80 px-3 py-1 text-xs text-text-secondary">
        <span>
          {numPages > 0 ? `${numPages} ${numPages === 1 ? 'page' : 'pages'}` : 'PDF'}
        </span>
        <div className="flex items-center gap-1">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-6 w-6 p-0"
            onClick={() => setZoom((z) => Math.max(0.5, Math.round((z - 0.15) * 100) / 100))}
            title="Zoom out"
            aria-label="Zoom out"
          >
            <ZoomOut className="size-3.5" />
          </Button>
          <button
            type="button"
            onClick={() => setZoom(1)}
            className="min-w-[44px] rounded px-1.5 py-0.5 text-center font-mono text-[11px] hover:bg-background-secondary hover:text-text-primary"
            title="Reset zoom to fit width"
          >
            {Math.round(zoom * 100)}%
          </button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-6 w-6 p-0"
            onClick={() => setZoom((z) => Math.min(2.5, Math.round((z + 0.15) * 100) / 100))}
            title="Zoom in"
            aria-label="Zoom in"
          >
            <ZoomIn className="size-3.5" />
          </Button>
        </div>
      </div>

      <div ref={containerRef} className="flex-1 min-h-0 overflow-y-auto px-6 py-5">
        {loading ? (
          <div className="flex h-full items-center justify-center gap-2 text-sm text-text-secondary">
            <LoaderCircle className="size-4 animate-spin" />
            Rendering PDF…
          </div>
        ) : error ? (
          <div className="flex h-full items-center justify-center text-center text-sm text-text-secondary">
            {error}
          </div>
        ) : pdfDoc ? (
          <div className="flex flex-col items-center gap-5 pb-6">
            {pageNumbers.map((pageNumber) => (
              <PdfPageCanvas
                key={pageNumber}
                pdfDoc={pdfDoc}
                pageNumber={pageNumber}
                containerWidth={containerWidth}
                zoom={zoom}
              />
            ))}
          </div>
        ) : null}
      </div>
    </div>
  );
}
