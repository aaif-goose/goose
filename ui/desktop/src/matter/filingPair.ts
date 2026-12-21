import crypto from 'node:crypto';
import fsp from 'node:fs/promises';
import path from 'node:path';
import {
  DocxFormatError,
  buildFilingPair,
  checkStagedChangeGate,
  verifyPdfAgainstDocx,
  type FilingGateResult,
} from '@patbeam/craft';
import { HistoryError, wordLockNamesFor, type TakeSnapshotInput } from '../history/historyEngine';
import {
  checkFilingPairPdf,
  type DarklineOptions,
} from '../workbench/tools/darkline';
import { resolveConfinedMatterFile } from './matterFiles';
import type {
  FilingPdfCheck,
  FilingPdfMismatch,
  FilingPdfVerifyOutcome,
  FilingPdfVerifyRequest,
  MakeFilingPairOutcome,
} from './types';

/**
 * Main-process filing service (ADR 0002 Ticket 8):
 * - Byte-level staged-change gate (`checkMatterFilingGate`)
 * - EPO clean + marked-up `.docx` filing pair generation (`makeMatterFilingPair`)
 * - PDF-vs-DOCX text verification with optional Darkline formal checks (`verifyMatterFilingPdfs`)
 */

const MAX_FILING_DOCX_BYTES = 50 * 1024 * 1024;
const MAX_FILING_PDF_BYTES = 100 * 1024 * 1024;
const MAX_GATE_PATHS = 100;
const MAX_FILING_PAIR_ATTEMPTS = 1_000;

const OPEN_IN_WORD = 'Close the document in Word before making the filing pair.';
const CANNOT_READ_DOCX = 'This document cannot be read. Open it in Word to check it.';
const BASELINE_REQUIRED = 'Choose a baseline version before making the filing pair.';
const BASELINE_UNAVAILABLE = 'The selected baseline version could not be read from History.';
const NO_PDFS_PROVIDED = 'Save both PDFs in Word, then drop or choose them to verify.';

/** An error whose message the attorney can read as is. */
export class FilingPairError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'FilingPairError';
  }
}

/** The part of the history engine that filing pair generation needs. */
export interface FilingPairHistory {
  readFileVersion: (versionId: string, relativePath: string) => Promise<Uint8Array>;
  takeSnapshot: (input: TakeSnapshotInput) => Promise<unknown>;
}

export interface MakeMatterFilingPairInput {
  matterFolder: string;
  relativePath: string;
  baselineVersionId: string;
  history: FilingPairHistory;
  /** Called if recording the post-write History snapshot fails (the pair is already on disk). */
  onHistoryError?: (error: unknown) => void;
}

export interface VerifyMatterFilingPdfsInput extends FilingPdfVerifyRequest {
  matterFolder: string;
  /** Optional Darkline CLI options (primarily for testing). */
  darklineOptions?: DarklineOptions;
}

function toUint8ArrayView(buffer: Buffer | Uint8Array): Uint8Array {
  return new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
}

async function isOpenInWord(fileReal: string): Promise<boolean> {
  const dir = path.dirname(fileReal);
  for (const lockName of wordLockNamesFor(path.basename(fileReal))) {
    try {
      await fsp.access(path.join(dir, lockName));
      return true;
    } catch {
      // No Word lock file of this name.
    }
  }
  return false;
}

async function readConfinedDocx(
  matterFolder: string,
  relativePath: string
): Promise<{ rootReal: string; fileReal: string; relativePath: string; bytes: Uint8Array }> {
  const confined = await resolveConfinedMatterFile(matterFolder, relativePath);
  if (path.extname(confined.fileReal).toLowerCase() !== '.docx') {
    throw new FilingPairError('Filing pair actions work only on Word (.docx) documents.');
  }
  if (confined.stat.size > MAX_FILING_DOCX_BYTES) {
    throw new FilingPairError(
      'This Word document is too large to process here. Open it in Word.'
    );
  }
  const buffer = await fsp.readFile(confined.fileReal);
  return {
    rootReal: confined.rootReal,
    fileReal: confined.fileReal,
    relativePath: confined.relativePath,
    bytes: toUint8ArrayView(buffer),
  };
}

