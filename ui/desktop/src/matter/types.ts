import type {
  Arrangement,
  FilingGateBlocker,
  FilingGateResult,
  Job,
  JobState,
  Matter,
  PersonJobState,
  RecentMatterEntry,
  RecentMattersFile,
  RedlineModel,
} from '@patbeam/craft';
import type {
  HistoryChangedEvent,
  HistoryRestoreResult,
  HistorySnapshotResult,
  HistoryStats,
  HistoryVersion,
} from '../history/historyTypes';
import type {
  DarklineDetectionResult,
  DarklineDiffResult,
  DarklineOcrPageResult,
} from '../workbench/tools/darkline';

export interface MatterFolderCheckResult {
  folderPath: string;
  isMatter: boolean;
  matter: Matter | null;
}

export interface InitMatterPayload {
  name?: string;
  defaultJobTitle?: string;
}

export type MatterFileKind = 'pdf' | 'docx' | 'markdown' | 'image' | 'other';

export interface MatterFileEntry {
  path: string;
  name: string;
  kind: MatterFileKind;
  sizeBytes: number;
  mtimeMs: number;
}

export interface MatterFilesChangedEvent {
  folderPath: string;
  files: MatterFileEntry[];
  mtimeByPath: Record<string, number>;
}

export interface MatterDocxHtmlResult {
  html: string;
  warnings: string[];
}

export interface MatterOpenExternalResult {
  ok: boolean;
  error?: string;
}

export interface OpenedMatterPayload {
  folderPath: string;
  matter: Matter;
  jobs: Job[];
  activeJobId: string;
  jobStates: Record<string, PersonJobState>;
  fileBaseUrl?: string;
  files?: MatterFileEntry[];
}

export interface CreateJobPayload {
  title: string;
  state?: JobState;
  documents?: string[];
}

export interface MatterChangedEvent {
  folderPath: string;
  matter: Matter | null;
  jobs: Job[];
}

export type AnnotationState = 'open' | 'resolved';

export type AnnotationAnchorKind = 'passage' | 'region' | 'figure' | 'paragraph';

export type AnnotationThreadRole = 'attorney' | 'user' | 'person' | 'agent' | 'assistant';

export interface MatterAnnotationAnchor {
  kind?: AnnotationAnchorKind;
  document?: string;
  sha256?: string;
  page?: number | null;
  paraId?: string | null;
  quads?: number[][];
  charStart?: number;
  charEnd?: number;
  quote?: string;
  prefix?: string;
  suffix?: string;
  [key: string]: unknown;
}

export interface MatterAnnotationThreadEntry {
  id?: string;
  author: string;
  role?: AnnotationThreadRole;
  body?: string;
  text?: string;
  createdAt: string;
  [key: string]: unknown;
}

export interface MatterAnnotation {
  id: string;
  document: string;
  sha256?: string;
  anchor: MatterAnnotationAnchor;
  thread: MatterAnnotationThreadEntry[];
  state: AnnotationState;
  jobId?: string;
  createdAt?: string;
  updatedAt?: string;
  resolvedAt?: string;
  resolvedBy?: string;
  [key: string]: unknown;
}

export interface AddAnnotationReplyPayload {
  author: string;
  role?: AnnotationThreadRole;
  body: string;
}

export interface CreateAnnotationPayload {
  document: string;
  sha256?: string;
  anchor: MatterAnnotationAnchor;
  initialReply?: AddAnnotationReplyPayload;
  jobId?: string;
}

export interface MatterAnnotationsChangedEvent {
  folderPath: string;
  annotations: MatterAnnotation[];
}

/** Why a file was not added to the matter folder. */
export type MatterImportSkipReason =
  | 'invalid-path'
  | 'not-found'
  | 'duplicate'
  | 'directory'
  | 'not-a-file'
  | 'inside-patbeam'
  | 'hidden-file'
  | 'too-many'
  | 'copy-failed';

export interface ImportedMatterFile {
  /** The path relative to the matter folder (POSIX separators). */
  path: string;
  name: string;
  /** `false` when the file was already inside the matter: nothing was copied. */
  copied: boolean;
}

