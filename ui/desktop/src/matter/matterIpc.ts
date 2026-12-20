import {
  BrowserWindow,
  app,
  dialog,
  ipcMain,
  type IpcMainInvokeEvent,
  type OpenDialogOptions,
} from 'electron';
import path from 'node:path';
import type { Arrangement, JobState, PersonJobState } from '@patbeam/craft';
import { DEFAULT_JOB_TITLE, MatterStore, isMatterFolder, readMatterFile } from './matterStore';
import { AnnotationStore, computeMatterFileSha256 } from './annotationStore';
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
import type {
  AddAnnotationReplyPayload,
  CreateAnnotationPayload,
  CreateJobPayload,
  InitMatterPayload,
  MatterAnnotationsChangedEvent,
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
}

export function registerMatterIpcHandlers(): void {
  if (registered) {
    return;
  }
  registered = true;

  const personStore = new PersonStore(app.getPath('userData'));
  const watchersBySender = new Map<number, ActiveWatcher>();

  const stopWatcherForSender = (senderId: number): void => {
    const existing = watchersBySender.get(senderId);
    if (!existing) {
      return;
    }
    existing.disposeMetadata();
    existing.disposeFiles();
    existing.disposeAnnotations();
    existing.annotationStore.dispose();
    existing.store.dispose();
    watchersBySender.delete(senderId);
  };

  const watchForSender = (event: IpcMainInvokeEvent, store: MatterStore): void => {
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

    watchersBySender.set(senderId, {
      folderPath: store.folderPath,
      store,
      annotationStore,
      disposeMetadata,
      disposeFiles,
      disposeAnnotations,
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
      candidateJobId && jobs.some((job) => job.id === candidateJobId)
        ? candidateJobId
        : jobs[0].id;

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

    watchForSender(event, store);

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
}
