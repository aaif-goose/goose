import { execFile, type ExecFileException } from 'node:child_process';
import fs from 'node:fs/promises';
import path from 'node:path';

/**
 * Schema contracts tested against Darkline (`anomalyco/darkline`, release 1.1.1+).
 * If the installed binary returns any other schema name or version, PatBeam
 * falls back cleanly to its in-app checks rather than guessing at unknown fields.
 */
export const DARKLINE_SCHEMAS = {
  info: 'reader.info/1',
  fonts: 'reader.fonts/1',
  diff: 'reader.diff/1',
  ocr: 'reader.ocr/1',
} as const;

export type DarklineJobName = keyof typeof DARKLINE_SCHEMAS;
export type DarklineSchemaName = (typeof DARKLINE_SCHEMAS)[DarklineJobName];

/**
 * Only these subcommands may ever be executed by the PatBeam Darkline CLI bridge.
 * `highlight` and any PDF-mutating commands are explicitly forbidden (ADR 0002 Ticket 8).
 */
const ALLOWED_SUBCOMMANDS = new Set<string>(['--version', 'info', 'fonts', 'diff', 'ocr']);

/** Default timeouts & buffer limits so a misbehaving subprocess never hangs Electron. */
export const DEFAULT_DARKLINE_TIMEOUT_MS = 30_000;
export const DEFAULT_DARKLINE_OCR_TIMEOUT_MS = 60_000;
export const DEFAULT_DARKLINE_MAX_BUFFER_BYTES = 8 * 1024 * 1024;

/** ISO A4 page dimensions in PDF points (210 mm × 297 mm at 72 pt/in) with EPO tolerance. */
const A4_WIDTH_PT = 595.28;
const A4_HEIGHT_PT = 841.89;
const A4_TOLERANCE_PT = 4.0;

export interface DarklineOptions {
  /** Override the `darkline` executable name or absolute path (e.g. for tests). */
  binaryPath?: string;
  /** Maximum subprocess runtime in milliseconds. */
  timeoutMs?: number;
  /** Maximum buffered stdout/stderr size in bytes. */
  maxBufferBytes?: number;
  /** Environment variables passed to the subprocess (defaults to `process.env`). */
  env?: Record<string, string | undefined>;
}

export type DarklineFallbackReason =
  | 'not-installed'
  | 'schema-mismatch'
  | 'invalid-json'
  | 'command-failed'
  | 'timeout';

export interface DarklineFallbackResult {
  available: false;
  fallbackReason: DarklineFallbackReason;
  expectedSchema?: DarklineSchemaName;
  receivedSchema?: string | null;
  message?: string;
}

export type DarklineDetectionResult =
  | {
      available: true;
      binaryPath: string;
      version: string;
      rawVersionOutput: string;
    }
  | DarklineFallbackResult;

export interface DarklinePageSize {
  page: number;
  widthPt: number;
  heightPt: number;
  isA4: boolean;
}

export interface DarklineFontEntry {
  name: string;
  embedded: boolean;
  subset?: boolean;
  type?: string;
}

export interface DarklineFilingPairCheckData {
  available: true;
  schemas: {
    info: typeof DARKLINE_SCHEMAS.info;
    fonts: typeof DARKLINE_SCHEMAS.fonts;
  };
  pageCount: number;
  encrypted: boolean;
  isA4: boolean;
  nonA4Pages: number[];
  pageSizes: DarklinePageSize[];
  allFontsEmbedded: boolean;
  fonts: DarklineFontEntry[];
  unembeddedFonts: string[];
  passed: boolean;
  issues: string[];
}

export type DarklineFilingPairCheckResult = DarklineFilingPairCheckData | DarklineFallbackResult;

export interface DarklineDiffPage {
  page: number;
  changed: boolean;
  addedWords: number;
  removedWords: number;
  movedBlocks: number;
  summary?: string;
}

export interface DarklineDiffData {
  available: true;
  schema: typeof DARKLINE_SCHEMAS.diff;
  identical: boolean;
  pagesCompared: number;
  pagesChanged: number;
  addedWords: number;
  removedWords: number;
  pages: DarklineDiffPage[];
}

export type DarklineDiffResult = DarklineDiffData | DarklineFallbackResult;

export interface DarklineOcrWord {
  text: string;
  /** Bounding box `[x0, y0, x1, y1]` in page coordinates. */
  bbox: [number, number, number, number];
  confidence?: number;
}

