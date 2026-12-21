import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { isWordLockFile, shouldTrackInHistory, type HistorySnapshotKind } from '@patbeam/craft';
import { wordLockNamesFor, type TakeSnapshotInput } from './historyEngine';

/** A file must stay the same this long before it is kept (ADR 0002: 3 s). */
export const HISTORY_STABLE_MS = 3000;

export interface HistoryWatcherOptions {
  folderPath: string;
  engine: { takeSnapshot: (input: TakeSnapshotInput) => Promise<unknown> };
  stableMs?: number;
  /**
   * Names the save of a `.docx` that no Word lock went with (a write of the agent's tool, for
   * example). Null: a plain "Saved". It runs only for such a file, after it stopped changing.
   */
  describeDocxSave?: (
    relativePath: string
  ) => Promise<Pick<TakeSnapshotInput, 'kind' | 'count'> | null>;
  onError?: (error: unknown) => void;
}

interface PendingFile {
  timer: ReturnType<typeof setTimeout> | null;
  /** Size and modified time when the quiet period started. */
  signature: string | null;
  /** True once a Word lock file was seen for this `.docx`. */
  sawWordLock: boolean;
}

function isDocx(relativePath: string): boolean {
  return relativePath.toLowerCase().endsWith('.docx');
}

function splitDir(relativePath: string): { dir: string; name: string } {
  const index = relativePath.lastIndexOf('/');
  return index === -1
    ? { dir: '', name: relativePath }
    : { dir: relativePath.slice(0, index), name: relativePath.slice(index + 1) };
}

/**
 * Keeps a version of each tracked file after it stops changing for 3 s ("Saved").
 * While Word holds a lock file (`~$Claims.docx`) for a `.docx`, its versions wait. When the lock
 * goes and the file stays the same for 3 s, one version is kept: "Saved in Word".
 */
export class HistoryWatcher {
  private readonly root: string;
  private readonly stableMs: number;
  private readonly pending = new Map<string, PendingFile>();
  private watcher: fs.FSWatcher | null = null;
  private stopped = false;

  constructor(private readonly options: HistoryWatcherOptions) {
    this.root = path.resolve(options.folderPath);
    this.stableMs = options.stableMs ?? HISTORY_STABLE_MS;
  }

  start(): void {
    if (this.watcher || this.stopped) return;
    const onEvent = (_type: string, filename: string | Buffer | null) => {
      if (filename === null) return;
      const name = typeof filename === 'string' ? filename : filename.toString('utf8');
      this.notifyPathChanged(name.split(path.sep).join('/'));
    };
    try {
      this.watcher = fs.watch(this.root, { recursive: true }, onEvent);
    } catch {
      try {
        this.watcher = fs.watch(this.root, onEvent);
      } catch (error) {
        this.options.onError?.(error);
        return;
      }
    }
    this.watcher.on('error', (error) => this.options.onError?.(error));
  }

  stop(): void {
    this.stopped = true;
    this.watcher?.close();
    this.watcher = null;
    for (const entry of this.pending.values()) {
      if (entry.timer) clearTimeout(entry.timer);
    }
    this.pending.clear();
  }

  /** A path in the matter folder changed (relative, `/` separators). */
  notifyPathChanged(relativePath: string): void {
    if (this.stopped || !relativePath) return;
    if (isWordLockFile(relativePath)) {
      this.onWordLockEvent(relativePath);
      return;
    }
    if (!shouldTrackInHistory(relativePath, 0).track) return;
    this.restartQuietPeriod(relativePath);
  }

  /**
   * A lock file came or went. A changed `.docx` that it belongs to waits a new quiet period, so
   * its one version is kept 3 s after the lock goes.
   */
  private onWordLockEvent(lockPath: string): void {
    const { dir, name: lockName } = splitDir(lockPath);
    for (const [candidate, entry] of this.pending) {
      const split = splitDir(candidate);
      if (
        split.dir === dir &&
        isDocx(candidate) &&
        wordLockNamesFor(split.name).includes(lockName)
      ) {
        entry.sawWordLock = true;
        this.restartQuietPeriod(candidate);
      }
    }
  }

  private restartQuietPeriod(relativePath: string): void {
    const entry = this.pending.get(relativePath) ?? {
      timer: null,
      signature: null,
      sawWordLock: false,
    };
    this.pending.set(relativePath, entry);
    if (entry.timer) clearTimeout(entry.timer);
    entry.timer = null;
    void (async () => {
      const signature = await this.readSignature(relativePath);
      if (isDocx(relativePath) && (await this.hasWordLock(relativePath))) {
        entry.sawWordLock = true;
      }
      if (this.stopped || this.pending.get(relativePath) !== entry) return;
      entry.signature = signature;
      if (entry.timer) clearTimeout(entry.timer);
      entry.timer = setTimeout(() => void this.check(relativePath, entry), this.stableMs);
    })();
  }

  private async check(relativePath: string, entry: PendingFile): Promise<void> {
    entry.timer = null;
    if (this.stopped || this.pending.get(relativePath) !== entry) return;

    const signature = await this.readSignature(relativePath);
    if (this.stopped || this.pending.get(relativePath) !== entry) return;
    if (signature === null) {
      this.pending.delete(relativePath);
      return;
    }
    if (signature !== entry.signature) {
      entry.signature = signature;
      entry.timer = setTimeout(() => void this.check(relativePath, entry), this.stableMs);
      return;
    }
    if (isDocx(relativePath) && (await this.hasWordLock(relativePath))) {
      entry.sawWordLock = true;
      entry.timer = setTimeout(() => void this.check(relativePath, entry), this.stableMs);
      return;
    }
    if (this.stopped || this.pending.get(relativePath) !== entry) return;

    this.pending.delete(relativePath);
    const kind: HistorySnapshotKind = entry.sawWordLock ? 'saved-in-word' : 'saved';
    let input: TakeSnapshotInput = { kind, files: [relativePath] };
    try {
      if (!entry.sawWordLock && isDocx(relativePath) && this.options.describeDocxSave) {
        const described = await this.options.describeDocxSave(relativePath);
        if (described) input = { ...described, files: [relativePath] };
      }
    } catch (error) {
      // The version is kept as a plain "Saved" when its name cannot be found.
      this.options.onError?.(error);
    }
    try {
      await this.options.engine.takeSnapshot(input);
    } catch (error) {
      this.options.onError?.(error);
    }
  }

  private async readSignature(relativePath: string): Promise<string | null> {
    try {
      const stat = await fsp.stat(path.join(this.root, ...relativePath.split('/')));
      return stat.isFile() ? `${stat.size}:${stat.mtimeMs}` : null;
    } catch {
      return null;
    }
  }

  private async hasWordLock(relativePath: string): Promise<boolean> {
    const { dir, name } = splitDir(relativePath);
    const folder = path.join(this.root, ...dir.split('/').filter(Boolean));
    for (const lockName of wordLockNamesFor(name)) {
      try {
        await fsp.access(path.join(folder, lockName));
        return true;
      } catch {
        // No lock file of this name.
      }
    }
    return false;
  }
}
