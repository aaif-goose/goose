export const MAX_HISTORY_FILE_SIZE_BYTES = 200 * 1024 * 1024;

export const TRACKED_HISTORY_EXTENSIONS = [
  '.docx',
  '.pdf',
  '.md',
  '.markdown',
  '.txt',
  '.html',
  '.png',
  '.jpg',
  '.jpeg',
  '.webp',
  '.svg',
  '.gif',
] as const;

export type TrackedHistoryExtension = (typeof TRACKED_HISTORY_EXTENSIONS)[number];

const TRACKED_EXTENSION_SET = new Set<string>(TRACKED_HISTORY_EXTENSIONS);

const IGNORED_DIRECTORIES = new Set<string>(['.patbeam', '.git']);

const IGNORED_BASENAMES = new Set<string>(['.ds_store', 'thumbs.db', 'desktop.ini']);

const IGNORED_TEMP_EXTENSIONS = ['.tmp', '.temp', '.swp', '.swo'] as const;

export type HistoryTrackRejectionReason = 'too-large' | 'ignored' | 'unsupported-extension';

export type HistoryTrackDecision =
  | {
      track: true;
      normalizedPath: string;
      extension: TrackedHistoryExtension;
    }
  | {
      track: false;
      reason: HistoryTrackRejectionReason;
    };

function splitRelativeSegments(relativePath: string): string[] | null {
  if (typeof relativePath !== 'string') {
    return null;
  }

  const trimmed = relativePath.trim();
  if (!trimmed || trimmed.includes('\0')) {
    return null;
  }

  const slashNormalized = trimmed.replace(/\\/g, '/');
  if (slashNormalized.startsWith('/') || /^[a-zA-Z]:/.test(slashNormalized)) {
    return null;
  }

  const segments: string[] = [];
  for (const segment of slashNormalized.split('/')) {
    if (!segment || segment === '.') {
      continue;
    }
    if (segment === '..') {
      return null;
    }
    segments.push(segment);
  }

  return segments.length > 0 ? segments : null;
}

/**
 * Returns true if the relative path is a Microsoft Word owner/lock file (`~$*`).
 */
export function isWordLockFile(relativePath: string): boolean {
  const segments = splitRelativeSegments(relativePath);
  if (!segments) {
    return false;
  }
  const basename = segments[segments.length - 1];
  return basename.startsWith('~$');
}

/**
 * Determines whether a file in a matter folder should be tracked in hidden history.
 *
 * Policy (ADR 0002, Ticket 3):
 * - Ignores `.patbeam/**`, `.git/**`, Word lock files (`~$*`), OS metadata (`.DS_Store`,
 *   `Thumbs.db`, `desktop.ini`, `._*`), LibreOffice locks (`.~lock.*`), temp files (`*.tmp`),
 *   and unsafe/non-relative paths.
 * - Tracks `.docx`, `.pdf`, `.md`, `.markdown`, `.txt`, `.html`, `.png`, `.jpg`, `.jpeg`,
 *   `.webp`, `.svg`, `.gif` strictly under 200 MB (`200 * 1024 * 1024` bytes).
 * - Files of 200 MB or more return `{ track: false, reason: 'too-large' }` so the UI can
 *   report them cleanly as "not kept" without ever blocking saves.
 */
export function shouldTrackInHistory(
  relativePath: string,
  sizeBytes: number
): HistoryTrackDecision {
  if (typeof sizeBytes !== 'number' || !Number.isFinite(sizeBytes) || sizeBytes < 0) {
    throw new RangeError(`Expected a non-negative finite byte size, got: ${sizeBytes}`);
  }

  const segments = splitRelativeSegments(relativePath);
  if (!segments) {
    return { track: false, reason: 'ignored' };
  }

  for (const segment of segments) {
    if (IGNORED_DIRECTORIES.has(segment.toLowerCase())) {
      return { track: false, reason: 'ignored' };
    }
  }

  const basename = segments[segments.length - 1];
  const lowerBase = basename.toLowerCase();

  if (
    basename.startsWith('~$') ||
    basename.startsWith('._') ||
    basename.startsWith('.~lock.') ||
    IGNORED_BASENAMES.has(lowerBase) ||
    IGNORED_TEMP_EXTENSIONS.some((suffix) => lowerBase.endsWith(suffix))
  ) {
    return { track: false, reason: 'ignored' };
  }

  const lastDot = lowerBase.lastIndexOf('.');
  if (lastDot <= 0) {
    return { track: false, reason: 'unsupported-extension' };
  }

  const extension = lowerBase.slice(lastDot);
  if (!TRACKED_EXTENSION_SET.has(extension)) {
    return { track: false, reason: 'unsupported-extension' };
  }

  if (sizeBytes >= MAX_HISTORY_FILE_SIZE_BYTES) {
    return { track: false, reason: 'too-large' };
  }

  return {
    track: true,
    normalizedPath: segments.join('/'),
    extension: extension as TrackedHistoryExtension,
  };
}