export interface DarklineOcrPageData {
  available: true;
  schema: typeof DARKLINE_SCHEMAS.ocr;
  page: number;
  text: string;
  words: DarklineOcrWord[];
}

export type DarklineOcrPageResult = DarklineOcrPageData | DarklineFallbackResult;

/**
 * Raised before spawning `darkline` whenever a requested path escapes the
 * matter folder (via `..`, absolute paths, null bytes, or symlinks) or an
 * invalid/forbidden argument is constructed.
 */
export class DarklineConfinementError extends Error {
  readonly code: 'INVALID_MATTER_FOLDER' | 'PATH_OUTSIDE_MATTER' | 'INVALID_ARGUMENT';

  constructor(
    code: 'INVALID_MATTER_FOLDER' | 'PATH_OUTSIDE_MATTER' | 'INVALID_ARGUMENT',
    message: string
  ) {
    super(message);
    this.name = 'DarklineConfinementError';
    this.code = code;
  }
}

function isWithinRoot(rootReal: string, candidateReal: string): boolean {
  const rel = path.relative(rootReal, candidateReal);
  return rel !== '' && !rel.startsWith('..') && !path.isAbsolute(rel);
}

/**
 * Resolves `matterFolder` to its real directory path and validates that
 * `targetPath` is strictly confined inside `matterFolder` both lexically and
 * after `fs.realpath` symlink resolution.
 *
 * Returns the canonical matter root and a safe relative path for Darkline argv.
 */
async function confineMatterTarget(
  matterFolder: string,
  targetPath: string
): Promise<{ canonicalRoot: string; confinedArg: string }> {
  if (!matterFolder || matterFolder.includes('\0')) {
    throw new DarklineConfinementError('INVALID_MATTER_FOLDER', 'Matter folder path is invalid.');
  }
  if (!targetPath || targetPath.includes('\0')) {
    throw new DarklineConfinementError('PATH_OUTSIDE_MATTER', 'Target PDF path is empty or invalid.');
  }
  if (path.isAbsolute(targetPath)) {
    throw new DarklineConfinementError(
      'PATH_OUTSIDE_MATTER',
      `Target path must be relative to the matter folder: ${targetPath}`
    );
  }

  let canonicalRoot: string;
  try {
    const rootStat = await fs.stat(matterFolder);
    if (!rootStat.isDirectory()) {
      throw new DarklineConfinementError(
        'INVALID_MATTER_FOLDER',
        `Matter folder is not a directory: ${matterFolder}`
      );
    }
    canonicalRoot = await fs.realpath(matterFolder);
  } catch (error) {
    if (error instanceof DarklineConfinementError) throw error;
    throw new DarklineConfinementError(
      'INVALID_MATTER_FOLDER',
      `Matter folder does not exist or cannot be accessed: ${matterFolder}`
    );
  }

  // First enforce lexical confinement before touching the target on disk.
  const lexicalCandidate = path.resolve(canonicalRoot, targetPath);
  if (!isWithinRoot(canonicalRoot, lexicalCandidate)) {
    throw new DarklineConfinementError(
      'PATH_OUTSIDE_MATTER',
      `Refused path outside matter folder: ${targetPath}`
    );
  }

  // Next enforce realpath confinement (blocks symlinks inside the matter folder pointing outside).
  let canonicalTarget: string;
  try {
    canonicalTarget = await fs.realpath(lexicalCandidate);
  } catch (error) {
    const errno = (error as { code?: string } | null)?.code;
    if (errno === 'ENOENT') {
      // Even when the file doesn't exist, check whether any existing ancestor symlink escapes.
      let ancestor = path.dirname(lexicalCandidate);
      while (ancestor.length >= canonicalRoot.length && ancestor !== path.dirname(ancestor)) {
        try {
          const ancestorReal = await fs.realpath(ancestor);
          if (ancestorReal !== canonicalRoot && !isWithinRoot(canonicalRoot, ancestorReal)) {
            throw new DarklineConfinementError(
              'PATH_OUTSIDE_MATTER',
              `Refused symlinked ancestor outside matter folder: ${targetPath}`
            );
          }
          break;
        } catch (ancestorError) {
          if (ancestorError instanceof DarklineConfinementError) throw ancestorError;
          ancestor = path.dirname(ancestor);
        }
      }
      throw new DarklineConfinementError(
        'PATH_OUTSIDE_MATTER',
        `Target PDF does not exist inside matter folder: ${targetPath}`
      );
    }
    throw new DarklineConfinementError(
      'PATH_OUTSIDE_MATTER',
      `Cannot access target PDF inside matter folder: ${targetPath}`
    );
  }

  if (!isWithinRoot(canonicalRoot, canonicalTarget)) {
    throw new DarklineConfinementError(
      'PATH_OUTSIDE_MATTER',
      `Refused symlink resolving outside matter folder: ${targetPath}`
    );
  }

  const targetStat = await fs.stat(canonicalTarget);
  if (!targetStat.isFile()) {
    throw new DarklineConfinementError(
      'PATH_OUTSIDE_MATTER',
      `Target path is not a file: ${targetPath}`
    );
  }

  const relativeFromRoot = path.relative(canonicalRoot, canonicalTarget);
  // Prevent a filename starting with '-' from ever being interpreted as a CLI flag.
  const safeRelative = relativeFromRoot.startsWith('-')
    ? `.${path.sep}${relativeFromRoot}`
    : relativeFromRoot;

  return { canonicalRoot, confinedArg: safeRelative };
}

