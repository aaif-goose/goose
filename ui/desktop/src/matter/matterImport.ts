import fs from 'node:fs/promises';
import { constants as fsConstants } from 'node:fs';
import path from 'node:path';
import { MatterStore, PATBEAM_DIR_NAME } from './matterStore';
import type {
  ImportedMatterFile,
  MatterImportResult,
  MatterImportSkipReason,
  SkippedMatterImport,
} from './types';

/** The most files one import takes. More than this is almost always a wrong selection. */
export const MAX_IMPORT_FILES = 500;

/** The most numbered names (`D1 (2).pdf` … `D1 (999).pdf`) that the importer tries for one file. */
const MAX_NAME_ATTEMPTS = 999;

export interface ImportFilesIntoMatterOptions {
  /** When set, each added file also gets a pointer from this job. The file is never moved. */
  jobId?: string;
}

function toPosix(relativePath: string): string {
  return relativePath.split(path.sep).join('/');
}

function errorCode(error: unknown): string | undefined {
  return typeof error === 'object' && error !== null && 'code' in error
    ? String((error as { code?: unknown }).code)
    : undefined;
}

/** The path of `candidateReal` relative to `rootReal`, or `null` when it is not strictly inside. */
function relativeInside(rootReal: string, candidateReal: string): string | null {
  const rel = path.relative(rootReal, candidateReal);
  if (!rel || rel.startsWith('..') || path.isAbsolute(rel)) {
    return null;
  }
  return toPosix(rel);
}

function isInsidePatbeam(relativePosixPath: string): boolean {
  return relativePosixPath.split('/')[0].toLowerCase() === PATBEAM_DIR_NAME;
}

/** Hidden files and Office lock files (`~$Draft.docx`) never show in the matter, so we never copy them. */
function isHiddenName(name: string): boolean {
  return name.startsWith('.') || name.startsWith('~$');
}

/** `D1.pdf` → `D1 (2).pdf`; `notes` → `notes (2)`. The extension stays at the end. */
export function numberedFileName(fileName: string, attempt: number): string {
  if (attempt <= 1) {
    return fileName;
  }
  const ext = path.extname(fileName);
  const stem = ext ? fileName.slice(0, -ext.length) : fileName;
  return `${stem} (${attempt})${ext}`;
}

async function pathExists(candidate: string): Promise<boolean> {
  try {
    // lstat: a dangling symlink also counts as taken, so we never write through one.
    await fs.lstat(candidate);
    return true;
  } catch (error) {
    if (errorCode(error) === 'ENOENT') {
      return false;
    }
    throw error;
  }
}

/**
 * Copies `sourceReal` to the top of the matter folder with a free name.
 * It never overwrites a file: a taken name becomes `name (2).ext`, `name (3).ext`, and so on.
 * `COPYFILE_EXCL` also stops a race with a file that another program writes at the same time.
 */
async function copyWithFreeName(
  rootReal: string,
  sourceReal: string,
  fileName: string
): Promise<string> {
  for (let attempt = 1; attempt <= MAX_NAME_ATTEMPTS; attempt += 1) {
    const candidateName = numberedFileName(fileName, attempt);
    const destination = path.join(rootReal, candidateName);
    // A file name never holds a separator, but we check the write target all the same.
    if (path.dirname(destination) !== rootReal || relativeInside(rootReal, destination) === null) {
      throw new Error(`Refused to write outside the matter folder: ${candidateName}`);
    }
    if (await pathExists(destination)) {
      continue;
    }
    try {
      await fs.copyFile(sourceReal, destination, fsConstants.COPYFILE_EXCL);
      return candidateName;
    } catch (error) {
      if (errorCode(error) === 'EEXIST') {
        continue;
      }
      throw error;
    }
  }
  throw new Error(`No free name for ${fileName} in the matter folder`);
}

function skip(
  skipped: SkippedMatterImport[],
  sourcePath: unknown,
  reason: MatterImportSkipReason,
  detail?: string
): void {
  skipped.push({
    sourcePath: typeof sourcePath === 'string' ? sourcePath : String(sourcePath),
    reason,
    ...(detail ? { detail } : {}),
  });
}

