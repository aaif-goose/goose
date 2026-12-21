import crypto from 'node:crypto';
import fsp from 'node:fs/promises';
import path from 'node:path';
import {
  DocxFormatError,
  acceptDocxChanges,
  buildRedlineModel,
  rejectDocxChanges,
  type DocxReviewRefusal,
  type RedlineModel,
} from '@patbeam/craft';
import { describeDocxSave } from '../history/docxStagedChanges';
import { wordLockNamesFor, type TakeSnapshotInput } from '../history/historyEngine';
import { resolveConfinedMatterFile } from './matterFiles';
import type { DocxRedline, DocxReviewOptions, DocxReviewOutcome } from './types';

/**
 * The review of a Word file in the main process (ADR 0002, "DOCX review pane"): read its tracked
 * changes, and accept or reject them for the person. Each call works on one file inside the
 * matter folder. The file is written whole and renamed into place, and the history keeps the
 * state before and after the act.
 */

const MAX_REVIEW_BYTES = 50 * 1024 * 1024;
const MAX_REVISION_IDS = 10_000;

const OPEN_IN_WORD = 'Close the document in Word, then accept or reject again.';
const OPEN_IN_ANOTHER_APP =
  'The file is open in another app. Close it, then accept or reject again.';
const CHANGED_ON_DISK =
  'This document changed on disk. Look at the changes again, then accept or reject.';
const CANNOT_READ = 'This document cannot be read. Open it in Word to check it.';
const HISTORY_NOT_READY =
  'History is not available right now, so the document is not changed. Try again.';

/** An error whose message the attorney can read as is. */
export class DocxReviewError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'DocxReviewError';
  }
}

/** The part of the history engine that a review needs. */
export interface DocxReviewHistory {
  takeSnapshot: (input: TakeSnapshotInput) => Promise<unknown>;
  readLatestKeptFile: (relativePath: string) => Promise<Uint8Array | null>;
}

export interface ResolveDocxChangesInput {
  matterFolder: string;
  relativePath: string;
  mode: 'accept' | 'reject';
  revisionIds: readonly string[] | 'all';
  options?: DocxReviewOptions;
  history: DocxReviewHistory;
  /** The file is already changed when the version after the act cannot be kept: report it here. */
  onHistoryError?: (error: unknown) => void;
}

interface LocatedDocx {
  fileReal: string;
  relativePath: string;
  bytes: Uint8Array;
  /** Size and modified time when the bytes were read. */
  signature: string;
}

/** The model of a Word file with the counts that the review pane shows. */
export function docxRedlineOf(model: RedlineModel): DocxRedline {
  const counts = new Map<string, number>();
  for (const change of model.changes)
    counts.set(change.author, (counts.get(change.author) ?? 0) + 1);
  return { model, pendingCount: model.changes.length, authorCounts: Object.fromEntries(counts) };
}

async function readSignature(fileReal: string): Promise<string> {
  const stat = await fsp.stat(fileReal);
  return `${stat.size}:${stat.mtimeMs}`;
}

async function locateDocx(matterFolder: string, relativePath: string): Promise<LocatedDocx> {
  const confined = await resolveConfinedMatterFile(matterFolder, relativePath);
  if (confined.stat.size > MAX_REVIEW_BYTES) {
    throw new DocxReviewError('This Word document is too large to review here. Open it in Word.');
  }
  const buffer = await fsp.readFile(confined.fileReal);
  return {
    fileReal: confined.fileReal,
    relativePath: confined.relativePath,
    bytes: new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength),
    signature: `${confined.stat.size}:${confined.stat.mtimeMs}`,
  };
}

async function isOpenInWord(fileReal: string): Promise<boolean> {
  for (const lockName of wordLockNamesFor(path.basename(fileReal))) {
    try {
      await fsp.access(path.join(path.dirname(fileReal), lockName));
      return true;
    } catch {
      // No lock file of this name.
    }
  }
  return false;
}

function refusalMessage(refusals: readonly DocxReviewRefusal[]): string {
  const unsupported = refusals.find((refusal) => refusal.code === 'unsupported-change');
  return unsupported ? unsupported.message : CHANGED_ON_DISK;
}

/** The tracked changes of a Word file of the matter, as the review pane shows them. */
export async function readDocxRedline(
  matterFolder: string,
  relativePath: string
): Promise<DocxRedline> {
  const { bytes } = await locateDocx(matterFolder, relativePath);
  return docxRedlineOf(buildRedlineModel(bytes));
}

