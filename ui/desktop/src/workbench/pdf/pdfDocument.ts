import * as pdfjsLib from 'pdfjs-dist';
import pdfWorkerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
import type { PDFDocumentProxy } from 'pdfjs-dist/types/src/display/api';
import { type DrawingPageSource, type TextItemLike, linesFromTextItems } from './pdfUtils';

pdfjsLib.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;

export type { PDFDocumentProxy };

/**
 * Where the bytes of a PDF come from.
 * - `fileUrl`: a URL that the main process serves. With range requests, pdf.js reads only the parts
 *   it needs, so the first page of a long file shows before the file is complete.
 * - `loadBytes`: the bytes from IPC, as they are. No base64.
 */
export type PdfSource = { fileUrl: string } | { loadBytes: () => Promise<Uint8Array> };

export interface PdfOpening {
  promise: Promise<PDFDocumentProxy>;
  cancel: () => void;
}

const RANGE_CHUNK_BYTES = 256 * 1024;

export function openPdf(source: PdfSource): PdfOpening {
  let cancelled = false;
  let task: ReturnType<typeof pdfjsLib.getDocument> | null = null;

  const start = (params: Parameters<typeof pdfjsLib.getDocument>[0]) => {
    task = pdfjsLib.getDocument(params);
    return task.promise;
  };

  const promise =
    'fileUrl' in source
      ? start({
          url: source.fileUrl,
          rangeChunkSize: RANGE_CHUNK_BYTES,
          disableAutoFetch: true,
          disableStream: true,
        })
      : source.loadBytes().then((data) => {
          if (cancelled) throw new Error('The PDF was closed before it opened');
          return start({ data });
        });

  return {
    promise,
    cancel: () => {
      cancelled = true;
      void task?.destroy();
    },
  };
}

export function isRenderCancelled(error: unknown): boolean {
  return (
    error instanceof Error &&
    (error.name === 'RenderingCancelledException' || error.name === 'AbortException')
  );
}

export function isPasswordError(error: unknown): boolean {
  return error instanceof Error && error.name === 'PasswordException';
}

type PdfOutlineEntry = Awaited<ReturnType<PDFDocumentProxy['getOutline']>>[number];

/** The bookmarks and the page text of a pdf.js document, for `detectFirstDrawingPage`. */
export function drawingSourceOf(pdfDoc: PDFDocumentProxy): DrawingPageSource<PdfOutlineEntry> {
  return {
    pageCount: pdfDoc.numPages,
    getOutline: async () => (await pdfDoc.getOutline()) ?? [],
    resolveOutlinePage: async (entry) => {
      const dest =
        typeof entry.dest === 'string' ? await pdfDoc.getDestination(entry.dest) : entry.dest;
      if (!Array.isArray(dest) || dest.length === 0) return null;
      const target = dest[0];
      if (typeof target === 'number') return target + 1;
      return (await pdfDoc.getPageIndex(target)) + 1;
    },
    getPageLines: async (pageNumber) => {
      const page = await pdfDoc.getPage(pageNumber);
      const content = await page.getTextContent();
      const items = content.items.filter(
        (item): item is typeof item & TextItemLike => 'str' in item
      );
      return linesFromTextItems(items);
    },
  };
}

/** Gives way to the drawing of pages between two steps of a background task. */
export function whenIdle(): Promise<void> {
  return new Promise((resolve) => {
    if (typeof window.requestIdleCallback === 'function') {
      window.requestIdleCallback(() => resolve(), { timeout: 250 });
    } else {
      window.setTimeout(resolve, 16);
    }
  });
}