/**
 * Checks the byte-level staged-change gate across one or more `.docx` files inside `matterFolder`.
 * Reads each file's bytes directly from disk — never trusts renderer UI state.
 */
export async function checkMatterFilingGate(
  matterFolder: string,
  relativePaths: readonly string[]
): Promise<FilingGateResult> {
  const inputs: Array<{ path: string; docxBytes: Uint8Array }> = [];
  for (const relativePath of relativePaths) {
    const docx = await readConfinedDocx(matterFolder, relativePath);
    inputs.push({ path: docx.relativePath, docxBytes: docx.bytes });
  }
  try {
    return checkStagedChangeGate(inputs);
  } catch (error) {
    if (error instanceof DocxFormatError) {
      throw new FilingPairError(CANNOT_READ_DOCX);
    }
    throw error;
  }
}

async function linkOrCreateExclusive(tempPath: string, destPath: string, bytes: Uint8Array): Promise<void> {
  try {
    await fsp.link(tempPath, destPath);
  } catch (error) {
    const code = (error as { code?: string } | null)?.code;
    if (code === 'EEXIST') {
      throw error;
    }
    if (code === 'ENOTSUP' || code === 'EPERM' || code === 'EXDEV' || code === 'ENOSYS') {
      // Fallback for filesystems without hard-link support: `wx` still guarantees no overwrite.
      await fsp.writeFile(destPath, bytes, { flag: 'wx' });
      return;
    }
    throw error;
  }
}

function joinPosixRelative(relDir: string, fileName: string): string {
  return relDir === '.' || relDir === '' ? fileName : `${relDir}/${fileName}`;
}

/**
 * Writes the clean and marked-up `.docx` files atomically beside `sourceFileReal` without
 * ever overwriting an existing filing pair.
 */
async function writeFilingPairNonOverwriting(
  sourceFileReal: string,
  sourceRelativePath: string,
  cleanBytes: Uint8Array,
  markedUpBytes: Uint8Array
): Promise<{ cleanPath: string; markedUpPath: string }> {
  const dirReal = path.dirname(sourceFileReal);
  const relDir = path.posix.dirname(sourceRelativePath);
  const stem = path.basename(sourceFileReal, path.extname(sourceFileReal));

  const nonce = crypto.randomBytes(6).toString('hex');
  const tempClean = path.join(dirReal, `.patbeam-filing-${nonce}-clean.tmp`);
  const tempMarked = path.join(dirReal, `.patbeam-filing-${nonce}-marked.tmp`);

  try {
    await fsp.writeFile(tempClean, cleanBytes, { flag: 'wx' });
    await fsp.writeFile(tempMarked, markedUpBytes, { flag: 'wx' });

    for (let attempt = 1; attempt <= MAX_FILING_PAIR_ATTEMPTS; attempt += 1) {
      const suffix = attempt === 1 ? '' : ` (${attempt})`;
      const cleanName = `${stem} - Clean${suffix}.docx`;
      const markedUpName = `${stem} - Marked-up${suffix}.docx`;
      const cleanFull = path.join(dirReal, cleanName);
      const markedUpFull = path.join(dirReal, markedUpName);

      try {
        await linkOrCreateExclusive(tempClean, cleanFull, cleanBytes);
      } catch (error) {
        if ((error as { code?: string } | null)?.code === 'EEXIST') {
          continue;
        }
        throw error;
      }

      try {
        await linkOrCreateExclusive(tempMarked, markedUpFull, markedUpBytes);
      } catch (error) {
        await fsp.unlink(cleanFull).catch(() => undefined);
        if ((error as { code?: string } | null)?.code === 'EEXIST') {
          continue;
        }
        throw error;
      }

      return {
        cleanPath: joinPosixRelative(relDir, cleanName),
        markedUpPath: joinPosixRelative(relDir, markedUpName),
      };
    }

    throw new FilingPairError(
      'Too many filing pairs already exist in this folder. Move older pairs aside and try again.'
    );
  } finally {
    await Promise.all([
      fsp.unlink(tempClean).catch(() => undefined),
      fsp.unlink(tempMarked).catch(() => undefined),
    ]);
  }
}

