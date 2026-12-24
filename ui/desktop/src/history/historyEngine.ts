import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import * as git from 'isomorphic-git';
import {
  formatHistoryCommitMessage,
  isSafeRelativePath,
  isUlid,
  normalizeRelativePath,
  parseHistoryCommitMessage,
  shouldTrackInHistory,
  type HistorySnapshotKind,
} from '@patbeam/craft';
import type {
  HistoryNotKeptFile,
  HistoryRestoreResult,
  HistorySnapshotResult,
  HistoryStats,
  HistoryVersion,
} from './historyTypes';

/**
 * The hidden file history of one matter (ADR 0002, "The hidden-Git file history").
 *
 * The store is a bare object store at `<userData>/history/<matterId>.git`. The matter folder is
 * its working tree in meaning only: isomorphic-git never gets the matter folder as `dir`. It gets
 * only `gitdir`, and only its object API (blobs, trees, snapshots, one ref). So the library
 * cannot write an index, a lock or a `.git` folder into the matter folder. Every read and write
 * of an attorney's file goes through the realpath-confined helpers below.
 *
 * The tree of each snapshot holds the last kept version of every tracked file. A file that is
 * deleted on disk keeps its last version in the tree, so it can still be restored. History only
 * grows: there is one ref, it only moves forward, and restore writes old bytes as a new version.
 */

const HISTORY_REF = 'refs/heads/main';
const HISTORY_AUTHOR = { name: 'PatBeam', email: 'history@patbeam.local' } as const;
const VERSION_ID_RE = /^[0-9a-f]{40}$/;
const HISTORY_UNREADABLE = 'The history of this matter cannot be read right now.';
const MAX_SCAN_DEPTH = 8;
const MAX_SCANNED_FILES = 10_000;
const SKIPPED_DIRECTORY_NAMES = new Set(['node_modules']);

/** Kinds that always add a row, also when the bytes did not change (Restore makes two rows; Filing pair marks the source file). */
const ALWAYS_RECORDED_KINDS = new Set<HistorySnapshotKind>([
  'first',
  'before-restore',
  'restored',
  'filing-pair',
]);

/** The kinds that the page may ask for. The engine owns "first" and the two restore kinds. */
export const PAGE_SNAPSHOT_KINDS: readonly HistorySnapshotKind[] = [
  'saved',
  'saved-in-word',
  'agent-created',
  'agent-staged',
  'accepted',
  'rejected',
  'filing-pair',
  'signed',
];

export interface HistoryEngineOptions {
  matterId: string;
  matterFolder: string;
  userDataDir: string;
  /** The clock of the snapshots. Default: the system clock. */
  now?: () => Date;
}

export interface TakeSnapshotInput {
  kind: HistorySnapshotKind;
  /** Only these files (relative paths). Default: every tracked file of the matter folder. */
  files?: readonly string[];
  count?: number;
  restoredDateLabel?: string;
}

export type RestoreResult = HistoryRestoreResult;

/** An error whose message the attorney can read as is. */
export class HistoryError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = 'HistoryError';
  }
}

interface ScannedFile {
  relativePath: string;
  realPath: string;
  sizeBytes: number;
  mtimeMs: number;
}

interface FolderScan {
  tracked: ScannedFile[];
  notKept: HistoryNotKeptFile[];
}

type TreeEntry = Awaited<ReturnType<typeof git.readTree>>['tree'][number];

export function historyGitdirFor(userDataDir: string, matterId: string): string {
  if (!isUlid(matterId)) {
    throw new HistoryError('This matter has no valid id, so its history cannot be kept.');
  }
  return path.join(path.resolve(userDataDir), 'history', `${matterId}.git`);
}

function isWithin(rootReal: string, candidate: string): boolean {
  const rel = path.relative(rootReal, candidate);
  return rel === '' || (!rel.startsWith('..') && !path.isAbsolute(rel));
}

function toPosixRelative(rootReal: string, absolute: string): string {
  return path.relative(rootReal, absolute).split(path.sep).join('/');
}

function isMissing(error: unknown): boolean {
  const code = (error as { code?: string } | null)?.code;
  return code === 'ENOENT' || code === 'ENOTDIR';
}

/** "16 Dec, 14:32": the date words of "Restored the version of …". */
export function formatRestoredDateLabel(date: Date): string {
  const day = date.toLocaleDateString('en-GB', { day: 'numeric', month: 'short' });
  const time = date.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
  return `${day}, ${time}`;
}

