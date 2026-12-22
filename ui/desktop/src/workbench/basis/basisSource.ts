import { basisSourceFromDocx, type BasisSourcePage, type BasisSourceText } from '@patbeam/craft';
import type { PaneFileAccess } from '../panes/PaneContainer';
import { type PdfTextItem, rawTextOfPdfItems } from '../panes/placeLinkText';
import { openPdf, whenIdle } from '../pdf/pdfDocument';

export type BasisSourceRead =
  | { ok: true; sha256: string; text: BasisSourceText }
  | { ok: false; reason: 'unreadable' | 'tracked-changes' };

export async function sha256Of(bytes: Uint8Array): Promise<string> {
  const digest = await window.crypto.subtle.digest('SHA-256', new Uint8Array(bytes));
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, '0')).join('');
}

async function readPdfPages(bytes: Uint8Array): Promise<BasisSourcePage[]> {
  // pdf.js takes the buffer that it gets, so it gets its own copy.
  const opening = openPdf({ loadBytes: async () => bytes.slice() });
  try {
    const pdf = await opening.promise;
    const pages: BasisSourcePage[] = [];
    for (let sheet = 1; sheet <= pdf.numPages; sheet += 1) {
      const content = await (await pdf.getPage(sheet)).getTextContent();
      const items = content.items.filter(
        (item): item is typeof item & PdfTextItem => 'str' in item
      );
      pages.push({ sheet, text: rawTextOfPdfItems(items) });
      if (sheet % 10 === 0) await whenIdle();
    }
    return pages;
  } finally {
    opening.cancel();
  }
}

/** The text and the SHA-256 come from the same bytes, so a save between two reads cannot mix them. */
export async function readBasisSource(
  path: string,
  files: Pick<PaneFileAccess, 'loadBytes'>
): Promise<BasisSourceRead> {
  try {
    if (!files.loadBytes) return { ok: false, reason: 'unreadable' };
    const bytes = await files.loadBytes(path);
    const sha256 = await sha256Of(bytes);
    if (/\.docx$/i.test(path)) {
      const text = basisSourceFromDocx(bytes);
      return text ? { ok: true, sha256, text } : { ok: false, reason: 'tracked-changes' };
    }
    return { ok: true, sha256, text: { kind: 'pdf', pages: await readPdfPages(bytes) } };
  } catch {
    return { ok: false, reason: 'unreadable' };
  }
}

/** The source with the OCR text of the pages that have no text of their own. */
export async function readSheetsWithOcr(
  path: string,
  text: BasisSourceText,
  sheets: readonly number[],
  ocrPdfPage: NonNullable<PaneFileAccess['ocrPdfPage']>
): Promise<{ text: BasisSourceText; readCount: number }> {
  if (text.kind !== 'pdf') return { text, readCount: 0 };
  const read = new Map<number, string>();
  await Promise.all(
    sheets.map(async (sheet) => {
      const page = await ocrPdfPage(path, sheet).catch(() => null);
      if (page?.available && page.text.trim()) read.set(sheet, page.text);
    })
  );
  const pages = text.pages.map((page) => {
    const ocr = read.get(page.sheet);
    return ocr === undefined ? page : { ...page, text: ocr, fromOcr: true };
  });
  return { text: { kind: 'pdf', pages }, readCount: read.size };
}