/**
 * Generates a clean + marked-up EPO `.docx` filing pair against `baselineVersionId`,
 * enforcing the byte-level staged-change gate and T 0353/18 self-check before writing any file.
 */
export async function makeMatterFilingPair(
  input: MakeMatterFilingPairInput
): Promise<MakeFilingPairOutcome> {
  const baselineVersionId = input.baselineVersionId.trim();
  if (!baselineVersionId) {
    return { ok: false, message: BASELINE_REQUIRED };
  }

  const working = await readConfinedDocx(input.matterFolder, input.relativePath);
  if (await isOpenInWord(working.fileReal)) {
    return { ok: false, message: OPEN_IN_WORD };
  }

  let baselineBytes: Uint8Array;
  try {
    baselineBytes = await input.history.readFileVersion(baselineVersionId, working.relativePath);
  } catch (error) {
    const message = error instanceof HistoryError ? error.message : BASELINE_UNAVAILABLE;
    return { ok: false, message };
  }

  let built: ReturnType<typeof buildFilingPair>;
  try {
    built = buildFilingPair(baselineBytes, working.bytes, { workingPath: working.relativePath });
  } catch (error) {
    if (error instanceof DocxFormatError) {
      return { ok: false, message: CANNOT_READ_DOCX };
    }
    throw error;
  }

  // Strict Ticket 8 invariant: on any gate/markup/self-check refusal, write ZERO files.
  if (!built.ok) {
    if (built.code === 'agent-changes-pending') {
      return { ok: false, message: built.message, blockers: built.blockers };
    }
    return { ok: false, message: built.message };
  }

  // Re-check Word lock right before writing so a concurrent Word open is respected.
  if (await isOpenInWord(working.fileReal)) {
    return { ok: false, message: OPEN_IN_WORD };
  }

  const { cleanPath, markedUpPath } = await writeFilingPairNonOverwriting(
    working.fileReal,
    working.relativePath,
    built.cleanDocx,
    built.markedUpDocx
  );

  try {
    await input.history.takeSnapshot({
      kind: 'filing-pair',
      files: [working.relativePath, cleanPath, markedUpPath],
    });
  } catch (error) {
    input.onHistoryError?.(error);
  }

  return {
    ok: true,
    cleanPath,
    markedUpPath,
    stats: {
      changedParagraphs: built.stats.changedParagraphs,
      insertedRuns: built.stats.insertedRuns,
      deletedRuns: built.stats.deletedRuns,
    },
  };
}

function isWhitespaceChar(ch: string): boolean {
  return /\s/u.test(ch);
}

/**
 * Reconstructs page text from pdf.js `page.getTextContent().items`, keeping token order
 * and line breaks (`hasEOL`) while separating adjacent non-whitespace spans with a space.
 */
function buildPageTextFromPdfItems(items: readonly unknown[]): string {
  const parts: string[] = [];
  let lastChar = '';

  for (const item of items) {
    if (item === null || typeof item !== 'object' || !('str' in item)) {
      continue;
    }
    const textItem = item as { str?: unknown; hasEOL?: unknown };
    const str = typeof textItem.str === 'string' ? textItem.str : '';
    const hasEOL = Boolean(textItem.hasEOL);

    if (str.length > 0) {
      if (lastChar && !isWhitespaceChar(lastChar) && !isWhitespaceChar(str[0])) {
        parts.push(' ');
      }
      parts.push(str);
      lastChar = str[str.length - 1];
    }

    if (hasEOL && lastChar && lastChar !== '\n') {
      parts.push('\n');
      lastChar = '\n';
    }
  }

  return parts.join('');
}

/**
 * Extracts text from PDF bytes in the Electron main / Node process using `pdfjs-dist` legacy build.
 * Joins pages with `\f` so `verifyPdfAgainstDocx` can strip isolated page numbers accurately.
 */
