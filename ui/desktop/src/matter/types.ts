import type {
  Arrangement,
  Job,
  JobState,
  Matter,
  PersonJobState,
  RecentMatterEntry,
  RecentMattersFile,
} from '@patbeam/craft';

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
}

export type { RecentMatterEntry };