/**
 * Accepts or rejects tracked changes of a Word file for the person. It refuses while Word has
 * the file open. A reason that the author of a change attached to it goes with the change, unless
 * `removeAttachedComments` is false. Every other comment stays.
 */
export async function resolveDocxChanges(
  input: ResolveDocxChangesInput
): Promise<DocxReviewOutcome> {
  const { mode, history } = input;
  const located = await locateDocx(input.matterFolder, input.relativePath);
  if (await isOpenInWord(located.fileReal)) return { ok: false, message: OPEN_IN_WORD };

  let before: RedlineModel;
  let result: ReturnType<typeof acceptDocxChanges>;
  try {
    before = buildRedlineModel(located.bytes);
    const resolve = mode === 'accept' ? acceptDocxChanges : rejectDocxChanges;
    result = resolve(located.bytes, input.revisionIds, {
      removeAttachedComments: input.options?.removeAttachedComments ?? true,
    });
  } catch (error) {
    if (error instanceof DocxFormatError) return { ok: false, message: CANNOT_READ };
    throw error;
  }
  if (!result.ok) return { ok: false, message: refusalMessage(result.refusals) };
  if (result.resolved.length === 0) {
    return { ok: true, resolvedCount: 0, redline: docxRedlineOf(before) };
  }

  const resolved = new Set(result.resolved);
  const resolvedCount = before.changes.filter((change) =>
    change.revisionIds.some((id) => resolved.has(id))
  ).length;

  // The state before the act is kept first: an accept right after the agent staged its changes
  // must not lose the staged version.
  try {
    const previous = await history.readLatestKeptFile(located.relativePath);
    await history.takeSnapshot({
      ...(describeDocxSave(previous, located.bytes) ?? { kind: 'saved' as const }),
      files: [located.relativePath],
    });
  } catch (error) {
    input.onHistoryError?.(error);
    return { ok: false, message: HISTORY_NOT_READY };
  }

  const written = await writeDocxAtomic(located, result.docx);
  if (!written.ok) return written;

  try {
    await history.takeSnapshot({
      kind: mode === 'accept' ? 'accepted' : 'rejected',
      files: [located.relativePath],
      ...(resolvedCount > 0 ? { count: resolvedCount } : {}),
    });
  } catch (error) {
    input.onHistoryError?.(error);
  }
  return { ok: true, resolvedCount, redline: docxRedlineOf(buildRedlineModel(result.docx)) };
}

/** Writes a temporary file beside the document and renames it into place. */
async function writeDocxAtomic(
  located: LocatedDocx,
  bytes: Uint8Array
): Promise<{ ok: true } | { ok: false; message: string }> {
  const temporary = path.join(
    path.dirname(located.fileReal),
    `.patbeam-review-${crypto.randomBytes(6).toString('hex')}.tmp`
  );
  try {
    await fsp.writeFile(temporary, bytes, { flag: 'wx' });
    // The result was made from the bytes read above: a file that changed since must not be lost.
    if (await isOpenInWord(located.fileReal)) {
      await fsp.unlink(temporary).catch(() => undefined);
      return { ok: false, message: OPEN_IN_WORD };
    }
    if ((await readSignature(located.fileReal)) !== located.signature) {
      await fsp.unlink(temporary).catch(() => undefined);
      return { ok: false, message: CHANGED_ON_DISK };
    }
    await fsp.rename(temporary, located.fileReal);
    return { ok: true };
  } catch (error) {
    await fsp.unlink(temporary).catch(() => undefined);
    const code = (error as { code?: string } | null)?.code;
    if (code === 'EBUSY' || code === 'EPERM' || code === 'EACCES') {
      return { ok: false, message: OPEN_IN_ANOTHER_APP };
    }
    throw error;
  }
}

/** The page sends these values: each is checked before it reaches the review. */
export function parseDocxPath(value: unknown): string {
  if (typeof value !== 'string' || !value.trim()) {
    throw new DocxReviewError('This file is not part of the matter.');
  }
  return value;
}

export function parseRevisionIds(value: unknown): string[] | 'all' {
  if (value === 'all') return 'all';
  if (
    !Array.isArray(value) ||
    value.length === 0 ||
    value.length > MAX_REVISION_IDS ||
    value.some((id) => typeof id !== 'string' || !id)
  ) {
    throw new DocxReviewError('Choose a change to accept or reject.');
  }
  return value as string[];
}

export function parseReviewOptions(value: unknown): DocxReviewOptions {
  const remove = (value as { removeAttachedComments?: unknown } | null | undefined)
    ?.removeAttachedComments;
  return typeof remove === 'boolean' ? { removeAttachedComments: remove } : {};
}