export async function extractPdfTextFromBytes(
  pdfBytes: Uint8Array,
  documentLabel: string
): Promise<string> {
  if (pdfBytes.byteLength === 0) {
    throw new FilingPairError(`The ${documentLabel} PDF file is empty.`);
  }
  if (pdfBytes.byteLength > MAX_FILING_PDF_BYTES) {
    throw new FilingPairError(`The ${documentLabel} PDF file is too large to verify.`);
  }

  const pdfjsLib = await import('pdfjs-dist/legacy/build/pdf.mjs');
  const loadingTask = pdfjsLib.getDocument({
    data: new Uint8Array(pdfBytes.buffer, pdfBytes.byteOffset, pdfBytes.byteLength).slice(),
    useSystemFonts: true,
    disableFontFace: true,
    verbosity: 0,
  });

  try {
    const doc = await loadingTask.promise;
    const pages: string[] = [];
    for (let pageNumber = 1; pageNumber <= doc.numPages; pageNumber += 1) {
      const page = await doc.getPage(pageNumber);
      // Keep exact PDF Unicode code points (e.g. U+00B5 micro sign `µm` vs Greek `μ`);
      // `verifyPdfAgainstDocx` performs its own NFC + whitespace normalization.
      const content = await page.getTextContent({ disableNormalization: true });
      pages.push(buildPageTextFromPdfItems(content.items));
    }
    return pages.join('\f');
  } catch {
    throw new FilingPairError(
      `Could not read the ${documentLabel} PDF. Check that it was saved properly from Word.`
    );
  } finally {
    await loadingTask.destroy().catch(() => undefined);
  }
}

interface ResolvedPdfInput {
  bytes: Uint8Array;
  /** Set only when the PDF actually resides inside the confined matter folder (for Darkline). */
  confinedRelativePath?: string;
}

function defaultSiblingPdfPath(docxRelativePath: string): string {
  const dir = path.posix.dirname(docxRelativePath);
  const stem = path.posix.basename(docxRelativePath, path.posix.extname(docxRelativePath));
  return joinPosixRelative(dir, `${stem}.pdf`);
}

async function tryConfinedMatterPdfPath(
  matterFolder: string,
  candidateRelativePath: string
): Promise<{ fileReal: string; relativePath: string; size: number } | null> {
  try {
    const confined = await resolveConfinedMatterFile(matterFolder, candidateRelativePath);
    if (path.extname(confined.fileReal).toLowerCase() !== '.pdf') {
      return null;
    }
    return {
      fileReal: confined.fileReal,
      relativePath: confined.relativePath,
      size: confined.stat.size,
    };
  } catch {
    return null;
  }
}

async function resolvePdfInput(
  matterFolder: string,
  docxRelativePath: string,
  pdfPath: string | undefined,
  pdfBytes: Uint8Array | undefined,
  documentLabel: string
): Promise<ResolvedPdfInput | null> {
  if (pdfBytes && pdfBytes.byteLength > 0) {
    const confinedPath = pdfPath
      ? (await tryConfinedMatterPdfPath(matterFolder, pdfPath))?.relativePath
      : undefined;
    return {
      bytes: toUint8ArrayView(pdfBytes),
      ...(confinedPath ? { confinedRelativePath: confinedPath } : {}),
    };
  }

  if (pdfPath !== undefined && pdfPath.trim().length > 0) {
    // Explicit path without bytes: must strictly satisfy realpath confinement inside matterFolder.
    const confined = await resolveConfinedMatterFile(matterFolder, pdfPath);
    if (path.extname(confined.fileReal).toLowerCase() !== '.pdf') {
      throw new FilingPairError(`The ${documentLabel} file must be a PDF.`);
    }
    if (confined.stat.size > MAX_FILING_PDF_BYTES) {
      throw new FilingPairError(`The ${documentLabel} PDF file is too large to verify.`);
    }
    const buffer = await fsp.readFile(confined.fileReal);
    return {
      bytes: toUint8ArrayView(buffer),
      confinedRelativePath: confined.relativePath,
    };
  }

  // Neither bytes nor explicit path: check for a Word-saved sibling PDF beside the .docx.
  const siblingRel = defaultSiblingPdfPath(docxRelativePath);
  const sibling = await tryConfinedMatterPdfPath(matterFolder, siblingRel);
  if (!sibling || sibling.size > MAX_FILING_PDF_BYTES) {
    return null;
  }
  const buffer = await fsp.readFile(sibling.fileReal);
  return {
    bytes: toUint8ArrayView(buffer),
    confinedRelativePath: sibling.relativePath,
  };
}