export interface SkippedMatterImport {
  sourcePath: string;
  reason: MatterImportSkipReason;
  detail?: string;
}

export interface MatterImportResult {
  added: ImportedMatterFile[];
  skipped: SkippedMatterImport[];
  /** Set when the files were added but the pointer from the job failed. */
  jobLinkError?: string;
  /** `true` when the attorney closed the file dialog without a choice. */
  canceled?: boolean;
}

/** A Word file as the review pane shows it, with its tracked changes that wait for the person. */
export interface DocxRedline {
  model: RedlineModel;
  /** The changes that wait. A replacement (a deletion with its insertion) is one change. */
  pendingCount: number;
  /** The same changes by the name of their author. */
  authorCounts: Record<string, number>;
}

export interface DocxReviewOptions {
  /** False keeps the reason that the author of a change attached to it. Default: it goes too. */
  removeAttachedComments?: boolean;
}

/** `message` is a plain sentence for the attorney, for example that Word has the file open. */
export type DocxReviewOutcome =
  { ok: true; resolvedCount: number; redline: DocxRedline } | { ok: false; message: string };

/** The file that the person marked as the application as filed. */
export interface MatterBasisSource {
  document: string;
  /** SHA-256 of the file when it was marked. */
  sha256: string;
  markedAt: string;
}

export interface MatterBasisPassage {
  sheet?: number;
  /** The place of the paragraph in a Word file, from 1. */
  documentParagraph?: number;
  quote: string;
}

/** The passage that the person chose as basis for an addition of `document`. */
export interface MatterBasisChoice extends MatterBasisPassage {
  document: string;
  /** The `key` of the addition from `checkBasis`. */
  key: string;
  /** SHA-256 of the application that holds the passages. */
  sha256: string;
  /** The other passages, when the person chose more than one. */
  more?: MatterBasisPassage[];
  chosenAt: string;
}

export type SaveBasisChoicePayload = Omit<MatterBasisChoice, 'chosenAt'>;

/** The last answer of an AI service about the additions of `document`, as it came. */
export interface MatterBasisAnswer {
  document: string;
  /** SHA-256 of the application in the question. */
  sha256: string;
  /** The `key` of each addition, in the order of the question. */
  keys: string[];
  /** The pages that had no text in the question. */
  unreadSheets: number[];
  answer: string;
  modelId: string;
  answeredAt: string;
}

export type SaveBasisAnswerPayload = Omit<MatterBasisAnswer, 'answeredAt'>;

export interface MatterBasis {
  source: MatterBasisSource | null;
  choices: MatterBasisChoice[];
  answers: MatterBasisAnswer[];
}

export interface FilingPairStatsSummary {
  changedParagraphs: number;
  insertedRuns: number;
  deletedRuns: number;
}

export type MakeFilingPairOutcome =
  | {
      ok: true;
      cleanPath: string;
      markedUpPath: string;
      stats: FilingPairStatsSummary;
    }
  | {
      ok: false;
      message: string;
      blockers?: readonly FilingGateBlocker[];
    };

export interface FilingPdfCheck {
  label: string;
  passed: boolean;
  detail?: string;
}

export interface FilingPdfMismatch {
  document: 'clean' | 'marked-up';
  paraId?: string;
  paragraphIndex?: number;
  kind: string;
  expectedSnippet?: string;
  actualSnippet?: string;
  message?: string;
}

export interface FilingPdfVerifyRequest {
  cleanDocxPath: string;
  markedUpDocxPath: string;
  cleanPdfPath?: string;
  markedUpPdfPath?: string;
  cleanPdfBytes?: Uint8Array;
  markedUpPdfBytes?: Uint8Array;
}

export type FilingPdfVerifyOutcome =
  | {
      ok: true;
      checks: FilingPdfCheck[];
    }
  | {
      ok: false;
      mismatches: FilingPdfMismatch[];
      formalIssues?: string[];
    };

