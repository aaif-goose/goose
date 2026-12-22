import { randomBytes } from 'node:crypto';
import { lstat, readdir, readFile, realpath, rename, unlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import {
  isWordLockFile,
  proposeDocxChanges,
  readDocxParagraphs,
  type DocxChangeRefusal,
  type DocxComment,
  type DocxTrackedChange,
  type ProposedParagraphChange,
  type StagedDocxChange,
  type UnsupportedReason,
} from '@patbeam/craft';
import {
  resolveConfinedExistingFile,
  type ConfinedExistingFileResult,
} from './passage-links.js';

export const WORD_LOCK_ERROR_MESSAGE =
  'The document is open in Word. Close it in Word before staging changes.';

export type DocxStageErrorCode =
  | 'invalid-extension'
  | 'word-lock-file'
  | 'not-a-file'
  | 'locked-in-word';

export class DocxStageError extends Error {
  readonly code: DocxStageErrorCode;

  constructor(code: DocxStageErrorCode, message: string) {
    super(message);
    this.name = 'DocxStageError';
    this.code = code;
  }
}

export interface DocxParagraphSummary {
  readonly index: number;
  readonly paraId: string;
  readonly baseTextHash: string;
  readonly text: string;
  readonly trackedChanges?: DocxTrackedChange[];
  readonly comments?: DocxComment[];
  readonly unsupportedReason?: UnsupportedReason;
}

export interface SummarizedDocxParagraphs {
  readonly paragraphs: DocxParagraphSummary[];
  readonly totalParagraphs: number;
  readonly truncated: boolean;
}

export interface ProposeDocxChangesInMatterInput {
  readonly root: string;
  readonly file: string;
  readonly author: string;
  readonly changes: readonly ProposedParagraphChange[];
  readonly nowIso?: string;
}

export type ProposeDocxChangesInMatterResult =
  | {
      readonly ok: true;
      readonly file: string;
      readonly file_path: string;
      readonly author: string;
      readonly staged_count: number;
      readonly staged: StagedDocxChange[];
      readonly note: string;
    }
  | {
      readonly ok: false;
      readonly error: string;
      readonly file: string;
      readonly refusals: DocxChangeRefusal[];
    };

/**
 * Returns the Microsoft Word owner/lock filenames that Word may create alongside `filename`:
 * - `~$<name>` (macOS / short stems)
 * - `~$<name.slice(1)>` (7-char stems on Windows Word)
 * - `~$<name.slice(2)>` (>= 8-char stems on Windows Word)
 */
export function wordLockCandidates(filename: string): string[] {
  const base = path.basename(filename);
  const ext = path.extname(base);
  const stem = base.slice(0, base.length - ext.length);
  const candidates = new Set<string>();
  candidates.add(`~$${base}`);
  if (stem.length >= 2) {
    candidates.add(`~$${stem.slice(1)}${ext}`);
  }
  if (stem.length >= 3) {
    candidates.add(`~$${stem.slice(2)}${ext}`);
  }
  return [...candidates];
}

/**
 * Checks whether a Microsoft Word owner/lock file exists beside `filePath`.
 * Returns the matching lock filename if found, or `null` otherwise.
 */
export async function findWordLockFile(filePath: string): Promise<string | null> {
  const dir = path.dirname(filePath);
  const candidates = wordLockCandidates(path.basename(filePath));
  const lowered = new Set(candidates.map((name) => name.toLowerCase()));

  try {
    const entries = await readdir(dir);
    for (const entry of entries) {
      if (lowered.has(entry.toLowerCase())) {
        return entry;
      }
    }
    return null;
  } catch {
    for (const candidate of candidates) {
      try {
        await lstat(path.join(dir, candidate));
        return candidate;
      } catch {
        // Ignore ENOENT and continue checking remaining lock patterns.
      }
    }
    return null;
  }
}

/**
 * Atomically replaces `targetPath` by writing to a unique sibling temp file with
 * exclusive creation (`flag: 'wx'`) and renaming into place, unlinking the temp file on error.
 */
export async function writeFileAtomically(
  targetPath: string,
  data: Uint8Array,
  mode?: number
): Promise<void> {
  const dir = path.dirname(targetPath);
  const tempName = `.patbeam-stage-${process.pid}-${randomBytes(8).toString('hex')}.tmp`;
  const tempPath = path.join(dir, tempName);

  try {
    await writeFile(tempPath, data, mode !== undefined ? { flag: 'wx', mode } : { flag: 'wx' });
    await rename(tempPath, targetPath);
  } catch (err) {
    await unlink(tempPath).catch(() => {});
    throw err;
  }
}

/**
 * Reads structured paragraphs (with `paraId` and `baseTextHash`) from `.docx` bytes
 * for use with `propose_docx_changes`. Never truncates individual paragraph text so
 * every returned `baseTextHash` matches its `text`.
 */
export function summarizeDocxParagraphs(
  bytes: Uint8Array,
  maxChars?: number
): SummarizedDocxParagraphs {
  const all = readDocxParagraphs(bytes);
  const paragraphs: DocxParagraphSummary[] = [];
  let chars = 0;
  let truncated = false;

  for (const para of all) {
    if (maxChars !== undefined && paragraphs.length > 0 && chars + para.baseText.length > maxChars) {
      truncated = true;
      break;
    }
    paragraphs.push({
      index: para.index,
      paraId: para.paraId,
      baseTextHash: para.baseTextHash,
      text: para.baseText,
      ...(para.trackedChanges.length > 0 ? { trackedChanges: para.trackedChanges } : {}),
      ...(para.comments.length > 0 ? { comments: para.comments } : {}),
      ...(para.unsupportedReason ? { unsupportedReason: para.unsupportedReason } : {}),
    });
    chars += para.baseText.length;
  }

  return {
    paragraphs,
    totalParagraphs: all.length,
    truncated,
  };
}

export async function resolveConfinedDocxFile(
  rootDir: string,
  fileInput: string
): Promise<ConfinedExistingFileResult> {
  try {
    return await resolveConfinedExistingFile(rootDir, fileInput);
  } catch (originalError) {
    const trimmed = typeof fileInput === 'string' ? fileInput.trim() : '';
    if (!trimmed || trimmed.includes('\0') || !path.isAbsolute(trimmed)) {
      throw originalError;
    }
    // Handle OS-level symlinked root prefixes (e.g. macOS /var -> /private/var) when an
    // absolute path inside the same matter directory uses the canonical realpath prefix.
    try {
      const [rootReal, targetReal] = await Promise.all([
        realpath(path.resolve(rootDir)),
        realpath(path.resolve(trimmed)),
      ]);
      return await resolveConfinedExistingFile(rootReal, targetReal);
    } catch {
      throw originalError;
    }
  }
}

/**
 * Stages native Word tracked changes in an existing `.docx` confined to `input.root`.
 * Refuses path traversal, non-`.docx` files, Word-locked files, and stale/invalid edits
 * without modifying the target file on disk.
 */
export async function proposeDocxChangesInMatter(
  input: ProposeDocxChangesInMatterInput
): Promise<ProposeDocxChangesInMatterResult> {
  const confined = await resolveConfinedDocxFile(input.root, input.file);

  if (isWordLockFile(confined.relativePath)) {
    throw new DocxStageError(
      'word-lock-file',
      `Refused to stage changes into Word lock file: ${confined.relativePath}`
    );
  }

  if (
    !confined.relativePath.toLowerCase().endsWith('.docx') ||
    !confined.realPath.toLowerCase().endsWith('.docx')
  ) {
    throw new DocxStageError(
      'invalid-extension',
      `Expected a .docx file, got: ${confined.relativePath}`
    );
  }

  const st = await lstat(confined.realPath);
  if (!st.isFile()) {
    throw new DocxStageError(
      'not-a-file',
      `Target path is not a regular file: ${confined.relativePath}`
    );
  }

  const lockAtReal = await findWordLockFile(confined.realPath);
  if (lockAtReal) {
    throw new DocxStageError('locked-in-word', WORD_LOCK_ERROR_MESSAGE);
  }
  if (confined.absolutePath !== confined.realPath) {
    const lockAtAlias = await findWordLockFile(confined.absolutePath);
    if (lockAtAlias) {
      throw new DocxStageError('locked-in-word', WORD_LOCK_ERROR_MESSAGE);
    }
  }

  const raw = await readFile(confined.realPath);
  const bytes = new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength);

  const result = proposeDocxChanges(bytes, input.changes, input.author, input.nowIso);
  if (!result.ok) {
    return {
      ok: false,
      error: 'Changes refused',
      file: confined.relativePath,
      refusals: result.refusals,
    };
  }

  await writeFileAtomically(confined.realPath, result.docx, st.mode & 0o777);

  const count = result.staged.length;
  return {
    ok: true,
    file: confined.relativePath,
    file_path: confined.realPath,
    author: input.author,
    staged_count: count,
    staged: result.staged,
    note: `Staged ${count} tracked ${count === 1 ? 'change' : 'changes'} by ${input.author} in ${confined.relativePath}. Review and accept or reject each change in PatBeam or Microsoft Word.`,
  };
}