/**
 * Verifies Word-saved clean and/or marked-up PDFs against the generated `.docx` filing pair:
 * 1. Word-for-word text verification via `@patbeam/craft`'s `verifyPdfAgainstDocx`.
 * 2. Optional formal PDF checks via Darkline (`embedded fonts`, `A4`, `no encryption`) when
 *    the PDF is inside the matter folder and Darkline is installed; silently falls back otherwise.
 */
export async function verifyMatterFilingPdfs(
  input: VerifyMatterFilingPdfsInput
): Promise<FilingPdfVerifyOutcome> {
  const [cleanDocx, markedUpDocx] = await Promise.all([
    readConfinedDocx(input.matterFolder, input.cleanDocxPath),
    readConfinedDocx(input.matterFolder, input.markedUpDocxPath),
  ]);

  const [cleanPdf, markedUpPdf] = await Promise.all([
    resolvePdfInput(
      input.matterFolder,
      cleanDocx.relativePath,
      input.cleanPdfPath,
      input.cleanPdfBytes,
      'clean'
    ),
    resolvePdfInput(
      input.matterFolder,
      markedUpDocx.relativePath,
      input.markedUpPdfPath,
      input.markedUpPdfBytes,
      'marked-up'
    ),
  ]);

  if (!cleanPdf && !markedUpPdf) {
    throw new FilingPairError(NO_PDFS_PROVIDED);
  }

  const targets: Array<{
    kind: 'clean' | 'marked-up';
    title: string;
    label: string;
    docxBytes: Uint8Array;
    pdf: ResolvedPdfInput;
  }> = [];

  if (cleanPdf) {
    targets.push({
      kind: 'clean',
      title: 'Clean',
      label: 'clean',
      docxBytes: cleanDocx.bytes,
      pdf: cleanPdf,
    });
  }
  if (markedUpPdf) {
    targets.push({
      kind: 'marked-up',
      title: 'Marked-up',
      label: 'marked-up',
      docxBytes: markedUpDocx.bytes,
      pdf: markedUpPdf,
    });
  }

  const checks: FilingPdfCheck[] = [];
  const mismatches: FilingPdfMismatch[] = [];
  const formalIssues: string[] = [];

  for (const target of targets) {
    const pdfText = await extractPdfTextFromBytes(target.pdf.bytes, target.label);

    let verification: ReturnType<typeof verifyPdfAgainstDocx>;
    try {
      verification = verifyPdfAgainstDocx(pdfText, target.docxBytes);
    } catch (error) {
      if (error instanceof DocxFormatError) {
        throw new FilingPairError(CANNOT_READ_DOCX);
      }
      throw error;
    }

    if (verification.ok) {
      checks.push({
        label: `${target.title} PDF text`,
        passed: true,
        detail: `${verification.matchedParagraphs} ${verification.matchedParagraphs === 1 ? 'paragraph' : 'paragraphs'} matched`,
      });
    } else {
      for (const mismatch of verification.mismatches) {
        mismatches.push({
          document: target.kind,
          paraId: mismatch.paraId,
          paragraphIndex: mismatch.paragraphIndex,
          kind: mismatch.kind,
          expectedSnippet: mismatch.expectedSnippet,
          actualSnippet: mismatch.actualSnippet,
        });
      }
    }

    if (target.pdf.confinedRelativePath) {
      try {
        const darkline = await checkFilingPairPdf(
          input.matterFolder,
          target.pdf.confinedRelativePath,
          input.darklineOptions
        );
        if (darkline.available) {
          checks.push(
            {
              label: `${target.title} PDF · Embedded fonts`,
              passed: darkline.allFontsEmbedded,
              detail: darkline.allFontsEmbedded
                ? darkline.fonts.length > 0
                  ? `All ${darkline.fonts.length} fonts embedded`
                  : 'No external fonts'
                : `Not embedded: ${darkline.unembeddedFonts.join(', ')}`,
            },
            {
              label: `${target.title} PDF · A4 page size`,
              passed: darkline.isA4,
              detail: darkline.isA4
                ? `${darkline.pageCount} ${darkline.pageCount === 1 ? 'page' : 'pages'} A4`
                : darkline.nonA4Pages.length > 0
                  ? `Non-A4 on ${darkline.nonA4Pages.length === 1 ? `page ${darkline.nonA4Pages[0]}` : `pages ${darkline.nonA4Pages.join(', ')}`}`
                  : 'Page size not confirmed as A4',
            },
            {
              label: `${target.title} PDF · No encryption`,
              passed: !darkline.encrypted,
              detail: darkline.encrypted ? 'Encrypted' : 'Unencrypted',
            }
          );

          for (const issue of darkline.issues) {
            formalIssues.push(`${target.title} PDF: ${issue}`);
          }
        }
        // When Darkline is absent or schema-mismatched (`available: false`), fall back silently.
      } catch {
        // Optional Darkline formal checks must never break PDF text verification.
      }
    }
  }

  if (mismatches.length > 0 || formalIssues.length > 0) {
    return {
      ok: false,
      mismatches,
      ...(formalIssues.length > 0 ? { formalIssues } : {}),
    };
  }

  return {
    ok: true,
    checks,
  };
}