/**
 * Adds files from the computer to a matter folder (main process only).
 *
 * - Writes go only to the top of `matterFolder` (checked with `realpath`), never into `.patbeam/`.
 * - It never overwrites a file of the attorney: `D1.pdf` that exists makes `D1 (2).pdf`.
 * - A file that is already inside the matter is not copied. Its path is returned as it is.
 * - Folders, hidden files, files inside `.patbeam/` and paths that do not exist are skipped.
 * - With `jobId`, each added file gets a pointer from that job (`MatterStore.addJobDocument`).
 */
export async function importFilesIntoMatter(
  matterFolder: string,
  sourcePaths: readonly string[],
  options: ImportFilesIntoMatterOptions = {}
): Promise<MatterImportResult> {
  if (typeof matterFolder !== 'string' || !matterFolder.trim()) {
    throw new Error('Matter folder path is required');
  }
  const rootReal = await fs.realpath(path.resolve(matterFolder));
  const rootStat = await fs.stat(rootReal);
  if (!rootStat.isDirectory()) {
    throw new Error(`The matter folder is not a folder: ${matterFolder}`);
  }

  const added: ImportedMatterFile[] = [];
  const skipped: SkippedMatterImport[] = [];
  const seenSources = new Set<string>();
  const list = Array.isArray(sourcePaths) ? sourcePaths : [];

  for (const [index, sourcePath] of list.entries()) {
    if (index >= MAX_IMPORT_FILES) {
      skip(skipped, sourcePath, 'too-many');
      continue;
    }
    if (typeof sourcePath !== 'string' || !sourcePath.trim() || !path.isAbsolute(sourcePath)) {
      skip(skipped, sourcePath, 'invalid-path');
      continue;
    }

    let sourceReal: string;
    try {
      sourceReal = await fs.realpath(path.resolve(sourcePath));
    } catch {
      skip(skipped, sourcePath, 'not-found');
      continue;
    }

    if (seenSources.has(sourceReal)) {
      skip(skipped, sourcePath, 'duplicate');
      continue;
    }
    seenSources.add(sourceReal);

    let stat;
    try {
      stat = await fs.stat(sourceReal);
    } catch {
      skip(skipped, sourcePath, 'not-found');
      continue;
    }
    if (stat.isDirectory()) {
      skip(skipped, sourcePath, 'directory');
      continue;
    }
    if (!stat.isFile()) {
      skip(skipped, sourcePath, 'not-a-file');
      continue;
    }

    const insideRel = relativeInside(rootReal, sourceReal);
    if (insideRel !== null) {
      if (isInsidePatbeam(insideRel)) {
        skip(skipped, sourcePath, 'inside-patbeam');
        continue;
      }
      if (insideRel.split('/').some(isHiddenName)) {
        skip(skipped, sourcePath, 'hidden-file');
        continue;
      }
      added.push({ path: insideRel, name: path.basename(sourceReal), copied: false });
      continue;
    }

    // The name the attorney sees in Finder or Explorer (not the target of a symlink).
    const fileName = path.basename(path.resolve(sourcePath));
    if (!fileName || isHiddenName(fileName)) {
      skip(skipped, sourcePath, 'hidden-file');
      continue;
    }

    try {
      const writtenName = await copyWithFreeName(rootReal, sourceReal, fileName);
      added.push({ path: writtenName, name: writtenName, copied: true });
    } catch (error) {
      skip(
        skipped,
        sourcePath,
        'copy-failed',
        error instanceof Error ? error.message : String(error)
      );
    }
  }

  const result: MatterImportResult = { added, skipped };

  if (options.jobId && added.length > 0) {
    const store = new MatterStore(rootReal);
    try {
      for (const file of added) {
        await store.addJobDocument(options.jobId, file.path);
      }
    } catch (error) {
      result.jobLinkError = error instanceof Error ? error.message : String(error);
    } finally {
      store.dispose();
    }
  }

  return result;
}