/**
 * Runtime invariant guard checked right before `execFile`:
 * - Subcommand must be in `ALLOWED_SUBCOMMANDS` (never `highlight` or mutating verbs).
 * - `--allow-any-path` is strictly forbidden in any form.
 */
function assertSafeDarklineArgv(args: readonly string[]): void {
  if (args.length === 0) {
    throw new DarklineConfinementError('INVALID_ARGUMENT', 'Darkline arguments cannot be empty.');
  }
  const subcommand = args[0];
  if (!ALLOWED_SUBCOMMANDS.has(subcommand)) {
    throw new DarklineConfinementError(
      'INVALID_ARGUMENT',
      `Darkline subcommand "${subcommand}" is not allowed by PatBeam.`
    );
  }
  for (const arg of args) {
    if (arg === '--allow-any-path' || arg.startsWith('--allow-any-path=')) {
      throw new DarklineConfinementError(
        'INVALID_ARGUMENT',
        'Darkline must never be invoked with --allow-any-path.'
      );
    }
  }
}

type RawExecResult =
  | { ok: true; stdout: string; stderr: string }
  | { ok: false; fallback: DarklineFallbackResult };

function runDarklineProcess(
  args: readonly string[],
  cwd: string | undefined,
  options: DarklineOptions,
  defaultTimeoutMs: number
): Promise<RawExecResult> {
  assertSafeDarklineArgv(args);

  const binary = options.binaryPath?.trim() || 'darkline';
  const timeoutMs = options.timeoutMs ?? defaultTimeoutMs;
  const maxBufferBytes = options.maxBufferBytes ?? DEFAULT_DARKLINE_MAX_BUFFER_BYTES;

  return new Promise((resolve) => {
    execFile(
      binary,
      [...args],
      {
        shell: false,
        cwd,
        timeout: timeoutMs,
        maxBuffer: maxBufferBytes,
        encoding: 'utf8',
        windowsHide: true,
        env: options.env ?? process.env,
      },
      (error: ExecFileException | null, stdout: string, stderr: string) => {
        if (!error) {
          resolve({ ok: true, stdout, stderr });
          return;
        }

        const errCode = (error as { code?: string | number }).code;
        if (errCode === 'ENOENT') {
          resolve({
            ok: false,
            fallback: {
              available: false,
              fallbackReason: 'not-installed',
              message: `Darkline executable "${binary}" was not found on PATH.`,
            },
          });
          return;
        }

        if (error.killed || errCode === 'ETIMEDOUT') {
          resolve({
            ok: false,
            fallback: {
              available: false,
              fallbackReason: 'timeout',
              message: `Darkline timed out after ${timeoutMs} ms.`,
            },
          });
          return;
        }

        const detail = stderr.trim() || error.message;
        resolve({
          ok: false,
          fallback: {
            available: false,
            fallbackReason: 'command-failed',
            message: detail || 'Darkline exited with a non-zero status.',
          },
        });
      }
    );
  });
}

type JsonCommandResult =
  | { ok: true; payload: Record<string, unknown> }
  | { ok: false; fallback: DarklineFallbackResult };

