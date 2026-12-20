import * as pdfjsLib from 'pdfjs-dist';
import pdfWorkerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
import type { DocumentInitParameters, PDFDocumentProxy } from 'pdfjs-dist/types/src/display/api';
import { type DrawingPageSource, type TextItemLike, linesFromTextItems } from './pdfUtils';

pdfjsLib.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;

export type { PDFDocumentProxy };

/**
 * Where the bytes of a PDF come from. Give a minimum of one.
 * - `fileUrl`: a `patbeam-file://` URL that the main process serves. The pane reads it in ranges,
 *   so the first page of a long file shows before the file is complete.
 * - `loadBytes`: the bytes from IPC, as they are. No base64. With a `fileUrl`, this is the second
 *   way: it is used only when the URL cannot be read.
 */
export interface PdfSource {
  fileUrl?: string;
  loadBytes?: () => Promise<Uint8Array>;
}

export interface PdfOpening {
  promise: Promise<PDFDocumentProxy>;
  cancel: () => void;
}

/** Why a PDF did not open. Only `damaged` says that the file itself is bad. */
export type PdfFailure =
  { kind: 'password' } | { kind: 'damaged' } | { kind: 'load-error'; detail: string };

/** The bytes did not arrive: the request was refused, or the answer was not a file part. */
export class PdfTransportError extends Error {
  constructor(message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = 'PdfTransportError';
  }
}

export const RANGE_CHUNK_BYTES = 256 * 1024;

// ───── The decoders, CMaps and fonts of pdf.js ─────

/**
 * pdf.js loads these files when a PDF needs them. The scanned pages of an office file are JBIG2 or
 * JPEG 2000 images: without the decoders, each of these pages is white. A PDF in Japanese, Chinese
 * or Korean needs the CMaps to show its text.
 *
 * Each file gets its own URL from the build. The two patterns are the two places where the package
 * can be: the `node_modules` of the workspace, and the `node_modules` of this project.
 */
const bundledAssetUrlsByPath = import.meta.glob<string>(
  [
    '../../../../node_modules/pdfjs-dist/wasm/{jbig2,openjpeg}.wasm',
    '../../../../node_modules/pdfjs-dist/cmaps/*.bcmap',
    '../../../../node_modules/pdfjs-dist/standard_fonts/*.{pfb,ttf}',
    '../../../node_modules/pdfjs-dist/wasm/{jbig2,openjpeg}.wasm',
    '../../../node_modules/pdfjs-dist/cmaps/*.bcmap',
    '../../../node_modules/pdfjs-dist/standard_fonts/*.{pfb,ttf}',
  ],
  // `exhaustive`: a glob does not look into `node_modules` without it. `no-inline`: a small file
  // stays a file. As a `data:` URL it would make this script larger, and the CSP refuses its load.
  { query: '?url&no-inline', import: 'default', eager: true, exhaustive: true }
);

const bundledAssetUrls = new Map(
  Object.entries(bundledAssetUrlsByPath).map(([path, url]) => [
    path.slice(path.lastIndexOf('/') + 1),
    url,
  ])
);

/** The URL of a pdf.js data file (for example `jbig2.wasm`), or undefined when the build has none. */
export function bundledPdfAssetUrl(filename: string): string | undefined {
  return bundledAssetUrls.get(filename);
}

/** pdf.js asks for a data file by its name. This gives the file from the build. */
class BundledBinaryDataFactory {
  async fetch({ filename }: { kind: string; filename: string }): Promise<Uint8Array> {
    const url = bundledPdfAssetUrl(filename);
    if (!url) throw new Error(`The pdf.js data file "${filename}" is not in this build`);
    return pdfjsLib.fetchData(url, 'bytes');
  }
}

// ───── Range requests on a file URL ─────

interface FilePart {
  bytes: Uint8Array;
  /** The size of the full file. */
  fileSize: number;
}

function messageOf(error: unknown): string {
  if (error instanceof Error && error.message) return error.message;
  return String(error);
}

/**
 * Reads the bytes `begin` to `end - 1` of the file. The server can ignore the range and give the
 * full file (`200`): the part is then the full file.
 */
