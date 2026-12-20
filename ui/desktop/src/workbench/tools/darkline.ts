import { execFile, type ExecFileException } from 'node:child_process';
import { constants as fsConstants } from 'node:fs';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

/**
 * Schema contracts tested against Darkline (`anomalyco/darkline`, release 1.2.0+).
 * If the installed binary returns any other schema name or version, PatBeam
 * falls back cleanly to its in-app checks rather than guessing at unknown fields.
 */
export const DARKLINE_SCHEMAS = {
  info: 'reader.info/1',
  fonts: 'reader.fonts/1',
  diff: 'reader.diff/2',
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

export type DarklineDiffChangeKind = 'insert' | 'delete' | 'change' | 'move';
export type DarklineDiffChangeTarget = 'text' | 'page' | 'graphics' | 'form' | 'annotation' | string;

export interface DarklineDiffChange {
  kind: DarklineDiffChangeKind;
  on: DarklineDiffChangeTarget;
  page: number;
  beforePage?: number;
  afterPage?: number;
  beforeText?: string;
  afterText?: string;
}

export interface DarklineDiffSummary {
  inserts: number;
  deletes: number;
  changes: number;
  moves: number;
  text: number;
  pages: number;
  graphics: number;
  forms: number;
  annotations: number;
}

export interface DarklineDiffPage {
  page: number;
  changed: boolean;
  addedWords: number;
  removedWords: number;
  movedBlocks: number;
  graphicsChanged: boolean;
  changes: DarklineDiffChange[];
  summary?: string;
}

export interface DarklineDiffData {
  available: true;
  schema: typeof DARKLINE_SCHEMAS.diff;
  identical: boolean;
  pageCountBefore: number;
  pageCountAfter: number;
  pagesCompared: number;
  pagesChanged: number;
  addedWords: number;
  removedWords: number;
  movedBlocks: number;
  graphicsChangedPages: number[];
  summary: DarklineDiffSummary;
  changes: DarklineDiffChange[];
  pages: DarklineDiffPage[];
}

export type DarklineDiffResult = DarklineDiffData | DarklineFallbackResult;

export interface DarklineOcrWord {
  text: string;
  /** Bounding box `[x0, y0, x1, y1]` in top-left page points. */
  bbox: [number, number, number, number];
  confidence?: number;
}

export interface DarklineOcrPageData {
  available: true;
  schema: typeof DARKLINE_SCHEMAS.ocr;
  page: number;
  /** Page width in PDF points, matching the coordinate space of `words[].bbox`. */
  width?: number;
  /** Page height in PDF points, matching the coordinate space of `words[].bbox`. */
  height?: number;
  /** OCR engine reported by Darkline (e.g. `vision:VNRecognizeTextRequest-r3`). */
  engine?: string;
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
  return (
    rel !== '' &&
    rel !== '..' &&
    !rel.startsWith(`..${path.sep}`) &&
    !path.isAbsolute(rel)
  );
}

export interface ConfinedDarklineTarget {
  canonicalRoot: string;
  canonicalTarget: string;
  confinedArg: string;
  size: number;
  mtimeMs: number;
}

/**
 * Resolves `matterFolder` to its real directory path and validates that
 * `targetPath` is strictly confined inside `matterFolder` both lexically and
 * after `fs.realpath` symlink resolution.
 *
 * Returns the canonical matter root, canonical target file path, safe relative
 * argv path, and file stat (`size`, `mtimeMs`) for cache keying.
 */
export async function resolveDarklineMatterTarget(
  matterFolder: string,
  targetPath: string
): Promise<ConfinedDarklineTarget> {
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

  return {
    canonicalRoot,
    canonicalTarget,
    confinedArg: safeRelative,
    size: targetStat.size,
    mtimeMs: targetStat.mtimeMs,
  };
}

const confineMatterTarget = resolveDarklineMatterTarget;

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

async function isExecutableFile(candidatePath: string): Promise<boolean> {
  try {
    const stat = await fs.stat(candidatePath);
    if (!stat.isFile()) return false;
    await fs.access(candidatePath, process.platform === 'win32' ? fsConstants.F_OK : fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * Resolves the `darkline` executable path.
 *
 * Order:
 * 1. Explicit `options.binaryPath` (used as-is without fallback so tests remain deterministic).
 * 2. Entries in `PATH` (`options.env?.PATH ?? process.env.PATH`).
 * 3. Standard user-level install paths (`~/.local/bin/darkline`, Homebrew, `/usr/local/bin/darkline`),
 *    because macOS GUI Electron apps often launch with a minimal `PATH` that omits `~/.local/bin`.
 */
export async function resolveDarklineBinary(options: DarklineOptions = {}): Promise<string> {
  const explicit = options.binaryPath?.trim();
  if (explicit) {
    return explicit;
  }

  const env = options.env ?? process.env;
  const binName = process.platform === 'win32' ? 'darkline.exe' : 'darkline';
  const pathEnv = env.PATH ?? env.Path ?? '';
  const pathDirs = pathEnv
    .split(path.delimiter)
    .map((dir) => dir.trim())
    .filter(Boolean);

  const homeDir = env.HOME || env.USERPROFILE || os.homedir();
  const standardDirs =
    process.platform === 'win32'
      ? [
          ...(homeDir ? [path.join(homeDir, '.local', 'bin')] : []),
          ...(env.LOCALAPPDATA ? [path.join(env.LOCALAPPDATA, 'Programs', 'darkline')] : []),
        ]
      : [
          ...(homeDir ? [path.join(homeDir, '.local', 'bin')] : []),
          '/opt/homebrew/bin',
          '/usr/local/bin',
        ];

  const seen = new Set<string>();
  for (const dir of [...pathDirs, ...standardDirs]) {
    if (!dir || seen.has(dir)) continue;
    seen.add(dir);
    const candidate = path.join(dir, binName);
    if (await isExecutableFile(candidate)) {
      return candidate;
    }
  }

  return binName;
}

type RawExecResult =
  | { ok: true; binaryPath: string; stdout: string; stderr: string; exitCode: number }
  | { ok: false; fallback: DarklineFallbackResult };

function extractDarklineErrorMessage(stdout: string, stderr: string, fallback: string): string {
  const trimmedStderr = stderr.trim();
  if (trimmedStderr) {
    return trimmedStderr;
  }
  const trimmedStdout = stdout.trim();
  if (trimmedStdout) {
    try {
      const parsed = JSON.parse(trimmedStdout) as Record<string, unknown>;
      if (
        parsed &&
        typeof parsed === 'object' &&
        parsed.schema === 'reader.error/1' &&
        parsed.error &&
        typeof parsed.error === 'object'
      ) {
        const errMsg = (parsed.error as Record<string, unknown>).message;
        if (typeof errMsg === 'string' && errMsg.trim()) {
          return errMsg.trim();
        }
      }
    } catch {
      // Fall back to execFile's error message below.
    }
  }
  return fallback || 'Darkline exited with a non-zero status.';
}

async function runDarklineProcess(
  args: readonly string[],
  cwd: string | undefined,
  options: DarklineOptions,
  defaultTimeoutMs: number,
  acceptedExitCodes: readonly number[] = [0]
): Promise<RawExecResult> {
  assertSafeDarklineArgv(args);

  const binary = await resolveDarklineBinary(options);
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
          resolve({ ok: true, binaryPath: binary, stdout, stderr, exitCode: 0 });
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

        // Some Darkline subcommands (notably `diff`, like Unix diff(1)) exit with
        // status 1 when differences are found and emit valid JSON on stdout.
        if (
          typeof errCode === 'number' &&
          acceptedExitCodes.includes(errCode) &&
          stdout.trim().length > 0
        ) {
          resolve({ ok: true, binaryPath: binary, stdout, stderr, exitCode: errCode });
          return;
        }

        const detail = extractDarklineErrorMessage(stdout, stderr, error.message);
        resolve({
          ok: false,
          fallback: {
            available: false,
            fallbackReason: 'command-failed',
            message: detail,
          },
        });
      }
    );
  });
}