/** The names that Word gives the lock file of `docxName` while it has the document open. */
export function wordLockNamesFor(docxName: string): string[] {
  const names = new Set<string>([`~$${docxName}`]);
  if (docxName.length > 1) names.add(`~$${docxName.slice(1)}`);
  if (docxName.length > 2) names.add(`~$${docxName.slice(2)}`);
  return [...names];
}

export class HistoryEngine {
  readonly matterId: string;
  readonly matterFolder: string;
  readonly gitdir: string;

  private readonly now: () => Date;
  private queue: Promise<unknown> = Promise.resolve();
  private initialized = false;
  private readonly listeners = new Set<() => void>();
  /** The blob id of a file by its path, size and modified time, to skip a read on a full scan. */
  private readonly hashCache = new Map<
    string,
    { sizeBytes: number; mtimeMs: number; oid: string }
  >();
  private readonly treeCache = new Map<string, TreeEntry[]>();
  private readonly blobSizeCache = new Map<string, number>();

  constructor(options: HistoryEngineOptions) {
    this.matterId = options.matterId;
    this.matterFolder = path.resolve(options.matterFolder);
    this.gitdir = historyGitdirFor(options.userDataDir, options.matterId);
    this.now = options.now ?? (() => new Date());
  }

  /** Called after each new version. Returns the function that stops the calls. */
  onChange(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Makes the store on first use and takes the "First version in PatBeam" snapshot. */
  ensureInitialized(): Promise<{ created: boolean }> {
    return this.exclusive(() => this.initializeUnlocked());
  }

  takeSnapshot(input: TakeSnapshotInput): Promise<HistorySnapshotResult> {
    return this.exclusive(async () => {
      await this.initializeUnlocked();
      return this.snapshotUnlocked(input);
    });
  }

  /** The versions of one file, newest first. */
  listFileHistory(relativePath: string): Promise<HistoryVersion[]> {
    const normalized = this.requireDocumentPath(relativePath);
    return this.exclusive(async () => {
      const head = await this.readHead();
      if (!head) return [];
      const log = await git.log({ fs, gitdir: this.gitdir, ref: HISTORY_REF });
      const blobByCommit = new Map<string, string | null>();
      for (const entry of log) {
        blobByCommit.set(entry.oid, await this.blobOidAt(entry.commit.tree, normalized));
      }

      const versions: HistoryVersion[] = [];
      for (const entry of log) {
        const blobOid = blobByCommit.get(entry.oid) ?? null;
        if (!blobOid) continue;
        const parentOid = entry.commit.parent[0];
        const parentBlob = parentOid ? (blobByCommit.get(parentOid) ?? null) : null;
        const parsed = parseHistoryCommitMessage(entry.commit.message);
        const named = parsed.files.includes(normalized);
        if (blobOid === parentBlob && !named) continue;
        versions.push({
          id: entry.oid,
          timestamp: entry.commit.committer.timestamp * 1000,
          label: parsed.subject,
          kind: parsed.kind,
          actor: parsed.actor ?? 'app',
          sizeBytes: await this.blobSize(blobOid),
        });
      }
      return versions;
    });
  }

  /** The exact bytes of `relativePath` in the version `versionId`. */
  async readFileVersion(versionId: string, relativePath: string): Promise<Uint8Array> {
    const normalized = this.requireDocumentPath(relativePath);
    const oid = this.requireVersionId(versionId);
    try {
      const { blob } = await git.readBlob({ fs, gitdir: this.gitdir, oid, filepath: normalized });
      return blob;
    } catch {
      throw new HistoryError('This version of the file is not kept on this computer.');
    }
  }

  /** The bytes of `relativePath` in the newest version, or null when no version holds the file. */
  readLatestKeptFile(relativePath: string): Promise<Uint8Array | null> {
    const normalized = this.requireDocumentPath(relativePath);
    return this.exclusive(async () => {
      const head = await this.readHead();
      if (!head) return null;
      const oid = await this.blobOidAt(await this.readCommitTree(head), normalized);
      if (!oid) return null;
      const { blob } = await git.readBlob({ fs, gitdir: this.gitdir, oid });
      return blob;
    });
  }

  /** The bytes of `relativePath` as it is in the matter folder now, or null when it is not there. */
  async readCurrentFile(relativePath: string): Promise<Uint8Array | null> {
    const located = await this.locateExistingFile(this.requireDocumentPath(relativePath));
    if (!located) return null;
    const buffer = await fsp.readFile(located.realPath);
    return new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
  }

  /**
   * Puts an old version back as a new version. First the file as it is now is kept ("Before
   * restore"), then the old bytes are written atomically and kept ("Restored the version of …").
   * Nothing is reset and no version is removed.
   */
  restoreFileVersion(versionId: string, relativePath: string): Promise<RestoreResult> {
    const normalized = this.requireDocumentPath(relativePath);
    const oid = this.requireVersionId(versionId);
    return this.exclusive(async () => {
      await this.initializeUnlocked();
      const bytes = await this.readFileVersion(oid, normalized);
      const { commit } = await git.readCommit({ fs, gitdir: this.gitdir, oid });
      await this.refuseWhileOpenInWord(normalized);

      await this.snapshotUnlocked({ kind: 'before-restore', files: [normalized] });
      await this.writeFileAtomic(normalized, bytes);
      const restoredDateLabel = formatRestoredDateLabel(
        new Date(commit.committer.timestamp * 1000)
      );
      const result = await this.snapshotUnlocked({
        kind: 'restored',
        files: [normalized],
        restoredDateLabel,
      });
      if (!result.id) {
        throw new HistoryError('The restored version could not be kept.');
      }
      return { versionId: result.id, label: `Restored the version of ${restoredDateLabel}` };
    });
  }

  /** The size of the history on disk and the files that are too large to keep. */
  getHistoryStats(): Promise<HistoryStats> {
    return this.exclusive(async () => {
      const [bytesOnDisk, scan] = await Promise.all([
        directorySize(this.gitdir),
        this.scanFolder(),
      ]);
      return { bytesOnDisk, notKept: scan.notKept };
    });
  }

  private exclusive<T>(task: () => Promise<T>): Promise<T> {
    const run = this.queue.then(task, task);
    this.queue = run.catch(() => undefined);
    return run;
  }

  private async initializeUnlocked(): Promise<{ created: boolean }> {
    if (this.initialized) return { created: false };
    await this.assertStoreOutsideMatterFolder();
    if (await this.readHead()) {
      this.initialized = true;
      return { created: false };
    }
    await fsp.mkdir(path.dirname(this.gitdir), { recursive: true });
    await git.init({ fs, gitdir: this.gitdir, bare: true, defaultBranch: 'main' });
    this.initialized = true;
    await this.snapshotUnlocked({ kind: 'first' });
    return { created: true };
  }

  private async assertStoreOutsideMatterFolder(): Promise<void> {
    const rootReal = await this.matterRootReal();
    const storeParent = await nearestExistingRealPath(this.gitdir);
    if (isWithin(rootReal, storeParent)) {
      throw new HistoryError('The history must be kept outside the matter folder.');
    }
  }

  private async snapshotUnlocked(input: TakeSnapshotInput): Promise<HistorySnapshotResult> {
    const head = await this.readHead();
    const previous = head ? await this.flattenTree(await this.readCommitTree(head)) : new Map();
    const next = new Map(previous);

    const { tracked, notKept } = input.files
      ? await this.scanNamedFiles(input.files)
      : await this.scanFolder();
    const useCache = input.files === undefined;

    const changed: string[] = [];
    for (const file of tracked) {
      const cached = useCache ? this.hashCache.get(file.relativePath) : undefined;
      if (
        cached &&
        cached.sizeBytes === file.sizeBytes &&
        cached.mtimeMs === file.mtimeMs &&
        previous.get(file.relativePath) === cached.oid
      ) {
        continue;
      }
      let bytes: Uint8Array;
      try {
        bytes = await this.readTrackedFile(file);
      } catch {
        continue;
      }
      const { oid } = await git.hashBlob({ object: bytes });
      this.hashCache.set(file.relativePath, {
        sizeBytes: file.sizeBytes,
        mtimeMs: file.mtimeMs,
        oid,
      });
      if (previous.get(file.relativePath) === oid) continue;
      await git.writeBlob({ fs, gitdir: this.gitdir, blob: bytes });
      next.set(file.relativePath, oid);
      changed.push(file.relativePath);
    }

    const alwaysRecorded = ALWAYS_RECORDED_KINDS.has(input.kind);
    if (changed.length === 0 && !alwaysRecorded) {
      return { id: null, files: [], notKept };
    }

    const namedFiles = alwaysRecorded && input.files ? [...input.files] : changed;
    const message = formatHistoryCommitMessage({
      kind: input.kind,
      files: [...new Set([...namedFiles.map((file) => normalizeRelativePath(file)), ...changed])],
      count: input.count,
      restoredDateLabel: input.restoredDateLabel,
    });
    const tree = await this.writeFlatTree(next);
    const now = this.now();
    const signature = {
      ...HISTORY_AUTHOR,
      timestamp: Math.floor(now.getTime() / 1000),
      timezoneOffset: now.getTimezoneOffset(),
    };
    const oid = await git.writeCommit({
      fs,
      gitdir: this.gitdir,
      commit: {
        message,
        tree,
        parent: head ? [head] : [],
        author: signature,
        committer: signature,
      },
    });
    await this.writeHead(oid);
    for (const listener of this.listeners) {
      try {
        listener();
      } catch {
        // A listener of the page must not break the history.
      }
    }
    return { id: oid, files: changed, notKept };
  }

  /**
   * The newest version, or null when the store is new. `git.resolveRef` gives the same error for a
   * missing file and for one that cannot be read. With null for both, the next snapshot has no
   * parent and replaces the ref, so each earlier version is out of reach.
   */
  private async readHead(): Promise<string | null> {
    try {
      return await git.resolveRef({ fs, gitdir: this.gitdir, ref: HISTORY_REF });
    } catch {
      let stored: string;
      try {
        stored = (await fsp.readFile(path.join(this.gitdir, HISTORY_REF), 'utf8')).trim();
      } catch (error) {
        if ((error as { code?: string }).code === 'ENOENT') return null;
        throw new HistoryError(HISTORY_UNREADABLE, { cause: error });
      }
      if (VERSION_ID_RE.test(stored)) return stored;
      throw new HistoryError(HISTORY_UNREADABLE);
    }
  }

  /** In one step: a crash during a write in place leaves an empty ref, and no version is found. */
  private async writeHead(oid: string): Promise<void> {
    const ref = path.join(this.gitdir, HISTORY_REF);
    const temporary = path.join(this.gitdir, `head-${crypto.randomBytes(6).toString('hex')}.tmp`);
    await fsp.mkdir(path.dirname(ref), { recursive: true });
    try {
      await fsp.writeFile(temporary, `${oid}\n`, { flush: true });
      await fsp.rename(temporary, ref);
    } catch (error) {
      await fsp.unlink(temporary).catch(() => undefined);
      throw error;
    }
  }

  private async readCommitTree(commitOid: string): Promise<string> {
    const { commit } = await git.readCommit({ fs, gitdir: this.gitdir, oid: commitOid });
    return commit.tree;
  }

  private async readTreeEntries(treeOid: string): Promise<TreeEntry[]> {
    const cached = this.treeCache.get(treeOid);
    if (cached) return cached;
    const { tree } = await git.readTree({ fs, gitdir: this.gitdir, oid: treeOid });
    this.treeCache.set(treeOid, tree);
    return tree;
  }

  private async flattenTree(treeOid: string, prefix = '', into = new Map<string, string>()) {
    for (const entry of await this.readTreeEntries(treeOid)) {
      const entryPath = prefix ? `${prefix}/${entry.path}` : entry.path;
      if (entry.type === 'tree') {
        await this.flattenTree(entry.oid, entryPath, into);
      } else if (entry.type === 'blob') {
        into.set(entryPath, entry.oid);
      }
    }
    return into;
  }

  private async blobOidAt(treeOid: string, relativePath: string): Promise<string | null> {
    let current = treeOid;
    const segments = relativePath.split('/');
    for (let index = 0; index < segments.length; index++) {
      const entry = (await this.readTreeEntries(current)).find(
        (item) => item.path === segments[index]
      );
      if (!entry) return null;
      const isLast = index === segments.length - 1;
      if (isLast) return entry.type === 'blob' ? entry.oid : null;
      if (entry.type !== 'tree') return null;
      current = entry.oid;
    }
    return null;
  }

  private async blobSize(blobOid: string): Promise<number> {
    const cached = this.blobSizeCache.get(blobOid);
    if (cached !== undefined) return cached;
    const { blob } = await git.readBlob({ fs, gitdir: this.gitdir, oid: blobOid });
    this.blobSizeCache.set(blobOid, blob.byteLength);
    return blob.byteLength;
  }

  private async writeFlatTree(files: Map<string, string>): Promise<string> {
    interface Folder {
      blobs: Map<string, string>;
      folders: Map<string, Folder>;
    }
    const root: Folder = { blobs: new Map(), folders: new Map() };
    for (const [filePath, oid] of files) {
      const segments = filePath.split('/');
      let folder = root;
      for (const segment of segments.slice(0, -1)) {
        let child = folder.folders.get(segment);
        if (!child) {
          child = { blobs: new Map(), folders: new Map() };
          folder.folders.set(segment, child);
        }
        folder = child;
      }
      folder.blobs.set(segments[segments.length - 1], oid);
    }

    const writeFolder = async (folder: Folder): Promise<string> => {
      const entries: TreeEntry[] = [];
      for (const [name, oid] of folder.blobs) {
        entries.push({ mode: '100644', path: name, oid, type: 'blob' });
      }
      for (const [name, child] of folder.folders) {
        entries.push({ mode: '040000', path: name, oid: await writeFolder(child), type: 'tree' });
      }
      return git.writeTree({ fs, gitdir: this.gitdir, tree: entries });
    };
    return writeFolder(root);
  }

  private requireDocumentPath(relativePath: unknown): string {
    if (typeof relativePath !== 'string' || !isSafeRelativePath(relativePath)) {
      throw new HistoryError('This file is not part of the matter.');
    }
    const normalized = normalizeRelativePath(relativePath);
    const decision = shouldTrackInHistory(normalized, 0);
    if (!decision.track) {
      throw new HistoryError('PatBeam keeps no history for this kind of file.');
    }
    return decision.normalizedPath;
  }

  private requireVersionId(versionId: unknown): string {
    if (typeof versionId !== 'string' || !VERSION_ID_RE.test(versionId)) {
      throw new HistoryError('This version of the file is not kept on this computer.');
    }
    return versionId;
  }

  private matterRootReal(): Promise<string> {
    return fsp.realpath(this.matterFolder);
  }

  private async scanFolder(): Promise<FolderScan> {
    const rootReal = await this.matterRootReal();
    const tracked: ScannedFile[] = [];
    const notKept: HistoryNotKeptFile[] = [];
    const visited = new Set<string>([rootReal]);
    let seen = 0;

    const visit = async (dirReal: string, relDir: string, depth: number): Promise<void> => {
      let entries: fs.Dirent[];
      try {
        entries = await fsp.readdir(dirReal, { withFileTypes: true });
      } catch {
        return;
      }
      for (const entry of entries) {
        if (seen >= MAX_SCANNED_FILES) return;
        const relativePath = relDir ? `${relDir}/${entry.name}` : entry.name;
        const absolute = path.join(dirReal, entry.name);
        let real: string;
        let stat: fs.Stats;
        try {
          real = await fsp.realpath(absolute);
          if (!isWithin(rootReal, real)) continue;
          stat = await fsp.stat(real);
        } catch {
          continue;
        }
        if (stat.isDirectory()) {
          if (entry.name.startsWith('.') || SKIPPED_DIRECTORY_NAMES.has(entry.name)) continue;
          if (depth >= MAX_SCAN_DEPTH || visited.has(real)) continue;
          visited.add(real);
          await visit(real, relativePath, depth + 1);
          continue;
        }
        if (!stat.isFile()) continue;
        seen++;
        const decision = shouldTrackInHistory(relativePath, stat.size);
        if (decision.track) {
          tracked.push({
            relativePath: decision.normalizedPath,
            realPath: real,
            sizeBytes: stat.size,
            mtimeMs: stat.mtimeMs,
          });
        } else if (decision.reason === 'too-large') {
          notKept.push({ path: relativePath, sizeBytes: stat.size });
        }
      }
    };

    await visit(rootReal, '', 0);
    tracked.sort((a, b) => a.relativePath.localeCompare(b.relativePath));
    notKept.sort((a, b) => a.path.localeCompare(b.path));
    return { tracked, notKept };
  }

  private async scanNamedFiles(files: readonly string[]): Promise<FolderScan> {
    const tracked: ScannedFile[] = [];
    const notKept: HistoryNotKeptFile[] = [];
    const seen = new Set<string>();
    for (const file of files) {
      if (typeof file !== 'string' || !isSafeRelativePath(file)) continue;
      const normalized = normalizeRelativePath(file);
      if (seen.has(normalized)) continue;
      seen.add(normalized);
      const located = await this.locateExistingFile(normalized);
      if (!located) continue;
      const decision = shouldTrackInHistory(normalized, located.stat.size);
      if (decision.track) {
        tracked.push({
          relativePath: decision.normalizedPath,
          realPath: located.realPath,
          sizeBytes: located.stat.size,
          mtimeMs: located.stat.mtimeMs,
        });
      } else if (decision.reason === 'too-large') {
        notKept.push({ path: normalized, sizeBytes: located.stat.size });
      }
    }
    return { tracked, notKept };
  }

  /** The real path of a file inside the matter folder, or null when it is missing or outside. */
  private async locateExistingFile(
    normalized: string
  ): Promise<{ realPath: string; stat: fs.Stats } | null> {
    const rootReal = await this.matterRootReal();
    try {
      const realPath = await fsp.realpath(path.resolve(rootReal, ...normalized.split('/')));
      if (!isWithin(rootReal, realPath) || realPath === rootReal) return null;
      if (toPosixRelative(rootReal, realPath).split('/')[0]?.toLowerCase() === '.patbeam') {
        return null;
      }
      const stat = await fsp.stat(realPath);
      return stat.isFile() ? { realPath, stat } : null;
    } catch {
      return null;
    }
  }

  private async readTrackedFile(file: ScannedFile): Promise<Uint8Array> {
    const rootReal = await this.matterRootReal();
    const realPath = await fsp.realpath(file.realPath);
    if (!isWithin(rootReal, realPath)) {
      throw new HistoryError('This file is outside the matter folder.');
    }
    const buffer = await fsp.readFile(realPath);
    return new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
  }

  private async refuseWhileOpenInWord(normalized: string): Promise<void> {
    if (!normalized.toLowerCase().endsWith('.docx')) return;
    const rootReal = await this.matterRootReal();
    const segments = normalized.split('/');
    const dir = path.resolve(rootReal, ...segments.slice(0, -1));
    for (const lockName of wordLockNamesFor(segments[segments.length - 1])) {
      try {
        await fsp.access(path.join(dir, lockName));
        throw new HistoryError('Close the document in Word, then restore again.');
      } catch (error) {
        if (error instanceof HistoryError) throw error;
      }
    }
  }

  /** Writes a temporary file beside the target and renames it into place. */
  private async writeFileAtomic(normalized: string, bytes: Uint8Array): Promise<void> {
    const rootReal = await this.matterRootReal();
    const segments = normalized.split('/');
    const parent = path.resolve(rootReal, ...segments.slice(0, -1));
    await fsp.mkdir(parent, { recursive: true });
    const parentReal = await fsp.realpath(parent);
    if (!isWithin(rootReal, parentReal)) {
      throw new HistoryError('This file is outside the matter folder.');
    }

    let target = path.join(parentReal, segments[segments.length - 1]);
    try {
      const existingReal = await fsp.realpath(target);
      if (!isWithin(rootReal, existingReal) || existingReal === rootReal) {
        throw new HistoryError('This file is outside the matter folder.');
      }
      target = existingReal;
    } catch (error) {
      if (error instanceof HistoryError) throw error;
      if (!isMissing(error)) throw error;
    }

    const temporary = path.join(
      path.dirname(target),
      `.patbeam-restore-${crypto.randomBytes(6).toString('hex')}.tmp`
    );
    try {
      await fsp.writeFile(temporary, bytes, { flag: 'wx' });
      await fsp.rename(temporary, target);
    } catch (error) {
      await fsp.unlink(temporary).catch(() => undefined);
      const code = (error as { code?: string } | null)?.code;
      if (code === 'EBUSY' || code === 'EPERM' || code === 'EACCES') {
        throw new HistoryError('The file is open in another app. Close it, then restore again.');
      }
      throw error;
    }
    this.hashCache.delete(normalized);
  }
}

async function nearestExistingRealPath(target: string): Promise<string> {
  let current = path.resolve(target);
  for (;;) {
    try {
      return await fsp.realpath(current);
    } catch (error) {
      const parent = path.dirname(current);
      if (!isMissing(error) || parent === current) throw error;
      current = parent;
    }
  }
}

async function directorySize(dir: string): Promise<number> {
  let total = 0;
  let entries: fs.Dirent[];
  try {
    entries = await fsp.readdir(dir, { withFileTypes: true });
  } catch {
    return 0;
  }
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      total += await directorySize(full);
    } else if (entry.isFile()) {
      try {
        total += (await fsp.stat(full)).size;
      } catch {
        // A file that went away while counting adds nothing.
      }
    }
  }
  return total;
}
