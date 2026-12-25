import {
  BrowserWindow,
  app,
  dialog,
  ipcMain,
  type IpcMainInvokeEvent,
  type OpenDialogOptions,
} from 'electron';
import path from 'node:path';
import {
  isSafeRelativePath,
  normalizeRelativePath,
  type Arrangement,
  type JobState,
  type PersonJobState,
} from '@patbeam/craft';
import { DEFAULT_JOB_TITLE, MatterStore, isMatterFolder, readMatterFile } from './matterStore';
import { AnnotationStore, computeMatterFileSha256 } from './annotationStore';
import { BasisStore } from './basisStore';
import { writeBasisTable } from './basisTable';
import { PersonStore } from './personStore';
import {
  authorizeMatterFolder,
  buildMtimeMap,
  getMatterFileUrl,
  listMatterFiles,
  openMatterFileExternal,
  readMatterDocxHtml,
  readMatterFileBytes,
  readMatterTextFile,
  watchMatterFiles,
} from './matterFiles';
import { importFilesIntoMatter } from './matterImport';
import {
  DocxReviewError,
  parseDocxPath,
  parseReviewOptions,
  parseRevisionIds,
  readDocxRedline,
  resolveDocxChanges,
} from './docxReview';
import {
  checkMatterFilingGate,
  makeMatterFilingPair,
  parseFilingBaselineId,
  parseFilingPaths,
  parseVerifyPdfsRequest,
  verifyMatterFilingPdfs,
} from './filingPair';
import { keepMatterView, listKeptViewNames } from './viewKeep';
import {
  DARKLINE_SCHEMAS,
  DarklineConfinementError,
  detectDarkline,
  diffPdfBytesWithCurrentDarkline,
  type DarklineDetectionResult,
  type DarklineDiffResult,
  type DarklineOcrPageResult,
} from '../workbench/tools/darkline';
import { DarklineOcrCache } from '../workbench/tools/darklineOcrCache';
import { acquireMatterHistory, type MatterHistoryHandle } from '../history/historySession';
import { HistoryError, PAGE_SNAPSHOT_KINDS } from '../history/historyEngine';
import type {
  HistoryChangedEvent,
  HistoryRestoreResult,
  HistorySnapshotResult,
  HistoryStats,
  HistoryVersion,
} from '../history/historyTypes';
import log from '../utils/logger';
import type {
  AddAnnotationReplyPayload,
  CreateAnnotationPayload,
  CreateJobPayload,
  DocxRedline,
  DocxReviewOutcome,
  FilingGateResult,
  FilingPdfVerifyOutcome,
  InitMatterPayload,
  MakeFilingPairOutcome,
  MatterAnnotationsChangedEvent,
  MatterBasis,
  MatterChangedEvent,
  MatterFilesChangedEvent,
  MatterFolderCheckResult,
  MatterImportResult,
  OpenedMatterPayload,
} from './types';

/** The file types that the "Add files" dialog shows first. "All files" stays one choice away. */
const IMPORT_DIALOG_FILTERS: OpenDialogOptions['filters'] = [
  {
    name: 'Patent documents',
    extensions: [
      'pdf',
      'docx',
      'doc',
      'md',
      'markdown',
      'txt',
      'png',
      'jpg',
      'jpeg',
      'webp',
      'gif',
      'svg',
      'tif',
      'tiff',
    ],
  },
  { name: 'All files', extensions: ['*'] },
];

let registered = false;

interface ActiveWatcher {
  folderPath: string;
  store: MatterStore;
  annotationStore: AnnotationStore;
  disposeMetadata: () => void;
  disposeFiles: () => void;
  disposeAnnotations: () => void;
  history: MatterHistoryHandle;
  disposeHistory: () => void;
}

/** What the History list shows when the history engine fails: never a message of the engine. */
const HISTORY_UNAVAILABLE = 'History is not available right now. Your files are not changed.';