type JsonCommandResult =
  | { ok: true; payload: Record<string, unknown> }
  | { ok: false; fallback: DarklineFallbackResult };

function parseJsonPayload(stdout: string, jsonLines: boolean): { ok: true; value: unknown } | { ok: false } {
  const trimmed = stdout.trim();
  if (!trimmed) {
    return { ok: false };
  }
  try {
    return { ok: true, value: JSON.parse(trimmed) };
  } catch {
    if (!jsonLines) {
      return { ok: false };
    }
    const firstLine = trimmed.split(/\r?\n/).find((line) => line.trim().length > 0);
    if (!firstLine) {
      return { ok: false };
    }
    try {
      return { ok: true, value: JSON.parse(firstLine) };
    } catch {
      return { ok: false };
    }
  }
}

async function runDarklineJsonCommand(
  args: readonly string[],
  expectedSchema: DarklineSchemaName,
  canonicalRoot: string,
  options: DarklineOptions,
  config: {
    defaultTimeoutMs?: number;
    acceptedExitCodes?: readonly number[];
    jsonLines?: boolean;
  } = {}
): Promise<JsonCommandResult> {
  const execResult = await runDarklineProcess(
    args,
    canonicalRoot,
    options,
    config.defaultTimeoutMs ?? DEFAULT_DARKLINE_TIMEOUT_MS,
    config.acceptedExitCodes ?? [0]
  );
  if (!execResult.ok) {
    return execResult;
  }

  const parsedResult = parseJsonPayload(execResult.stdout, Boolean(config.jsonLines));
  if (!parsedResult.ok) {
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

  const parsed = parsedResult.value;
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

function countWords(text: string | undefined): number {
  if (!text) return 0;
  const trimmed = text.trim();
  if (!trimmed) return 0;
  return trimmed.split(/\s+/).length;
}

function quadToBbox(rawQuad: unknown): [number, number, number, number] | undefined {
  if (!Array.isArray(rawQuad) || rawQuad.length < 4) {
    return undefined;
  }
  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;

  for (const pt of rawQuad) {
    if (
      !Array.isArray(pt) ||
      pt.length < 2 ||
      typeof pt[0] !== 'number' ||
      !Number.isFinite(pt[0]) ||
      typeof pt[1] !== 'number' ||
      !Number.isFinite(pt[1])
    ) {
      return undefined;
    }
    if (pt[0] < minX) minX = pt[0];
    if (pt[0] > maxX) maxX = pt[0];
    if (pt[1] < minY) minY = pt[1];
    if (pt[1] > maxY) maxY = pt[1];
  }

  if (!Number.isFinite(minX) || !Number.isFinite(minY) || !Number.isFinite(maxX) || !Number.isFinite(maxY)) {
    return undefined;
  }
  return [minX, minY, maxX, maxY];
}

function parseWordBbox(wordObj: Record<string, unknown>): [number, number, number, number] | undefined {
  const fromQuad = quadToBbox(wordObj.quad);
  if (fromQuad) {
    return fromQuad;
  }
  const rawBbox = wordObj.bbox;
  if (
    Array.isArray(rawBbox) &&
    rawBbox.length === 4 &&
    rawBbox.every((n) => typeof n === 'number' && Number.isFinite(n))
  ) {
    return [
      rawBbox[0] as number,
      rawBbox[1] as number,
      rawBbox[2] as number,
      rawBbox[3] as number,
    ];
  }
  return undefined;
}

/**
 * Discovers `darkline` on `PATH` / standard user install dirs (or at `options.binaryPath`)
 * and reads its version. Returns `{ available: false, fallbackReason: 'not-installed' }`
 * when absent and never throws an unhandled error on missing binaries.
 */
export async function detectDarkline(
  options: DarklineOptions = {}
): Promise<DarklineDetectionResult> {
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
    binaryPath: result.binaryPath,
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
    ['info', '--json', confinedArg],
    DARKLINE_SCHEMAS.info,
    canonicalRoot,
    options
  );
  if (!infoResult.ok) {
    return infoResult.fallback;
  }

  const fontsResult = await runDarklineJsonCommand(
    ['fonts', '--json', confinedArg],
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

  const unembeddedFonts = Array.from(
    new Set(fonts.filter((font) => !font.embedded).map((font) => font.name))
  );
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

function normalizeDiffChangeKind(raw: unknown): DarklineDiffChangeKind {
  switch (raw) {
    case 'insert':
    case 'delete':
    case 'change':
    case 'move':
      return raw;
    default:
      return 'change';
  }
}

function parseDiffPayload(payload: Record<string, unknown>): DarklineDiffData {
  const rawSummary =
    payload.summary && typeof payload.summary === 'object'
      ? (payload.summary as Record<string, unknown>)
      : {};

  const changes: DarklineDiffChange[] = [];
  if (Array.isArray(payload.changes)) {
    for (const rawChange of payload.changes) {
      if (!rawChange || typeof rawChange !== 'object') continue;
      const obj = rawChange as Record<string, unknown>;
      const sideA = obj.a && typeof obj.a === 'object' ? (obj.a as Record<string, unknown>) : undefined;
      const sideB = obj.b && typeof obj.b === 'object' ? (obj.b as Record<string, unknown>) : undefined;
      const beforePage = sideA ? asNumber(sideA.page) : undefined;
      const afterPage = sideB ? asNumber(sideB.page) : undefined;
      const page = asNumber(obj.page) ?? afterPage ?? beforePage ?? 1;
      const beforeText = sideA ? asString(sideA.text) : undefined;
      const afterText = sideB ? asString(sideB.text) : undefined;

      changes.push({
        kind: normalizeDiffChangeKind(obj.kind),
        on: asString(obj.on) ?? 'text',
        page,
        ...(beforePage !== undefined ? { beforePage } : {}),
        ...(afterPage !== undefined ? { afterPage } : {}),
        ...(beforeText !== undefined ? { beforeText } : {}),
        ...(afterText !== undefined ? { afterText } : {}),
      });
    }
  }

  const pageCountBefore =
    asNumber(payload.page_count_a) ??
    (Array.isArray(payload.pages) ? payload.pages.length : 0);
  const pageCountAfter =
    asNumber(payload.page_count_b) ??
    (Array.isArray(payload.pages) ? payload.pages.length : 0);
  const pagesCompared = Math.max(
    asNumber(payload.pages_compared) ?? 0,
    pageCountBefore,
    pageCountAfter,
    Array.isArray(payload.pages) ? payload.pages.length : 0
  );

  // Build per-page rollups from `changes[]` aligned with `pagesCompared`.
  const pageMap = new Map<number, DarklineDiffPage>();
  for (let p = 1; p <= pagesCompared; p += 1) {
    pageMap.set(p, {
      page: p,
      changed: false,
      addedWords: 0,
      removedWords: 0,
      movedBlocks: 0,
      graphicsChanged: false,
      changes: [],
    });
  }

  for (const change of changes) {
    let entry = pageMap.get(change.page);
    if (!entry) {
      entry = {
        page: change.page,
        changed: false,
        addedWords: 0,
        removedWords: 0,
        movedBlocks: 0,
        graphicsChanged: false,
        changes: [],
      };
      pageMap.set(change.page, entry);
    }
    entry.changed = true;
    entry.changes.push(change);
    if (change.on === 'graphics') {
      entry.graphicsChanged = true;
    }
    if (change.kind === 'move') {
      entry.movedBlocks += 1;
    } else if (change.on === 'text') {
      if (change.kind === 'insert') {
        entry.addedWords += countWords(change.afterText);
      } else if (change.kind === 'delete') {
        entry.removedWords += countWords(change.beforeText);
      } else {
        entry.removedWords += countWords(change.beforeText);
        entry.addedWords += countWords(change.afterText);
      }
    }
  }

  const pages = [...pageMap.values()].sort((a, b) => a.page - b.page);
  for (const page of pages) {
    if (!page.changed) continue;
    const parts: string[] = [];
    if (page.addedWords > 0) parts.push(`+${page.addedWords}w`);
    if (page.removedWords > 0) parts.push(`-${page.removedWords}w`);
    if (page.movedBlocks > 0) parts.push(`${page.movedBlocks} moved`);
    if (page.graphicsChanged) parts.push('graphics changed');
    if (parts.length > 0) {
      page.summary = parts.join(', ');
    }
  }

  const summary: DarklineDiffSummary = {
    inserts: asNumber(rawSummary.inserts) ?? changes.filter((c) => c.kind === 'insert').length,
    deletes: asNumber(rawSummary.deletes) ?? changes.filter((c) => c.kind === 'delete').length,
    changes: asNumber(rawSummary.changes) ?? changes.filter((c) => c.kind === 'change').length,
    moves: asNumber(rawSummary.moves) ?? changes.filter((c) => c.kind === 'move').length,
    text: asNumber(rawSummary.text) ?? changes.filter((c) => c.on === 'text').length,
    pages: asNumber(rawSummary.pages) ?? changes.filter((c) => c.on === 'page').length,
    graphics: asNumber(rawSummary.graphics) ?? changes.filter((c) => c.on === 'graphics').length,
    forms: asNumber(rawSummary.forms) ?? changes.filter((c) => c.on === 'form').length,
    annotations: asNumber(rawSummary.annotations) ?? changes.filter((c) => c.on === 'annotation').length,
  };

  const addedWords = pages.reduce((sum, page) => sum + page.addedWords, 0);
  const removedWords = pages.reduce((sum, page) => sum + page.removedWords, 0);
  const movedBlocks = summary.moves;
  const graphicsChangedPages = pages.filter((p) => p.graphicsChanged).map((p) => p.page);
  const pagesChanged = pages.filter((p) => p.changed).length;
  const identical = asBoolean(payload.identical) ?? changes.length === 0;

  return {
    available: true,
    schema: DARKLINE_SCHEMAS.diff,
    identical,
    pageCountBefore,
    pageCountAfter,
    pagesCompared,
    pagesChanged,
    addedWords,
    removedWords,
    movedBlocks,
    graphicsChangedPages,
    summary,
    changes,
    pages,
  };
}

/**
 * Job 2 (ADR 0002 Ticket 8): Compare two PDFs inside `matterFolder` using
 * `darkline diff --json` (`reader.diff/2`) for the History PDF compare enhancement.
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
    ['diff', '--json', before.confinedArg, after.confinedArg],
    DARKLINE_SCHEMAS.diff,
    before.canonicalRoot,
    options,
    { acceptedExitCodes: [0, 1] }
  );
  if (!diffResult.ok) {
    return diffResult.fallback;
  }

  return parseDiffPayload(diffResult.payload);
}

/**
 * Job 2b (ADR 0002 Ticket 8): Compare historical PDF bytes (read from PatBeam's hidden bare
 * history store) against the live PDF inside `matterFolder` using `darkline diff --json`
 * (`reader.diff/2`).
 *
 * Security & cleanliness invariants:
 * - Confines `relativePdfPath` inside `matterFolder` BEFORE creating any temp directory or
 *   spawning `darkline` (rejects path traversal, absolute paths, and escaping symlinks).
 * - Writes `beforePdfBytes` ONLY to an isolated `os.tmpdir()` directory — NEVER inside the
 *   attorney's matter folder — and always removes the temp directory in `finally`.
 * - Never passes `--allow-any-path` or `highlight`.
 */
export async function diffPdfBytesWithCurrentDarkline(
  matterFolder: string,
  relativePdfPath: string,
  beforePdfBytes: Uint8Array,
  options: DarklineOptions = {}
): Promise<DarklineDiffResult> {
  const target = await resolveDarklineMatterTarget(matterFolder, relativePdfPath);

  if (!ArrayBuffer.isView(beforePdfBytes) || beforePdfBytes.byteLength === 0) {
    return {
      available: false,
      fallbackReason: 'command-failed',
      expectedSchema: DARKLINE_SCHEMAS.diff,
      message: 'Historical PDF content is empty.',
    };
  }

  const normalizedBeforeBytes = new Uint8Array(
    beforePdfBytes.buffer,
    beforePdfBytes.byteOffset,
    beforePdfBytes.byteLength
  );

  const tmpDir = await fs.mkdtemp(path.join(os.tmpdir(), 'patbeam-darkline-diff-'));
  try {
    const beforeTmpPath = path.join(tmpDir, 'before.pdf');
    await fs.writeFile(beforeTmpPath, normalizedBeforeBytes);

    const diffResult = await runDarklineJsonCommand(
      ['diff', '--json', beforeTmpPath, target.canonicalTarget],
      DARKLINE_SCHEMAS.diff,
      target.canonicalRoot,
      options,
      { acceptedExitCodes: [0, 1] }
    );
    if (!diffResult.ok) {
      return diffResult.fallback;
    }

    return parseDiffPayload(diffResult.payload);
  } finally {
    await fs.rm(tmpDir, { recursive: true, force: true }).catch(() => undefined);
  }
}

/**
 * Job 3 (ADR 0002 Ticket 8): Optional local OCR for a single scanned PDF page
 * using `darkline ocr --json --pages <N>` (`reader.ocr/1`).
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
    ['ocr', '--json', '--pages', String(pageNumber), confinedArg],
    DARKLINE_SCHEMAS.ocr,
    canonicalRoot,
    options,
    { defaultTimeoutMs: DEFAULT_DARKLINE_OCR_TIMEOUT_MS, jsonLines: true }
  );
  if (!ocrResult.ok) {
    return ocrResult.fallback;
  }

  const payload = ocrResult.payload;
  const words: DarklineOcrWord[] = [];

  const appendWords = (rawList: unknown[]) => {
    for (const rawWord of rawList) {
      if (!rawWord || typeof rawWord !== 'object') continue;
      const wordObj = rawWord as Record<string, unknown>;
      const text = asString(wordObj.text);
      const bbox = parseWordBbox(wordObj);
      if (text !== undefined && bbox) {
        const confidence = asNumber(wordObj.confidence);
        words.push({
          text,
          bbox,
          ...(confidence !== undefined ? { confidence } : {}),
        });
      }
    }
  };

  // Real darkline 1.2.0 `reader.ocr/1` nests word quads under `lines[].words[]`.
  if (Array.isArray(payload.lines)) {
    for (const rawLine of payload.lines) {
      if (rawLine && typeof rawLine === 'object') {
        const lineWords = (rawLine as Record<string, unknown>).words;
        if (Array.isArray(lineWords)) {
          appendWords(lineWords);
        }
      }
    }
  }

  // Fallback compatibility for flat `words[]` or `pages[0].words[]` shapes.
  if (words.length === 0) {
    if (Array.isArray(payload.words)) {
      appendWords(payload.words);
    } else if (
      Array.isArray(payload.pages) &&
      payload.pages[0] &&
      typeof payload.pages[0] === 'object' &&
      Array.isArray((payload.pages[0] as Record<string, unknown>).words)
    ) {
      appendWords((payload.pages[0] as Record<string, unknown>).words as unknown[]);
    }
  }

  const width = asNumber(payload.width);
  const height = asNumber(payload.height);
  const engine = asString(payload.engine);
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
    ...(width !== undefined ? { width } : {}),
    ...(height !== undefined ? { height } : {}),
    ...(engine !== undefined && engine.length > 0 ? { engine } : {}),
    text,
    words,
  };
}
