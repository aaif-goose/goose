import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const pdfjs = vi.hoisted(() => {
  class FakeRangeTransport {
    length: number;
    initialData: Uint8Array | null;
    onDataRange = vi.fn();
    constructor(length: number, initialData: Uint8Array | null) {
      this.length = length;
      this.initialData = initialData;
    }
  }
  return {
    getDocument: vi.fn(),
    fetchData: vi.fn(),
    PDFDataRangeTransport: FakeRangeTransport,
    GlobalWorkerOptions: { workerSrc: '' },
  };
});

vi.mock('pdfjs-dist', () => pdfjs);

import {
  PdfTransportError,
  RANGE_CHUNK_BYTES,
  bundledPdfAssetUrl,
  describePdfFailure,
  openPdf,
} from './pdfDocument';

const FILE_URL = 'patbeam-file://0123456789abcdef0123456789abcdef/prior%20art/D1.pdf';
const FILE_SIZE = 1_000_000;

function pdfjsError(name: string, message: string): Error {
  const error = new Error(message);
  error.name = name;
  return error;
}

/** A `206` answer for the first part of a file of `FILE_SIZE` bytes. */
function firstPartResponse(): Response {
  return new Response(new Uint8Array(RANGE_CHUNK_BYTES), {
    status: 206,
    headers: { 'Content-Range': `bytes 0-${RANGE_CHUNK_BYTES - 1}/${FILE_SIZE}` },
  });
}

const fetchMock = vi.fn();
const pdfDoc = { numPages: 3 };

beforeEach(() => {
  vi.stubGlobal('fetch', fetchMock);
  pdfjs.getDocument.mockReturnValue({ promise: Promise.resolve(pdfDoc), destroy: vi.fn() });
});

afterEach(() => {
  vi.unstubAllGlobals();
  fetchMock.mockReset();
  pdfjs.getDocument.mockReset();
});

describe('openPdf with a file URL', () => {
  it('reads a long file in ranges and does not read the bytes from IPC', async () => {
    fetchMock.mockResolvedValueOnce(firstPartResponse());
    const loadBytes = vi.fn();

    await expect(openPdf({ fileUrl: FILE_URL, loadBytes }).promise).resolves.toBe(pdfDoc);

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe(FILE_URL);
    expect(init.headers).toEqual({ Range: `bytes=0-${RANGE_CHUNK_BYTES - 1}` });
    expect(loadBytes).not.toHaveBeenCalled();

    const params = pdfjs.getDocument.mock.calls[0][0];
    expect(params.data).toBeUndefined();
    expect(params.range.length).toBe(FILE_SIZE);
    expect(params.range.initialData).toHaveLength(RANGE_CHUNK_BYTES);
    expect(params.rangeChunkSize).toBe(RANGE_CHUNK_BYTES);

    // pdf.js asks for a later part: the transport reads exactly that part and gives it back.
    const part = new Uint8Array(1000).fill(7);
    fetchMock.mockResolvedValueOnce(
      new Response(part, {
        status: 206,
        headers: { 'Content-Range': `bytes 500000-500999/${FILE_SIZE}` },
      })
    );
    params.range.requestDataRange(500_000, 501_000);
    await vi.waitFor(() => expect(params.range.onDataRange).toHaveBeenCalledTimes(1));
    expect(fetchMock.mock.calls[1][1].headers).toEqual({ Range: 'bytes=500000-500999' });
    expect(params.range.onDataRange).toHaveBeenCalledWith(500_000, part);
  });

  it('opens a short file from its first answer', async () => {
    const bytes = new Uint8Array(6098).fill(1);
    fetchMock.mockResolvedValueOnce(
      new Response(bytes, { status: 206, headers: { 'Content-Range': 'bytes 0-6097/6098' } })
    );

    await openPdf({ fileUrl: FILE_URL }).promise;

    const params = pdfjs.getDocument.mock.calls[0][0];
    expect(params.data).toEqual(bytes);
    expect(params.range).toBeUndefined();
  });

  it('reads the bytes from IPC when the request for the URL is refused', async () => {
    // What `fetch` gives when the CSP, CORS or the network refuses the request.
    fetchMock.mockRejectedValueOnce(new TypeError('Failed to fetch'));
    const bytes = new Uint8Array([37, 80, 68, 70]);
    const loadBytes = vi.fn().mockResolvedValue(bytes);

    await expect(openPdf({ fileUrl: FILE_URL, loadBytes }).promise).resolves.toBe(pdfDoc);

    expect(loadBytes).toHaveBeenCalledTimes(1);
    expect(pdfjs.getDocument).toHaveBeenCalledTimes(1);
    expect(pdfjs.getDocument.mock.calls[0][0].data).toBe(bytes);
    expect(console.warn).toHaveBeenCalledWith(expect.stringContaining('Failed to fetch'));
  });

  it.each([403, 404, 500])(
    'reads the bytes from IPC when the URL gives status %i',
    async (status) => {
      fetchMock.mockResolvedValueOnce(new Response('no', { status }));
      const loadBytes = vi.fn().mockResolvedValue(new Uint8Array([37, 80, 68, 70]));

      await openPdf({ fileUrl: FILE_URL, loadBytes }).promise;

      expect(loadBytes).toHaveBeenCalledTimes(1);
    }
  );

  it.each(['PasswordException', 'InvalidPDFException'])(
    'does not hide a %s behind the bytes from IPC',
    async (name) => {
      fetchMock.mockResolvedValueOnce(firstPartResponse());
      const fault = pdfjsError(name, 'pdf.js refused the file');
      pdfjs.getDocument.mockReturnValue({ promise: Promise.reject(fault), destroy: vi.fn() });
      const loadBytes = vi.fn();

      await expect(openPdf({ fileUrl: FILE_URL, loadBytes }).promise).rejects.toBe(fault);

      expect(loadBytes).not.toHaveBeenCalled();
      expect(pdfjs.getDocument).toHaveBeenCalledTimes(1);
    }
  );

  it('gives a transport error, not a file fault, when there are no bytes from IPC', async () => {
    fetchMock.mockRejectedValueOnce(new TypeError('Failed to fetch'));

    const error = await openPdf({ fileUrl: FILE_URL }).promise.catch((reason) => reason);

    expect(error).toBeInstanceOf(PdfTransportError);
    expect(pdfjs.getDocument).not.toHaveBeenCalled();
    expect(describePdfFailure(error)).toEqual({
      kind: 'load-error',
      detail: 'The request for the file did not complete: Failed to fetch',
    });
  });

  it('gives the error of IPC when the URL and the bytes fail', async () => {
    fetchMock.mockRejectedValueOnce(new TypeError('Failed to fetch'));
    const ipcError = new Error('File is too large to read into memory (140 MB)');
    const loadBytes = vi.fn().mockRejectedValue(ipcError);

    await expect(openPdf({ fileUrl: FILE_URL, loadBytes }).promise).rejects.toBe(ipcError);
  });

  it('does not read the bytes from IPC after the pane closed', async () => {
    let refuse: (reason: unknown) => void = () => {};
    fetchMock.mockReturnValueOnce(new Promise((_resolve, reject) => (refuse = reject)));
    const loadBytes = vi.fn();

    const opening = openPdf({ fileUrl: FILE_URL, loadBytes });
    opening.cancel();
    refuse(new DOMException('The request was aborted', 'AbortError'));

    await expect(opening.promise).rejects.toBeInstanceOf(PdfTransportError);
    expect(loadBytes).not.toHaveBeenCalled();
  });
});