async function runDarklineJsonCommand(
  args: readonly string[],
  expectedSchema: DarklineSchemaName,
  canonicalRoot: string,
  options: DarklineOptions,
  defaultTimeoutMs = DEFAULT_DARKLINE_TIMEOUT_MS
): Promise<JsonCommandResult> {
  const execResult = await runDarklineProcess(args, canonicalRoot, options, defaultTimeoutMs);
  if (!execResult.ok) {
    return execResult;
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(execResult.stdout);
  } catch {
    return {
      ok: false,
      fallback: {
        available: false,
        fallbackReason: 'invalid-json',
        expectedSchema,
        message: 'Darkline returned output that could not be parsed as JSON.',
      },
    };
  }

  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return {
      ok: false,
      fallback: {
        available: false,
        fallbackReason: 'schema-mismatch',
        expectedSchema,
        receivedSchema: null,
        message: 'Darkline JSON payload is not an object.',
      },
    };
  }

  const record = parsed as Record<string, unknown>;
  const receivedSchema = typeof record.schema === 'string' ? record.schema : null;
  if (receivedSchema !== expectedSchema) {
    return {
      ok: false,
      fallback: {
        available: false,
        fallbackReason: 'schema-mismatch',
        expectedSchema,
        receivedSchema,
        message: `Expected Darkline schema "${expectedSchema}", received "${receivedSchema ?? 'none'}".`,
      },
    };
  }

  return { ok: true, payload: record };
}

function asNumber(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined;
}

function asString(value: unknown): string | undefined {
  return typeof value === 'string' ? value : undefined;
}

function asBoolean(value: unknown): boolean | undefined {
  return typeof value === 'boolean' ? value : undefined;
}

function isA4Dimensions(widthPt: number, heightPt: number): boolean {
  const portrait =
    Math.abs(widthPt - A4_WIDTH_PT) <= A4_TOLERANCE_PT &&
    Math.abs(heightPt - A4_HEIGHT_PT) <= A4_TOLERANCE_PT;
  const landscape =
    Math.abs(widthPt - A4_HEIGHT_PT) <= A4_TOLERANCE_PT &&
    Math.abs(heightPt - A4_WIDTH_PT) <= A4_TOLERANCE_PT;
  return portrait || landscape;
}

function parseVersionString(stdout: string): string {
  const trimmed = stdout.trim();
  const semverMatch = trimmed.match(/(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)/);
  return semverMatch ? semverMatch[1] : trimmed;
}

/**
 * Discovers `darkline` on `PATH` (or at `options.binaryPath`) and reads its version.
 * Returns `{ available: false, fallbackReason: 'not-installed' }` when absent and
 * never throws an unhandled error on missing binaries.
 */
export async function detectDarkline(
  options: DarklineOptions = {}
): Promise<DarklineDetectionResult> {
  const binaryPath = options.binaryPath?.trim() || 'darkline';
  const result = await runDarklineProcess(['--version'], undefined, options, 10_000);
  if (!result.ok) {
    return result.fallback;
  }

  const rawVersionOutput = result.stdout.trim();
  const version = parseVersionString(rawVersionOutput);
  if (!version) {
    return {
      available: false,
      fallbackReason: 'command-failed',
      message: 'Darkline returned an empty version response.',
    };
  }

  return {
    available: true,
    binaryPath,
    version,
    rawVersionOutput,
  };
}

/**
 * Job 1 (ADR 0002 Ticket 8): Formal PDF checks for an EPO filing pair PDF.
 * Runs `darkline info --json` and `darkline fonts --json` confined to `matterFolder`
 * and reports A4 page size, embedded fonts, and encryption status.
 */