export interface MatterElectronAPI {
  checkFolder: (folderPath: string) => Promise<MatterFolderCheckResult>;
  initMatter: (folderPath: string, options?: InitMatterPayload) => Promise<OpenedMatterPayload>;
  openMatter: (folderPath: string) => Promise<OpenedMatterPayload | null>;
  listRecent: () => Promise<RecentMattersFile>;
  listJobs: (folderPath: string) => Promise<Job[]>;
  createJob: (folderPath: string, input: CreateJobPayload) => Promise<Job>;
  renameJob: (folderPath: string, jobId: string, newTitle: string) => Promise<Job>;
  updateJobState: (folderPath: string, jobId: string, state: JobState) => Promise<Job>;
  addJobDocument: (folderPath: string, jobId: string, relativePath: string) => Promise<Job>;
  removeJobDocument: (folderPath: string, jobId: string, relativePath: string) => Promise<Job>;
  getPersonJobState: (matterId: string, jobId: string) => Promise<PersonJobState>;
  addJobChat: (
    matterId: string,
    jobId: string,
    chatId: string,
    setActive?: boolean
  ) => Promise<PersonJobState>;
  setActiveJobChat: (
    matterId: string,
    jobId: string,
    chatId: string | undefined
  ) => Promise<PersonJobState>;
  removeJobChat: (matterId: string, jobId: string, chatId: string) => Promise<PersonJobState>;
  saveArrangement: (
    matterId: string,
    jobId: string,
    arrangement: Arrangement
  ) => Promise<PersonJobState>;
  setLastJob: (folderPath: string, jobId: string) => Promise<void>;
  removeRecent: (folderPath: string) => Promise<void>;
  unwatch: () => Promise<void>;
  onMatterChanged: (callback: (event: MatterChangedEvent) => void) => () => void;
  listFiles: (folderPath: string) => Promise<MatterFileEntry[]>;
  getFileUrl: (folderPath: string, relativePath: string) => Promise<string>;
  readFileBytes: (folderPath: string, relativePath: string) => Promise<Uint8Array>;
  readDocxHtml: (folderPath: string, relativePath: string) => Promise<MatterDocxHtmlResult>;
  readTextFile: (folderPath: string, relativePath: string) => Promise<string>;
  openInExternalApp: (
    folderPath: string,
    relativePath: string
  ) => Promise<MatterOpenExternalResult>;
  onMatterFilesChanged: (callback: (event: MatterFilesChangedEvent) => void) => () => void;
  /**
   * Opens the system file dialog and copies the chosen files into the open matter folder.
   * With `jobId`, the job also points to each added file.
   */
  pickAndImportFiles: (folderPath: string, jobId?: string) => Promise<MatterImportResult>;
  /**
   * Copies files that the attorney dropped from Finder or Explorer into the open matter folder.
   * Takes the dropped `File` objects, not paths: the preload reads each path with
   * `webUtils.getPathForFile`, so the page cannot name a path of its own.
   */
  importFiles: (
    folderPath: string,
    files: readonly File[],
    jobId?: string
  ) => Promise<MatterImportResult>;
  listAnnotations: (folderPath: string, documentFilter?: string) => Promise<MatterAnnotation[]>;
  getAnnotation: (folderPath: string, id: string) => Promise<MatterAnnotation | null>;
  createAnnotation: (
    folderPath: string,
    input: CreateAnnotationPayload
  ) => Promise<MatterAnnotation>;
  replyAnnotation: (
    folderPath: string,
    id: string,
    reply: AddAnnotationReplyPayload
  ) => Promise<MatterAnnotation>;
  resolveAnnotation: (
    folderPath: string,
    id: string,
    resolvedBy: string
  ) => Promise<MatterAnnotation>;
  reopenAnnotation: (folderPath: string, id: string) => Promise<MatterAnnotation>;
  getFileSha256: (folderPath: string, relativePath: string) => Promise<string>;
  onMatterAnnotationsChanged: (
    callback: (event: MatterAnnotationsChangedEvent) => void
  ) => () => void;
  /**
   * The hidden file history of the matter that this window has open. No call takes a folder:
   * the main process uses the open matter of the window.
   */
  listFileHistory: (relativePath: string) => Promise<HistoryVersion[]>;
  readFileVersion: (versionId: string, relativePath: string) => Promise<Uint8Array>;
  restoreFileVersion: (versionId: string, relativePath: string) => Promise<HistoryRestoreResult>;
  getHistoryStats: () => Promise<HistoryStats>;
  takeHistorySnapshot: (input: HistorySnapshotRequest) => Promise<HistorySnapshotResult>;
  onHistoryChanged: (callback: (event: HistoryChangedEvent) => void) => () => void;
  /**
   * The review of a Word file of the matter that this window has open. No call takes a folder.
   * Accept and Reject are acts of the person: each one keeps a version in the history.
   */
  readDocxRedline: (relativePath: string) => Promise<DocxRedline>;
  acceptDocxChanges: (
    relativePath: string,
    revisionIds: string[] | 'all',
    options?: DocxReviewOptions
  ) => Promise<DocxReviewOutcome>;
  rejectDocxChanges: (
    relativePath: string,
    revisionIds: string[] | 'all',
    options?: DocxReviewOptions
  ) => Promise<DocxReviewOutcome>;
  /**
   * What the basis check keeps for the matter that this window has open. No call takes a folder,
   * and no call changes a document.
   */
  readBasis: () => Promise<MatterBasis>;
  /** Null takes the mark away. */
  markBasisSource: (relativePath: string | null) => Promise<MatterBasis>;
  saveBasisChoice: (choice: SaveBasisChoicePayload) => Promise<MatterBasis>;
  removeBasisChoice: (document: string, key: string) => Promise<MatterBasis>;
  /**
   * Takes the place of the answer that the matter has for this document. The answer can come after
   * the person opened another matter, so a call for a folder that is not open is refused.
   */
  saveBasisAnswer: (folderPath: string, answer: SaveBasisAnswerPayload) => Promise<MatterBasis>;
  /**
   * Writes the basis table as a new Word file beside the claims, and gives its path. It never
   * writes over a file.
   */
  writeBasisTable: (claimsPath: string, docx: Uint8Array) => Promise<string>;
  /**
   * Staged-change gate, EPO filing pair generation, and PDF verification for the matter
   * currently open in this window. No call takes a folder path from the page.
   */
  checkFilingGate: (relativePaths: string[]) => Promise<FilingGateResult>;
  makeFilingPair: (
    relativePath: string,
    baselineVersionId: string
  ) => Promise<MakeFilingPairOutcome>;
  verifyFilingPdfs: (input: FilingPdfVerifyRequest) => Promise<FilingPdfVerifyOutcome>;
  /** Copies a matter-local Goose App view (`<matter>/.patbeam/views/<name>.html`) to the global kept library. */
  keepView: (name: string) => Promise<{ ok: true; name: string }>;
  /** Lists the app names currently saved in the global kept library. */
  listKeptViews: () => Promise<string[]>;
  /**
   * Checks whether the optional local `darkline` CLI binary is available on this machine.
   * Requires no open matter; never downloads or installs anything.
   */
  getDarklineStatus: () => Promise<DarklineDetectionResult>;
  /**
   * Optional local OCR for a single scanned PDF page of the matter currently open in this window.
   * Takes no folder path from the page; returns `{ available: false, fallbackReason }` when
   * Darkline is absent or unavailable.
   */
  ocrPdfPage: (relativePath: string, pageNumber: number) => Promise<DarklineOcrPageResult>;
  /**
   * Optional local semantic PDF diff (`reader.diff/2`) between a kept history version and the
   * current live PDF in the matter currently open in this window. Takes no folder path from the
   * page; returns `{ available: false, fallbackReason }` when Darkline is absent or unavailable.
   */
  diffPdfVersion: (versionId: string, relativePath: string) => Promise<DarklineDiffResult>;
}

/** A version that the page asks for (for example after a tool of the agent wrote a file). */
export interface HistorySnapshotRequest {
  kind:
    | 'saved'
    | 'saved-in-word'
    | 'agent-created'
    | 'agent-staged'
    | 'accepted'
    | 'rejected'
    | 'filing-pair'
    | 'signed';
  files?: string[];
  count?: number;
}

export type {
  DarklineDetectionResult,
  DarklineDiffResult,
  DarklineOcrPageResult,
  FilingGateBlocker,
  FilingGateResult,
  RecentMatterEntry,
};
