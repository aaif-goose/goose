import type { HistorySnapshotActor, HistorySnapshotKind } from '@patbeam/craft';

/** One kept version of one file, as the History list shows it. */
export interface HistoryVersion {
  id: string;
  /** Milliseconds since 1970 (the precision is one second). */
  timestamp: number;
  /** The plain label, for example "Saved in Word". */
  label: string;
  kind: HistorySnapshotKind | null;
  actor: HistorySnapshotActor;
  sizeBytes: number;
}

/** A file of 200 MB or more: it is not kept, and it never blocks a save. */
export interface HistoryNotKeptFile {
  path: string;
  sizeBytes: number;
}

export interface HistoryStats {
  /** The size of this matter's history on this computer. */
  bytesOnDisk: number;
  notKept: HistoryNotKeptFile[];
}

export interface HistorySnapshotResult {
  /** The new version, or null when no file changed. */
  id: string | null;
  files: string[];
  notKept: HistoryNotKeptFile[];
}

export interface HistoryRestoreResult {
  versionId: string;
  label: string;
}

export interface HistoryChangedEvent {
  folderPath: string;
}