export async function checkFilingPairPdf(
  matterFolder: string,
  relativePdfPath: string,
  options: DarklineOptions = {}
): Promise<DarklineFilingPairCheckResult> {
  const { canonicalRoot, confinedArg } = await confineMatterTarget(matterFolder, relativePdfPath);

  const infoResult = await runDarklineJsonCommand(
    ['info', '--json', '--root', canonicalRoot, confinedArg],
    DARKLINE_SCHEMAS.info,
    canonicalRoot,
    options
  );
  if (!infoResult.ok) {
    return infoResult.fallback;
  }

  const fontsResult = await runDarklineJsonCommand(
    ['fonts', '--json', '--root', canonicalRoot, confinedArg],
    DARKLINE_SCHEMAS.fonts,
    canonicalRoot,
    options
  );
  if (!fontsResult.ok) {
    return fontsResult.fallback;
  }

  const info = infoResult.payload;
  const fontsPayload = fontsResult.payload;

  const encrypted = Boolean(asBoolean(info.encrypted) ?? asBoolean(info.is_encrypted) ?? false);

  const pageSizes: DarklinePageSize[] = [];
  if (Array.isArray(info.pages)) {
    info.pages.forEach((entry, index) => {
      if (entry && typeof entry === 'object') {
        const pageObj = entry as Record<string, unknown>;
        const widthPt = asNumber(pageObj.width_pt) ?? asNumber(pageObj.width);
        const heightPt = asNumber(pageObj.height_pt) ?? asNumber(pageObj.height);
        const pageNum = asNumber(pageObj.page) ?? index + 1;
        if (widthPt !== undefined && heightPt !== undefined) {
          pageSizes.push({
            page: pageNum,
            widthPt,
            heightPt,
            isA4: isA4Dimensions(widthPt, heightPt),
          });
        }
      }
    });
  } else if (info.page_size && typeof info.page_size === 'object') {
    const sizeObj = info.page_size as Record<string, unknown>;
    const widthPt = asNumber(sizeObj.width_pt) ?? asNumber(sizeObj.width);
    const heightPt = asNumber(sizeObj.height_pt) ?? asNumber(sizeObj.height);
    if (widthPt !== undefined && heightPt !== undefined) {
      pageSizes.push({
        page: 1,
        widthPt,
        heightPt,
        isA4: isA4Dimensions(widthPt, heightPt),
      });
    }
  }

  const pageCount =
    asNumber(info.page_count) ?? asNumber(info.pages_count) ?? pageSizes.length;
  const nonA4Pages = pageSizes.filter((p) => !p.isA4).map((p) => p.page);
  const explicitIsA4 = asBoolean(info.is_a4);
  const isA4 =
    pageSizes.length > 0 ? nonA4Pages.length === 0 : explicitIsA4 !== undefined ? explicitIsA4 : false;

  const fonts: DarklineFontEntry[] = [];
  if (Array.isArray(fontsPayload.fonts)) {
    for (const rawFont of fontsPayload.fonts) {
      if (rawFont && typeof rawFont === 'object') {
        const fontObj = rawFont as Record<string, unknown>;
        const name = asString(fontObj.name) ?? asString(fontObj.base_font) ?? 'Unknown';
        const embedded = Boolean(asBoolean(fontObj.embedded) ?? false);
        const subset = asBoolean(fontObj.subset);
        const type = asString(fontObj.type) ?? asString(fontObj.subtype);
        fonts.push({
          name,
          embedded,
          ...(subset !== undefined ? { subset } : {}),
          ...(type !== undefined ? { type } : {}),
        });
      }
    }
  }

  const unembeddedFonts = fonts.filter((font) => !font.embedded).map((font) => font.name);
  const allFontsEmbedded = unembeddedFonts.length === 0;

  const issues: string[] = [];
  if (encrypted) {
    issues.push('PDF is encrypted (EPO filings must be unencrypted).');
  }
  if (!isA4) {
    if (nonA4Pages.length > 0) {
      issues.push(
        `Non-A4 page size detected on ${nonA4Pages.length === 1 ? `page ${nonA4Pages[0]}` : `pages ${nonA4Pages.join(', ')}`}.`
      );
    } else {
      issues.push('PDF page size could not be confirmed as A4.');
    }
  }
  if (!allFontsEmbedded) {
    issues.push(`Fonts not embedded: ${unembeddedFonts.join(', ')}.`);
  }

  return {
    available: true,
    schemas: {
      info: DARKLINE_SCHEMAS.info,
      fonts: DARKLINE_SCHEMAS.fonts,
    },
    pageCount,
    encrypted,
    isA4,
    nonA4Pages,
    pageSizes,
    allFontsEmbedded,
    fonts,
    unembeddedFonts,
    passed: issues.length === 0,
    issues,
  };
}

/**
 * Job 2 (ADR 0002 Ticket 8): Compare two PDFs inside `matterFolder` using
 * `darkline diff --json` for the History PDF compare enhancement.
 */