describe('openPdf with bytes only', () => {
  it('opens the bytes and makes no request', async () => {
    const bytes = new Uint8Array([37, 80, 68, 70]);

    await openPdf({ loadBytes: () => Promise.resolve(bytes) }).promise;

    expect(fetchMock).not.toHaveBeenCalled();
    expect(pdfjs.getDocument.mock.calls[0][0].data).toBe(bytes);
  });
});

describe('describePdfFailure', () => {
  it('sorts each error by its cause', () => {
    expect(describePdfFailure(pdfjsError('PasswordException', 'No password given'))).toEqual({
      kind: 'password',
    });
    expect(describePdfFailure(pdfjsError('InvalidPDFException', 'Invalid PDF structure.'))).toEqual(
      {
        kind: 'damaged',
      }
    );
    expect(
      describePdfFailure(new PdfTransportError('The request for the file got the status 403'))
    ).toEqual({ kind: 'load-error', detail: 'The request for the file got the status 403' });
    expect(describePdfFailure(new Error('Setting up fake worker failed'))).toEqual({
      kind: 'load-error',
      detail: 'Setting up fake worker failed',
    });
  });
});

describe('the data files of pdf.js', () => {
  it('has the image decoders, the CMaps and the standard fonts in the build', () => {
    // Without jbig2.wasm, each scanned page of an office file is white.
    for (const filename of [
      'jbig2.wasm',
      'openjpeg.wasm',
      'Adobe-Japan1-UCS2.bcmap',
      'UniGB-UCS2-H.bcmap',
      'FoxitSymbol.pfb',
      'LiberationSans-Regular.ttf',
    ]) {
      expect(bundledPdfAssetUrl(filename), filename).toEqual(
        expect.stringContaining(filename.split('.')[0])
      );
    }
    expect(bundledPdfAssetUrl('not-a-file.wasm')).toBeUndefined();
  });

  it('gives pdf.js a factory that reads a data file by its name', async () => {
    fetchMock.mockResolvedValueOnce(firstPartResponse());
    await openPdf({ fileUrl: FILE_URL }).promise;
    const Factory = pdfjs.getDocument.mock.calls[0][0].BinaryDataFactory;
    const wasm = new Uint8Array([0, 97, 115, 109]);
    pdfjs.fetchData.mockResolvedValueOnce(wasm);

    const factory = new Factory();
    await expect(factory.fetch({ kind: 'wasmUrl', filename: 'jbig2.wasm' })).resolves.toBe(wasm);
    expect(pdfjs.fetchData).toHaveBeenCalledWith(bundledPdfAssetUrl('jbig2.wasm'), 'bytes');
    await expect(factory.fetch({ kind: 'wasmUrl', filename: 'missing.wasm' })).rejects.toThrow(
      'missing.wasm'
    );
  });
});