async function plainHistoryErrors<T>(task: () => Promise<T>): Promise<T> {
  try {
    return await task();
  } catch (error) {
    if (error instanceof HistoryError) throw error;
    log.error('[history]', error);
    throw new Error(HISTORY_UNAVAILABLE, { cause: error });
  }
}

function parseDarklinePdfRelativePath(rawRelativePath: unknown, purpose: string): string {
  if (typeof rawRelativePath !== 'string' || !rawRelativePath.trim()) {
    throw new DarklineConfinementError('PATH_OUTSIDE_MATTER', 'PDF relative path is required.');
  }
  if (!isSafeRelativePath(rawRelativePath)) {
    throw new DarklineConfinementError(
      'PATH_OUTSIDE_MATTER',
      `Invalid relative PDF path: ${rawRelativePath}`
    );
  }
  const normalized = normalizeRelativePath(rawRelativePath);
  if (normalized.split('/')[0].toLowerCase() === '.patbeam') {
    throw new DarklineConfinementError(
      'PATH_OUTSIDE_MATTER',
      `Internal matter metadata cannot be accessed for ${purpose}.`
    );
  }
  if (path.extname(normalized).toLowerCase() !== '.pdf') {
    throw new DarklineConfinementError('INVALID_ARGUMENT', `${purpose} target must be a PDF file.`);
  }
  return normalized;
}

function parseDarklineOcrRequest(input: unknown): { relativePath: string; pageNumber: number } {
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    throw new DarklineConfinementError(
      'INVALID_ARGUMENT',
      'OCR request payload must be an object.'
    );
  }
  const record = input as { relativePath?: unknown; pageNumber?: unknown };
  const normalized = parseDarklinePdfRelativePath(record.relativePath, 'OCR');
  if (
    typeof record.pageNumber !== 'number' ||
    !Number.isInteger(record.pageNumber) ||
    record.pageNumber < 1
  ) {
    throw new DarklineConfinementError(
      'INVALID_ARGUMENT',
      'OCR pageNumber must be a positive integer.'
    );
  }
  return { relativePath: normalized, pageNumber: record.pageNumber };
}

function parseDarklineDiffPdfRequest(input: unknown): { versionId: string; relativePath: string } {
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    throw new DarklineConfinementError(
      'INVALID_ARGUMENT',
      'PDF diff request payload must be an object.'
    );
  }
  const record = input as { versionId?: unknown; relativePath?: unknown };
  if (typeof record.versionId !== 'string' || !record.versionId.trim()) {
    throw new DarklineConfinementError(
      'INVALID_ARGUMENT',
      'History versionId must be a non-empty string.'
    );
  }
  const normalized = parseDarklinePdfRelativePath(record.relativePath, 'PDF diff');
  return { versionId: record.versionId.trim(), relativePath: normalized };
}