/** IPC input validation helpers (never trust unvalidated renderer payloads). */
export function parseFilingPaths(value: unknown): string[] {
  if (
    !Array.isArray(value) ||
    value.length > MAX_GATE_PATHS ||
    value.some((item) => typeof item !== 'string' || !item.trim())
  ) {
    throw new FilingPairError('Invalid document list for filing gate check.');
  }
  return value as string[];
}

export function parseFilingBaselineId(value: unknown): string {
  if (typeof value !== 'string' || !value.trim()) {
    throw new FilingPairError(BASELINE_REQUIRED);
  }
  return value.trim();
}

function parseOptionalBytes(value: unknown, fieldName: string): Uint8Array | undefined {
  if (value === undefined || value === null) return undefined;
  if (value instanceof Uint8Array) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  if (value instanceof ArrayBuffer) {
    return new Uint8Array(value);
  }
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  throw new FilingPairError(`Invalid binary data for ${fieldName}.`);
}

function parseOptionalPath(value: unknown, fieldName: string): string | undefined {
  if (value === undefined || value === null || value === '') return undefined;
  if (typeof value !== 'string') {
    throw new FilingPairError(`Invalid path for ${fieldName}.`);
  }
  return value.trim() || undefined;
}

export function parseVerifyPdfsRequest(value: unknown): FilingPdfVerifyRequest {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new FilingPairError('Invalid PDF verification request.');
  }
  const record = value as Record<string, unknown>;
  if (typeof record.cleanDocxPath !== 'string' || !record.cleanDocxPath.trim()) {
    throw new FilingPairError('Clean copy path is required.');
  }
  if (typeof record.markedUpDocxPath !== 'string' || !record.markedUpDocxPath.trim()) {
    throw new FilingPairError('Marked-up copy path is required.');
  }

  const cleanPdfPath = parseOptionalPath(record.cleanPdfPath, 'cleanPdfPath');
  const markedUpPdfPath = parseOptionalPath(record.markedUpPdfPath, 'markedUpPdfPath');
  const cleanPdfBytes = parseOptionalBytes(record.cleanPdfBytes, 'cleanPdfBytes');
  const markedUpPdfBytes = parseOptionalBytes(record.markedUpPdfBytes, 'markedUpPdfBytes');

  return {
    cleanDocxPath: record.cleanDocxPath.trim(),
    markedUpDocxPath: record.markedUpDocxPath.trim(),
    ...(cleanPdfPath ? { cleanPdfPath } : {}),
    ...(markedUpPdfPath ? { markedUpPdfPath } : {}),
    ...(cleanPdfBytes ? { cleanPdfBytes } : {}),
    ...(markedUpPdfBytes ? { markedUpPdfBytes } : {}),
  };
}