async function fetchFilePart(
  fileUrl: string,
  begin: number,
  end: number,
  signal: AbortSignal
): Promise<FilePart> {
  let response: Response;
  try {
    response = await fetch(fileUrl, { headers: { Range: `bytes=${begin}-${end - 1}` }, signal });
  } catch (error) {
    throw new PdfTransportError(`The request for the file did not complete: ${messageOf(error)}`, {
      cause: error,
    });
  }

  if (response.status !== 200 && response.status !== 206) {
    throw new PdfTransportError(`The request for the file got the status ${response.status}`);
  }

  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(await response.arrayBuffer());
  } catch (error) {
    throw new PdfTransportError(`The file stopped before its end: ${messageOf(error)}`, {
      cause: error,
    });
  }

  if (response.status === 200) return { bytes, fileSize: bytes.length };

  const total = /^bytes \d+-\d+\/(\d+)$/.exec(response.headers.get('Content-Range') ?? '')?.[1];
  if (total === undefined) {
    throw new PdfTransportError('The answer for a part of the file has no Content-Range header');
  }
  return { bytes, fileSize: Number(total) };
}

/**
 * Gives pdf.js the parts of the file that it asks for. pdf.js makes range requests by itself only
 * on `http:` and `https:` URLs, and a matter file has the scheme `patbeam-file:`.
 */
class FileUrlRangeTransport extends pdfjsLib.PDFDataRangeTransport {
  private readonly fileUrl: string;
  private readonly signal: AbortSignal;

  constructor(fileUrl: string, first: FilePart, signal: AbortSignal) {
    super(first.fileSize, first.bytes);
    this.fileUrl = fileUrl;
    this.signal = signal;
  }

  override requestDataRange(begin: number, end: number): void {
    fetchFilePart(this.fileUrl, begin, end, this.signal)
      .then(({ bytes }) => {
        if (bytes.length !== end - begin) {
          throw new PdfTransportError(
            `The file gave ${bytes.length} bytes for a part of ${end - begin} bytes`
          );
        }
        if (!this.signal.aborted) this.onDataRange(begin, bytes);
      })
      .catch((error) => {
        // pdf.js has no way to take an error for a part. The pages that need it stay empty until
        // the file is opened again (a changed file does that by itself).
        if (!this.signal.aborted) console.warn('A part of the PDF did not load', error);
      });
  }
}

// ───── Open ─────

/**
 * Opens a PDF. With a `fileUrl`, the file is read in ranges. If the URL cannot be read (a transport
 * error, not a fault of the file) and `loadBytes` is given, the bytes come from IPC instead.
 */
export function openPdf(source: PdfSource): PdfOpening {
  const closing = new AbortController();
  let task: ReturnType<typeof pdfjsLib.getDocument> | null = null;

  const start = (params: DocumentInitParameters): Promise<PDFDocumentProxy> => {
    if (closing.signal.aborted) throw new Error('The PDF was closed before it opened');
    task = pdfjsLib.getDocument({ ...params, BinaryDataFactory: BundledBinaryDataFactory });
    return task.promise;
  };

  const fromBytes = async (loadBytes: () => Promise<Uint8Array>) =>
    start({ data: await loadBytes() });

  const fromUrl = async (fileUrl: string) => {
    const first = await fetchFilePart(fileUrl, 0, RANGE_CHUNK_BYTES, closing.signal);
    if (first.bytes.length >= first.fileSize) return start({ data: first.bytes });
    return start({
      range: new FileUrlRangeTransport(fileUrl, first, closing.signal),
      rangeChunkSize: RANGE_CHUNK_BYTES,
      disableAutoFetch: true,
      disableStream: true,
    });
  };

  const open = async (): Promise<PDFDocumentProxy> => {
    const { fileUrl, loadBytes } = source;
    if (!fileUrl) {
      if (!loadBytes) throw new PdfTransportError('The PDF has no source');
      return fromBytes(loadBytes);
    }
    try {
      return await fromUrl(fileUrl);
    } catch (error) {
      const canFallBack =
        loadBytes && error instanceof PdfTransportError && !closing.signal.aborted;
      if (!canFallBack) throw error;
      console.warn(
        `The PDF did not load from its URL. It loads from IPC instead. ${error.message}`
      );
      return fromBytes(loadBytes);
    }
  };

  return {
    promise: open(),
    cancel: () => {
      closing.abort();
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

/** Sorts an error of `openPdf` by its cause, so that a transport error is not called a bad file. */
export function describePdfFailure(error: unknown): PdfFailure {
  if (isPasswordError(error)) return { kind: 'password' };
  if (error instanceof Error && error.name === 'InvalidPDFException') return { kind: 'damaged' };
  return { kind: 'load-error', detail: messageOf(error) };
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