export function registerMatterIpcHandlers(): void {
  if (registered) {
    return;
  }
  registered = true;

  const personStore = new PersonStore(app.getPath('userData'));
  const darklineOcrCache = new DarklineOcrCache();
  const watchersBySender = new Map<number, ActiveWatcher>();

  const stopWatcherForSender = (senderId: number): void => {
    const existing = watchersBySender.get(senderId);
    if (!existing) {
      return;
    }
    existing.disposeMetadata();
    existing.disposeFiles();
    existing.disposeAnnotations();
    existing.disposeHistory();
    existing.history.release();
    existing.annotationStore.dispose();
    existing.store.dispose();
    watchersBySender.delete(senderId);
  };

  const watchForSender = (
    event: IpcMainInvokeEvent,
    store: MatterStore,
    matterId: string
  ): void => {
    const sender = event.sender;
    const senderId = sender.id;
    stopWatcherForSender(senderId);

    const disposeMetadata = store.watch((snapshot) => {
      if (sender.isDestroyed()) {
        stopWatcherForSender(senderId);
        return;
      }
      const payload: MatterChangedEvent = {
        folderPath: snapshot.folderPath,
        matter: snapshot.matter,
        jobs: snapshot.jobs,
      };
      sender.send('matter:changed', payload);
    });

    const disposeFiles = watchMatterFiles(
      store.folderPath,
      (filesEvent) => {
        if (sender.isDestroyed()) {
          stopWatcherForSender(senderId);
          return;
        }
        sender.send('matter:files-changed', filesEvent);
      },
      150
    );

    const annotationStore = new AnnotationStore(store.folderPath);
    const disposeAnnotations = annotationStore.watch((annotations) => {
      if (sender.isDestroyed()) {
        stopWatcherForSender(senderId);
        return;
      }
      const payload: MatterAnnotationsChangedEvent = {
        folderPath: store.folderPath,
        annotations,
      };
      sender.send('matter:annotations-changed', payload);
    });

    const history = acquireMatterHistory({
      matterId,
      matterFolder: store.folderPath,
      userDataDir: app.getPath('userData'),
      onError: (error) => log.error('[history]', error),
    });
    const disposeHistory = history.engine.onChange(() => {
      if (sender.isDestroyed()) {
        return;
      }
      const payload: HistoryChangedEvent = { folderPath: store.folderPath };
      sender.send('history:changed', payload);
    });

    watchersBySender.set(senderId, {
      folderPath: store.folderPath,
      store,
      annotationStore,
      disposeMetadata,
      disposeFiles,
      disposeAnnotations,
      history,
      disposeHistory,
    });

    sender.once('destroyed', () => {
      stopWatcherForSender(senderId);
    });
  };

  const buildOpenedPayload = async (
    event: IpcMainInvokeEvent,
    store: MatterStore,
    preferredJobId?: string
  ): Promise<OpenedMatterPayload | null> => {
    const matter = await store.getMatter();
    if (!matter) {
      return null;
    }

    let jobs = await store.listJobs();
    if (jobs.length === 0) {
      const defaultJob = await store.createJob({
        title: DEFAULT_JOB_TITLE,
        state: 'in_progress',
      });
      jobs = [defaultJob];
    }

    const recentFile = await personStore.getRecentMattersFile();
    const recentEntry = recentFile.matters.find(
      (entry) => entry.folderPath === store.folderPath || entry.matterId === matter.id
    );
    const candidateJobId = preferredJobId ?? recentEntry?.lastJobId;
    const activeJobId =
      candidateJobId && jobs.some((job) => job.id === candidateJobId) ? candidateJobId : jobs[0].id;

    const jobStatesEntries = await Promise.all(
      jobs.map(async (job): Promise<[string, PersonJobState]> => [
        job.id,
        await personStore.getJobState(matter.id, job.id),
      ])
    );

    await personStore.recordOpenedMatter({
      matterId: matter.id,
      name: matter.name,
      folderPath: store.folderPath,
      lastJobId: activeJobId,
    });

    const [{ baseUrl: fileBaseUrl }, files] = await Promise.all([
      authorizeMatterFolder(store.folderPath),
      listMatterFiles(store.folderPath),
    ]);

    watchForSender(event, store, matter.id);

    return {
      folderPath: store.folderPath,
      matter,
      jobs,
      activeJobId,
      jobStates: Object.fromEntries(jobStatesEntries),
      fileBaseUrl,
      files,
    };
  };

  ipcMain.handle(
    'matter:check-folder',
    async (_event, folderPath: string): Promise<MatterFolderCheckResult> => {
      const resolved = path.resolve(folderPath);
      const matter = await readMatterFile(resolved);
      const isMatter = matter !== null ? true : await isMatterFolder(resolved);
      return { folderPath: resolved, isMatter, matter };
    }
  );

  ipcMain.handle(
    'matter:init',
    async (
      event,
      folderPath: string,
      options?: InitMatterPayload
    ): Promise<OpenedMatterPayload> => {
      const store = new MatterStore(folderPath);
      const { defaultJob } = await store.initMatter(options);
      const payload = await buildOpenedPayload(event, store, defaultJob.id);
      if (!payload) {
        throw new Error(`Failed to initialize matter at ${folderPath}`);
      }
      return payload;
    }
  );

  ipcMain.handle(
    'matter:open',
    async (event, folderPath: string): Promise<OpenedMatterPayload | null> => {
      const store = new MatterStore(folderPath);
      return buildOpenedPayload(event, store);
    }
  );

  ipcMain.handle('matter:list-recent', async () => {
    return personStore.getRecentMattersFile();
  });

  ipcMain.handle('matter:list-jobs', async (_event, folderPath: string) => {
    const store = new MatterStore(folderPath);
    return store.listJobs();
  });

  ipcMain.handle(
    'matter:create-job',
    async (_event, folderPath: string, input: CreateJobPayload) => {
      const store = new MatterStore(folderPath);
      return store.createJob(input);
    }
  );

  ipcMain.handle(
    'matter:rename-job',
    async (_event, folderPath: string, jobId: string, newTitle: string) => {
      const store = new MatterStore(folderPath);
      return store.renameJob(jobId, newTitle);
    }
  );

  ipcMain.handle(
    'matter:update-job-state',
    async (_event, folderPath: string, jobId: string, state: JobState) => {
      const store = new MatterStore(folderPath);
      return store.updateJobState(jobId, state);
    }
  );

  ipcMain.handle(
    'matter:add-job-document',
    async (_event, folderPath: string, jobId: string, relativePath: string) => {
      const store = new MatterStore(folderPath);
      return store.addJobDocument(jobId, relativePath);
    }
  );

  ipcMain.handle(
    'matter:remove-job-document',
    async (_event, folderPath: string, jobId: string, relativePath: string) => {
      const store = new MatterStore(folderPath);
      return store.removeJobDocument(jobId, relativePath);
    }
  );

  ipcMain.handle('matter:get-person-job-state', async (_event, matterId: string, jobId: string) => {
    return personStore.getJobState(matterId, jobId);
  });

  ipcMain.handle(
    'matter:add-job-chat',
    async (_event, matterId: string, jobId: string, chatId: string, setActive = true) => {
      return personStore.addChatToJob(matterId, jobId, chatId, setActive);
    }
  );

  ipcMain.handle(
    'matter:set-active-job-chat',
    async (_event, matterId: string, jobId: string, chatId: string | undefined) => {
      return personStore.setActiveChat(matterId, jobId, chatId);
    }
  );

  ipcMain.handle(
    'matter:remove-job-chat',
    async (_event, matterId: string, jobId: string, chatId: string) => {
      return personStore.removeChatFromJob(matterId, jobId, chatId);
    }
  );

  ipcMain.handle(
    'matter:save-arrangement',
    async (_event, matterId: string, jobId: string, arrangement: Arrangement) => {
      return personStore.saveArrangement(matterId, jobId, arrangement);
    }
  );

  ipcMain.handle('matter:set-last-job', async (_event, folderPath: string, jobId: string) => {
    await personStore.setLastJobForMatter(folderPath, jobId);
  });

  ipcMain.handle('matter:remove-recent', async (_event, folderPath: string) => {
    await personStore.removeRecentMatter(folderPath);
  });

  ipcMain.handle('matter:unwatch', async (event) => {
    stopWatcherForSender(event.sender.id);
  });

  /**
   * A window can add files only to the matter that it has open (the one it watches).
   * The folder path comes from the page, so this check stops a write to any other folder.
   */
  const requireOpenMatter = (event: IpcMainInvokeEvent, folderPath: unknown): ActiveWatcher => {
    if (typeof folderPath !== 'string' || !folderPath.trim()) {
      throw new Error('Matter folder path is required');
    }
    const watcher = watchersBySender.get(event.sender.id);
    if (!watcher || watcher.folderPath !== path.resolve(folderPath)) {
      throw new Error('Open this matter before you add files to it');
    }
    return watcher;
  };

  const assertOptionalJobId = (jobId: unknown): string | undefined => {
    if (jobId === undefined || jobId === null || jobId === '') {
      return undefined;
    }
    if (typeof jobId !== 'string') {
      throw new Error('Invalid job ID');
    }
    return jobId;
  };

  /** Sends the new file list (and the jobs, when a job changed) at once, before fs.watch fires. */
  const pushImportRefresh = async (
    event: IpcMainInvokeEvent,
    watcher: ActiveWatcher,
    jobsChanged: boolean
  ): Promise<void> => {
    const sender = event.sender;
    const files = await listMatterFiles(watcher.folderPath);
    if (sender.isDestroyed()) {
      return;
    }
    const filesEvent: MatterFilesChangedEvent = {
      folderPath: watcher.folderPath,
      files,
      mtimeByPath: buildMtimeMap(files),
    };
    sender.send('matter:files-changed', filesEvent);

    if (jobsChanged) {
      const [matter, jobs] = await Promise.all([
        watcher.store.getMatter(),
        watcher.store.listJobs(),
      ]);
      if (sender.isDestroyed()) {
        return;
      }
      const matterEvent: MatterChangedEvent = { folderPath: watcher.folderPath, matter, jobs };
      sender.send('matter:changed', matterEvent);
    }
  };

  const importAndRefresh = async (
    event: IpcMainInvokeEvent,
    watcher: ActiveWatcher,
    sourcePaths: string[],
    jobId: string | undefined
  ): Promise<MatterImportResult> => {
    const result = await importFilesIntoMatter(watcher.folderPath, sourcePaths, { jobId });
    if (result.added.length > 0) {
      await pushImportRefresh(event, watcher, Boolean(jobId) && !result.jobLinkError);
    }
    return result;
  };

  ipcMain.handle(
    'matter:pick-and-import-files',
    async (event, folderPath: unknown, jobId?: unknown): Promise<MatterImportResult> => {
      const watcher = requireOpenMatter(event, folderPath);
      const validJobId = assertOptionalJobId(jobId);
      const options: OpenDialogOptions = {
        title: 'Add files to the matter',
        buttonLabel: 'Add to matter',
        properties: ['openFile', 'multiSelections'],
        filters: IMPORT_DIALOG_FILTERS,
      };
      const ownerWindow = BrowserWindow.fromWebContents(event.sender);
      const picked = ownerWindow
        ? await dialog.showOpenDialog(ownerWindow, options)
        : await dialog.showOpenDialog(options);
      if (picked.canceled || picked.filePaths.length === 0) {
        return { added: [], skipped: [], canceled: true };
      }
      return importAndRefresh(event, watcher, picked.filePaths, validJobId);
    }
  );

  ipcMain.handle(
    'matter:import-files',
    async (
      event,
      folderPath: unknown,
      sourcePaths: unknown,
      jobId?: unknown
    ): Promise<MatterImportResult> => {
      const watcher = requireOpenMatter(event, folderPath);
      const validJobId = assertOptionalJobId(jobId);
      if (!Array.isArray(sourcePaths) || sourcePaths.some((item) => typeof item !== 'string')) {
        throw new Error('Invalid file list');
      }
      return importAndRefresh(event, watcher, sourcePaths as string[], validJobId);
    }
  );

  ipcMain.handle('matter:list-files', async (_event, folderPath: string) => {
    return listMatterFiles(folderPath);
  });

  ipcMain.handle(
    'matter:get-file-url',
    async (_event, folderPath: string, relativePath: string) => {
      return getMatterFileUrl(folderPath, relativePath);
    }
  );

  ipcMain.handle(
    'matter:read-file-bytes',
    async (_event, folderPath: string, relativePath: string) => {
      return readMatterFileBytes(folderPath, relativePath);
    }
  );

  ipcMain.handle(
    'matter:read-docx-html',
    async (_event, folderPath: string, relativePath: string) => {
      return readMatterDocxHtml(folderPath, relativePath);
    }
  );

  ipcMain.handle(
    'matter:read-text-file',
    async (_event, folderPath: string, relativePath: string) => {
      return readMatterTextFile(folderPath, relativePath);
    }
  );

  ipcMain.handle(
    'matter:open-in-external-app',
    async (_event, folderPath: string, relativePath: string) => {
      return openMatterFileExternal(folderPath, relativePath);
    }
  );

  ipcMain.handle(
    'matter:list-annotations',
    async (_event, folderPath: string, documentFilter?: string) => {
      const store = new AnnotationStore(folderPath);
      return store.listAnnotations(documentFilter);
    }
  );

  ipcMain.handle('matter:get-annotation', async (_event, folderPath: string, id: string) => {
    const store = new AnnotationStore(folderPath);
    return store.getAnnotation(id);
  });

  ipcMain.handle(
    'matter:create-annotation',
    async (_event, folderPath: string, input: CreateAnnotationPayload) => {
      const store = new AnnotationStore(folderPath);
      return store.createAnnotation(input);
    }
  );

  ipcMain.handle(
    'matter:reply-annotation',
    async (_event, folderPath: string, id: string, reply: AddAnnotationReplyPayload) => {
      const store = new AnnotationStore(folderPath);
      return store.addReply(id, reply);
    }
  );

  ipcMain.handle(
    'matter:resolve-annotation',
    async (_event, folderPath: string, id: string, resolvedBy: string) => {
      const store = new AnnotationStore(folderPath);
      return store.resolveAnnotation(id, resolvedBy);
    }
  );

  ipcMain.handle('matter:reopen-annotation', async (_event, folderPath: string, id: string) => {
    const store = new AnnotationStore(folderPath);
    return store.reopenAnnotation(id);
  });

  ipcMain.handle(
    'matter:get-file-sha256',
    async (_event, folderPath: string, relativePath: string) => {
      return computeMatterFileSha256(folderPath, relativePath);
    }
  );

  /**
   * The history calls take no folder from the page: each one works on the matter that this
   * window has open, so a page cannot read or restore the files of another folder.
   */
  const requireOpenHistory = (event: IpcMainInvokeEvent): MatterHistoryHandle => {
    const watcher = watchersBySender.get(event.sender.id);
    if (!watcher) {
      throw new HistoryError('Open a matter to see the history of its files.');
    }
    return watcher.history;
  };

  ipcMain.handle(
    'history:list',
    async (event, relativePath: unknown): Promise<HistoryVersion[]> => {
      const history = requireOpenHistory(event);
      return plainHistoryErrors(async () => {
        await history.ready;
        return history.engine.listFileHistory(relativePath as string);
      });
    }
  );

  ipcMain.handle(
    'history:read-version',
    async (event, versionId: unknown, relativePath: unknown): Promise<Uint8Array> => {
      const history = requireOpenHistory(event);
      return plainHistoryErrors(() =>
        history.engine.readFileVersion(versionId as string, relativePath as string)
      );
    }
  );

  ipcMain.handle(
    'history:restore',
    async (event, versionId: unknown, relativePath: unknown): Promise<HistoryRestoreResult> => {
      const history = requireOpenHistory(event);
      return plainHistoryErrors(async () => {
        await history.ready;
        return history.engine.restoreFileVersion(versionId as string, relativePath as string);
      });
    }
  );

  ipcMain.handle('history:stats', async (event): Promise<HistoryStats> => {
    const history = requireOpenHistory(event);
    return plainHistoryErrors(() => history.engine.getHistoryStats());
  });

  ipcMain.handle(
    'history:snapshot',
    async (event, input: unknown): Promise<HistorySnapshotResult> => {
      const history = requireOpenHistory(event);
      const request = (input ?? {}) as { kind?: unknown; files?: unknown; count?: unknown };
      const kind = PAGE_SNAPSHOT_KINDS.find((candidate) => candidate === request.kind);
      if (!kind) {
        throw new HistoryError('This kind of version cannot be kept from here.');
      }
      if (
        request.files !== undefined &&
        (!Array.isArray(request.files) || request.files.some((file) => typeof file !== 'string'))
      ) {
        throw new HistoryError('Invalid file list');
      }
      if (request.count !== undefined && typeof request.count !== 'number') {
        throw new HistoryError('Invalid count');
      }
      return plainHistoryErrors(async () => {
        await history.ready;
        return history.engine.takeSnapshot({
          kind,
          files: request.files as string[] | undefined,
          count: request.count as number | undefined,
        });
      });
    }
  );

  /**
   * The review calls take no folder from the page, as the history calls: each one works on a
   * Word file of the matter that this window has open.
   */
  const requireOpenReview = (event: IpcMainInvokeEvent): ActiveWatcher => {
    const watcher = watchersBySender.get(event.sender.id);
    if (!watcher) {
      throw new DocxReviewError('Open a matter to review its documents.');
    }
    return watcher;
  };

  ipcMain.handle(
    'docx:read-redline',
    async (event, relativePath: unknown): Promise<DocxRedline> => {
      const watcher = requireOpenReview(event);
      return readDocxRedline(watcher.folderPath, parseDocxPath(relativePath));
    }
  );

  for (const mode of ['accept', 'reject'] as const) {
    ipcMain.handle(
      `docx:${mode}-changes`,
      async (
        event,
        relativePath: unknown,
        revisionIds: unknown,
        options?: unknown
      ): Promise<DocxReviewOutcome> => {
        const watcher = requireOpenReview(event);
        const request = {
          relativePath: parseDocxPath(relativePath),
          revisionIds: parseRevisionIds(revisionIds),
          options: parseReviewOptions(options),
        };
        await watcher.history.ready;
        return resolveDocxChanges({
          ...request,
          mode,
          matterFolder: watcher.folderPath,
          history: watcher.history.engine,
          onHistoryError: (error) => log.error('[history]', error),
        });
      }
    );
  }

  ipcMain.handle('basis:read', (event): Promise<MatterBasis> =>
    new BasisStore(requireOpenReview(event).folderPath).read()
  );

  ipcMain.handle('basis:mark-source', (event, relativePath: unknown): Promise<MatterBasis> => {
    const store = new BasisStore(requireOpenReview(event).folderPath);
    return relativePath === null ? store.clearSource() : store.markSource(relativePath);
  });

  ipcMain.handle('basis:save-choice', (event, choice: unknown): Promise<MatterBasis> =>
    new BasisStore(requireOpenReview(event).folderPath).saveChoice(choice)
  );

  ipcMain.handle(
    'basis:remove-choice',
    (event, document: unknown, key: unknown): Promise<MatterBasis> =>
      new BasisStore(requireOpenReview(event).folderPath).removeChoice(document, key)
  );

  ipcMain.handle(
    'basis:save-answer',
    async (event, folderPath: unknown, answer: unknown): Promise<MatterBasis> => {
      const open = requireOpenReview(event);
      if (open.folderPath !== folderPath) throw new Error('This matter is not open any more.');
      return new BasisStore(open.folderPath).saveAnswer(answer);
    }
  );

  ipcMain.handle(
    'basis:write-table',
    async (event, claimsPath: unknown, docx: unknown): Promise<string> => {
      const watcher = requireOpenReview(event);
      const tablePath = await writeBasisTable(watcher.folderPath, claimsPath, docx);
      await pushImportRefresh(event, watcher, false);
      return tablePath;
    }
  );

  ipcMain.handle(
    'filing:check-gate',
    async (event, relativePaths: unknown): Promise<FilingGateResult> => {
      const watcher = requireOpenReview(event);
      return checkMatterFilingGate(watcher.folderPath, parseFilingPaths(relativePaths));
    }
  );

  ipcMain.handle(
    'filing:make-pair',
    async (
      event,
      relativePath: unknown,
      baselineVersionId: unknown
    ): Promise<MakeFilingPairOutcome> => {
      const watcher = requireOpenReview(event);
      const docxPath = parseDocxPath(relativePath);
      const baselineId = parseFilingBaselineId(baselineVersionId);
      await watcher.history.ready;
      const outcome = await makeMatterFilingPair({
        matterFolder: watcher.folderPath,
        relativePath: docxPath,
        baselineVersionId: baselineId,
        history: watcher.history.engine,
        onHistoryError: (error) => log.error('[history]', error),
      });
      if (outcome.ok) {
        await pushImportRefresh(event, watcher, false).catch(() => undefined);
      }
      return outcome;
    }
  );

  ipcMain.handle(
    'filing:verify-pdfs',
    async (event, input: unknown): Promise<FilingPdfVerifyOutcome> => {
      const watcher = requireOpenReview(event);
      const request = parseVerifyPdfsRequest(input);
      return verifyMatterFilingPdfs({
        ...request,
        matterFolder: watcher.folderPath,
      });
    }
  );

  ipcMain.handle(
    'views:keep',
    async (event, name: unknown): Promise<{ ok: true; name: string }> => {
      const watcher = requireOpenReview(event);
      if (typeof name !== 'string' || !name.trim()) {
        throw new Error('Choose a view to keep.');
      }
      const result = await keepMatterView({
        matterFolder: watcher.folderPath,
        name: name.trim(),
      });
      return { ok: true, name: result.name };
    }
  );

  ipcMain.handle('views:list-kept', async (): Promise<string[]> => {
    return listKeptViewNames();
  });

  ipcMain.handle('darkline:status', async (): Promise<DarklineDetectionResult> => {
    return detectDarkline();
  });

  ipcMain.handle(
    'darkline:ocr-page',
    async (event, input: unknown): Promise<DarklineOcrPageResult> => {
      const watcher = requireOpenReview(event);
      const { relativePath, pageNumber } = parseDarklineOcrRequest(input);
      return darklineOcrCache.ocrPage(watcher.folderPath, relativePath, pageNumber);
    }
  );

  ipcMain.handle(
    'darkline:diff-pdf',
    async (event, input: unknown): Promise<DarklineDiffResult> => {
      const watcher = requireOpenReview(event);
      const { versionId, relativePath } = parseDarklineDiffPdfRequest(input);
      let beforePdfBytes: Uint8Array;
      try {
        await watcher.history.ready;
        beforePdfBytes = await watcher.history.engine.readFileVersion(versionId, relativePath);
      } catch (error) {
        return {
          available: false,
          fallbackReason: 'command-failed',
          expectedSchema: DARKLINE_SCHEMAS.diff,
          message:
            error instanceof Error ? error.message : 'Historical PDF version could not be read.',
        };
      }
      try {
        return await diffPdfBytesWithCurrentDarkline(
          watcher.folderPath,
          relativePath,
          beforePdfBytes
        );
      } catch (error) {
        if (error instanceof DarklineConfinementError) {
          if (error.message.startsWith('Target PDF does not exist inside matter folder:')) {
            return {
              available: false,
              fallbackReason: 'command-failed',
              expectedSchema: DARKLINE_SCHEMAS.diff,
              message: error.message,
            };
          }
          throw error;
        }
        return {
          available: false,
          fallbackReason: 'command-failed',
          expectedSchema: DARKLINE_SCHEMAS.diff,
          message: error instanceof Error ? error.message : 'Darkline PDF diff failed.',
        };
      }
    }
  );
}