export async function diffPdfsWithDarkline(
  matterFolder: string,
  beforePath: string,
  afterPath: string,
  options: DarklineOptions = {}
): Promise<DarklineDiffResult> {
  const before = await confineMatterTarget(matterFolder, beforePath);
  const after = await confineMatterTarget(matterFolder, afterPath);

  const diffResult = await runDarklineJsonCommand(
    ['diff', '--json', '--root', before.canonicalRoot, before.confinedArg, after.confinedArg],
    DARKLINE_SCHEMAS.diff,
    before.canonicalRoot,
    options
  );
  if (!diffResult.ok) {
    return diffResult.fallback;
  }

  const payload = diffResult.payload;
  const pages: DarklineDiffPage[] = [];
  if (Array.isArray(payload.pages)) {
    payload.pages.forEach((rawPage, index) => {
      if (rawPage && typeof rawPage === 'object') {
        const pageObj = rawPage as Record<string, unknown>;
        const addedWords = asNumber(pageObj.added_words) ?? asNumber(pageObj.addedWords) ?? 0;
        const removedWords = asNumber(pageObj.removed_words) ?? asNumber(pageObj.removedWords) ?? 0;
        const movedBlocks = asNumber(pageObj.moved_blocks) ?? asNumber(pageObj.movedBlocks) ?? 0;
        const changed =
          asBoolean(pageObj.changed) ?? (addedWords > 0 || removedWords > 0 || movedBlocks > 0);
        const summary = asString(pageObj.summary);
        pages.push({
          page: asNumber(pageObj.page) ?? index + 1,
          changed,
          addedWords,
          removedWords,
          movedBlocks,
          ...(summary !== undefined ? { summary } : {}),
        });
      }
    });
  }

  const pagesCompared = asNumber(payload.pages_compared) ?? pages.length;
  const pagesChanged =
    asNumber(payload.pages_changed) ?? pages.filter((page) => page.changed).length;
  const addedWords =
    asNumber(payload.added_words) ?? pages.reduce((sum, page) => sum + page.addedWords, 0);
  const removedWords =
    asNumber(payload.removed_words) ?? pages.reduce((sum, page) => sum + page.removedWords, 0);
  const identical =
    asBoolean(payload.identical) ?? (pagesChanged === 0 && addedWords === 0 && removedWords === 0);

  return {
    available: true,
    schema: DARKLINE_SCHEMAS.diff,
    identical,
    pagesCompared,
    pagesChanged,
    addedWords,
    removedWords,
    pages,
  };
}

/**
 * Job 3 (ADR 0002 Ticket 8): Optional local OCR for a single scanned PDF page
 * using `darkline ocr --json`.
 */
export async function ocrPdfPageWithDarkline(
  matterFolder: string,
  relativePdfPath: string,
  pageNumber: number,
  options: DarklineOptions = {}
): Promise<DarklineOcrPageResult> {
  if (!Number.isInteger(pageNumber) || pageNumber < 1) {
    throw new DarklineConfinementError(
      'INVALID_ARGUMENT',
      `OCR page number must be a positive integer (received ${String(pageNumber)}).`
    );
  }

  const { canonicalRoot, confinedArg } = await confineMatterTarget(matterFolder, relativePdfPath);

  const ocrResult = await runDarklineJsonCommand(
    ['ocr', '--json', '--root', canonicalRoot, '--page', String(pageNumber), confinedArg],
    DARKLINE_SCHEMAS.ocr,
    canonicalRoot,
    options,
    DEFAULT_DARKLINE_OCR_TIMEOUT_MS
  );
  if (!ocrResult.ok) {
    return ocrResult.fallback;
  }

  const payload = ocrResult.payload;
  const words: DarklineOcrWord[] = [];

  const rawWords = Array.isArray(payload.words)
    ? payload.words
    : Array.isArray(payload.pages) &&
        payload.pages[0] &&
        typeof payload.pages[0] === 'object' &&
        Array.isArray((payload.pages[0] as Record<string, unknown>).words)
      ? ((payload.pages[0] as Record<string, unknown>).words as unknown[])
      : [];

  for (const rawWord of rawWords) {
    if (rawWord && typeof rawWord === 'object') {
      const wordObj = rawWord as Record<string, unknown>;
      const text = asString(wordObj.text);
      const rawBbox = wordObj.bbox;
      if (
        text !== undefined &&
        Array.isArray(rawBbox) &&
        rawBbox.length === 4 &&
        rawBbox.every((n) => typeof n === 'number' && Number.isFinite(n))
      ) {
        const confidence = asNumber(wordObj.confidence);
        words.push({
          text,
          bbox: [
            rawBbox[0] as number,
            rawBbox[1] as number,
            rawBbox[2] as number,
            rawBbox[3] as number,
          ],
          ...(confidence !== undefined ? { confidence } : {}),
        });
      }
    }
  }

  const text =
    asString(payload.text) ??
    (Array.isArray(payload.pages) && payload.pages[0] && typeof payload.pages[0] === 'object'
      ? asString((payload.pages[0] as Record<string, unknown>).text)
      : undefined) ??
    words.map((w) => w.text).join(' ');

  return {
    available: true,
    schema: DARKLINE_SCHEMAS.ocr,
    page: asNumber(payload.page) ?? pageNumber,
    text,
    words,
  };
}
