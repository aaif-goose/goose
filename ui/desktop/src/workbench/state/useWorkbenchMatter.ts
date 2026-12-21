import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  DEFAULT_ARRANGEMENT,
  type Arrangement,
  type Job,
  type JobState,
  type Matter,
  type PersonJobState,
  type RecentMatterEntry,
} from '@patbeam/craft';
import { acpListRecentSessions, type SessionListItem } from '../../acp/sessions';
import { groupSessionsByProject, type ProjectGroup } from '../../utils/projectSessions';
import type { MatterElectronAPI, OpenedMatterPayload } from '../../matter/types';

export interface PendingMatterFolder {
  folderPath: string;
  suggestedName: string;
}

export interface WorkbenchMatterState {
  isLoading: boolean;
  folderPath: string | null;
  matter: Matter | null;
  jobs: Job[];
  activeJobId: string | null;
  activeJob: Job | null;
  jobStates: Record<string, PersonJobState>;
  activeJobState: PersonJobState;
  arrangement: Arrangement;
  recentMatters: RecentMatterEntry[];
  discoveredFolders: ProjectGroup[];
  pendingFolder: PendingMatterFolder | null;
  error: string | null;
  chooseFolderAndOpen: () => Promise<void>;
  openFolderPath: (folderPath: string) => Promise<void>;
  confirmInitMatter: (folderPath: string, name?: string) => Promise<void>;
  cancelInitMatter: () => void;
  selectJob: (jobId: string) => Promise<void>;
  createJob: (title: string) => Promise<Job | null>;
  renameJob: (jobId: string, newTitle: string) => Promise<Job | null>;
  updateJobState: (jobId: string, state: JobState) => Promise<Job | null>;
  recordJobChat: (sessionId: string) => Promise<void>;
  selectJobChat: (chatId: string | undefined) => Promise<void>;
  updateArrangement: (updater: Arrangement | ((prev: Arrangement) => Arrangement)) => void;
  refreshRecent: () => Promise<void>;
}

const EMPTY_JOB_STATE: PersonJobState = { chats: [] };
const ARRANGEMENT_SAVE_DEBOUNCE_MS = 250;

function getMatterApi(): MatterElectronAPI | null {
  return window.electron?.matter ?? null;
}

function folderBasename(folderPath: string): string {
  const cleaned = folderPath.replace(/[\\/]+$/, '');
  const parts = cleaned.split(/[\\/]+/);
  return parts[parts.length - 1] || folderPath;
}

export function useWorkbenchMatter(): WorkbenchMatterState {
  const [isLoading, setIsLoading] = useState(true);
  const [folderPath, setFolderPath] = useState<string | null>(null);
  const [matter, setMatter] = useState<Matter | null>(null);
  const [jobs, setJobs] = useState<Job[]>([]);
  const [activeJobId, setActiveJobId] = useState<string | null>(null);
  const [jobStates, setJobStates] = useState<Record<string, PersonJobState>>({});
  const [recentMatters, setRecentMatters] = useState<RecentMatterEntry[]>([]);
  const [recentSessions, setRecentSessions] = useState<SessionListItem[]>([]);
  const [pendingFolder, setPendingFolder] = useState<PendingMatterFolder | null>(null);
  const [error, setError] = useState<string | null>(null);

  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const activeJobIdRef = useRef<string | null>(null);
  const matterRef = useRef<Matter | null>(null);
  const folderPathRef = useRef<string | null>(null);

  activeJobIdRef.current = activeJobId;
  matterRef.current = matter;
  folderPathRef.current = folderPath;

  const refreshRecent = useCallback(async () => {
    const api = getMatterApi();
    if (!api) {
      return;
    }
    try {
      const recentFile = await api.listRecent();
      setRecentMatters(recentFile.matters);
    } catch (err) {
      console.error('Failed to load recent matters:', err);
    }
  }, []);

  const applyOpenedMatter = useCallback(
    async (opened: OpenedMatterPayload) => {
      setFolderPath(opened.folderPath);
      setMatter(opened.matter);
      setJobs(opened.jobs);
      setActiveJobId(opened.activeJobId);
      setJobStates(opened.jobStates);
      setPendingFolder(null);
      setError(null);
      await refreshRecent();
    },
    [refreshRecent]
  );

  const openFolderPath = useCallback(
    async (targetPath: string) => {
      const api = getMatterApi();
      if (!api || !targetPath.trim()) {
        return;
      }
      setError(null);
      try {
        const check = await api.checkFolder(targetPath);
        if (check.isMatter) {
          const opened = await api.openMatter(check.folderPath);
          if (opened) {
            await applyOpenedMatter(opened);
            return;
          }
        }
        setPendingFolder({
          folderPath: check.folderPath,
          suggestedName: folderBasename(check.folderPath),
        });
      } catch (err) {
        console.error('Failed to open folder:', err);
        setError(err instanceof Error ? err.message : 'Unable to open folder');
      }
    },
    [applyOpenedMatter]
  );

  const chooseFolderAndOpen = useCallback(async () => {
    if (typeof window.electron?.directoryChooser !== 'function') {
      return;
    }
    try {
      const result = await window.electron.directoryChooser();
      if (result.canceled || !result.filePaths || result.filePaths.length === 0) {
        return;
      }
      await openFolderPath(result.filePaths[0]);
    } catch (err) {
      console.error('Failed to choose folder:', err);
      setError(err instanceof Error ? err.message : 'Unable to choose folder');
    }
  }, [openFolderPath]);

  const confirmInitMatter = useCallback(
    async (targetPath: string, name?: string) => {
      const api = getMatterApi();
      if (!api) {
        return;
      }
      setError(null);
      try {
        const opened = await api.initMatter(targetPath, name ? { name } : undefined);
        await applyOpenedMatter(opened);
      } catch (err) {
        console.error('Failed to initialize matter:', err);
        setError(err instanceof Error ? err.message : 'Unable to create matter');
      }
    },
    [applyOpenedMatter]
  );

  const cancelInitMatter = useCallback(() => {
    setPendingFolder(null);
  }, []);

  // Restore last opened matter on startup and load discovered project folders
  useEffect(() => {
    let active = true;

    const initialize = async () => {
      const api = getMatterApi();
      try {
        acpListRecentSessions(25)
          .then((sessions) => {
            if (active) {
              setRecentSessions(sessions);
            }
          })
          .catch(() => {});

        if (!api) {
          if (active) {
            setIsLoading(false);
          }
          return;
        }

        const recentFile = await api.listRecent();
        if (!active) {
          return;
        }
        setRecentMatters(recentFile.matters);

        const candidatePath = recentFile.lastMatterPath ?? recentFile.matters[0]?.folderPath;
        if (candidatePath) {
          const check = await api.checkFolder(candidatePath);
          if (active && check.isMatter) {
            const opened = await api.openMatter(check.folderPath);
            if (active && opened) {
              setFolderPath(opened.folderPath);
              setMatter(opened.matter);
              setJobs(opened.jobs);
              setActiveJobId(opened.activeJobId);
              setJobStates(opened.jobStates);
            }
          }
        }
      } catch (err) {
        console.error('Failed to restore last matter:', err);
      } finally {
        if (active) {
          setIsLoading(false);
        }
      }
    };

    void initialize();
    return () => {
      active = false;
      if (saveTimerRef.current) {
        clearTimeout(saveTimerRef.current);
      }
    };
  }, []);

  // Subscribe to external matter/job changes from fs.watch
  useEffect(() => {
    const api = getMatterApi();
    if (!api) {
      return undefined;
    }

    return api.onMatterChanged((event) => {
      if (!folderPathRef.current || event.folderPath !== folderPathRef.current) {
        return;
      }
      if (event.matter) {
        setMatter(event.matter);
      }
      setJobs(event.jobs);

      const currentJobId = activeJobIdRef.current;
      if (
        event.jobs.length > 0 &&
        (!currentJobId || !event.jobs.some((job) => job.id === currentJobId))
      ) {
        setActiveJobId(event.jobs[0].id);
      }

      const currentMatter = event.matter ?? matterRef.current;
      if (currentMatter) {
        void Promise.all(
          event.jobs.map(async (job): Promise<[string, PersonJobState]> => [
            job.id,
            await api.getPersonJobState(currentMatter.id, job.id),
          ])
        )
          .then((entries) => {
            setJobStates(Object.fromEntries(entries));
          })
          .catch(() => {});
      }
    });
  }, []);

  const selectJob = useCallback(async (jobId: string) => {
    const api = getMatterApi();
    const currentFolder = folderPathRef.current;
    const currentMatter = matterRef.current;
    setActiveJobId(jobId);

    if (!api || !currentFolder || !currentMatter) {
      return;
    }
    try {
      await api.setLastJob(currentFolder, jobId);
      const state = await api.getPersonJobState(currentMatter.id, jobId);
      setJobStates((prev) => ({ ...prev, [jobId]: state }));
    } catch (err) {
      console.error('Failed to switch job:', err);
    }
  }, []);

  const createJob = useCallback(async (title: string): Promise<Job | null> => {
    const api = getMatterApi();
    const currentFolder = folderPathRef.current;
    const currentMatter = matterRef.current;
    const trimmed = title.trim();
    if (!api || !currentFolder || !currentMatter || !trimmed) {
      return null;
    }
    try {
      const created = await api.createJob(currentFolder, {
        title: trimmed,
        state: 'in_progress',
      });
      setJobs((prev) => (prev.some((j) => j.id === created.id) ? prev : [...prev, created]));
      setJobStates((prev) => ({ ...prev, [created.id]: prev[created.id] ?? EMPTY_JOB_STATE }));
      setActiveJobId(created.id);
      await api.setLastJob(currentFolder, created.id);
      return created;
    } catch (err) {
      console.error('Failed to create job:', err);
      setError(err instanceof Error ? err.message : 'Unable to create job');
      return null;
    }
  }, []);

  const renameJob = useCallback(async (jobId: string, newTitle: string): Promise<Job | null> => {
    const api = getMatterApi();
    const currentFolder = folderPathRef.current;
    const trimmed = newTitle.trim();
    if (!api || !currentFolder || !trimmed) {
      return null;
    }
    try {
      const updated = await api.renameJob(currentFolder, jobId, trimmed);
      setJobs((prev) => prev.map((job) => (job.id === updated.id ? updated : job)));
      return updated;
    } catch (err) {
      console.error('Failed to rename job:', err);
      return null;
    }
  }, []);

  const updateJobState = useCallback(async (jobId: string, state: JobState): Promise<Job | null> => {
    const api = getMatterApi();
    const currentFolder = folderPathRef.current;
    if (!api || !currentFolder) {
      return null;
    }
    try {
      const updated = await api.updateJobState(currentFolder, jobId, state);
      setJobs((prev) => prev.map((job) => (job.id === updated.id ? updated : job)));
      return updated;
    } catch (err) {
      console.error('Failed to update job state:', err);
      return null;
    }
  }, []);

  const recordJobChat = useCallback(async (sessionId: string) => {
    const api = getMatterApi();
    const currentMatter = matterRef.current;
    const currentJobId = activeJobIdRef.current;
    if (!api || !currentMatter || !currentJobId) {
      return;
    }
    try {
      const updated = await api.addJobChat(currentMatter.id, currentJobId, sessionId, true);
      setJobStates((prev) => ({ ...prev, [currentJobId]: updated }));
    } catch (err) {
      console.error('Failed to record chat on job:', err);
    }
  }, []);

  const selectJobChat = useCallback(async (chatId: string | undefined) => {
    const api = getMatterApi();
    const currentMatter = matterRef.current;
    const currentJobId = activeJobIdRef.current;
    if (!currentJobId) {
      return;
    }

    setJobStates((prev) => {
      const current = prev[currentJobId] ?? EMPTY_JOB_STATE;
      const chats =
        chatId && !current.chats.includes(chatId) ? [chatId, ...current.chats] : current.chats;
      return {
        ...prev,
        [currentJobId]: {
          ...current,
          chats,
          activeChatId: chatId,
        },
      };
    });

    if (!api || !currentMatter) {
      return;
    }
    try {
      const updated = await api.setActiveJobChat(currentMatter.id, currentJobId, chatId);
      setJobStates((prev) => ({ ...prev, [currentJobId]: updated }));
    } catch (err) {
      console.error('Failed to set active chat on job:', err);
    }
  }, []);

  const updateArrangement = useCallback(
    (updater: Arrangement | ((prev: Arrangement) => Arrangement)) => {
      const currentMatter = matterRef.current;
      const currentJobId = activeJobIdRef.current;

      setJobStates((prev) => {
        if (!currentJobId) {
          return prev;
        }
        const current = prev[currentJobId] ?? EMPTY_JOB_STATE;
        const base = current.arrangement ?? DEFAULT_ARRANGEMENT;
        const nextArrangement = typeof updater === 'function' ? updater(base) : updater;

        if (currentMatter) {
          if (saveTimerRef.current) {
            clearTimeout(saveTimerRef.current);
          }
          const matterId = currentMatter.id;
          const jobId = currentJobId;
          saveTimerRef.current = setTimeout(() => {
            saveTimerRef.current = null;
            const api = getMatterApi();
            if (api) {
              void api.saveArrangement(matterId, jobId, nextArrangement).catch((err) => {
                console.error('Failed to persist arrangement:', err);
              });
            }
          }, ARRANGEMENT_SAVE_DEBOUNCE_MS);
        }

        return {
          ...prev,
          [currentJobId]: {
            ...current,
            arrangement: nextArrangement,
          },
        };
      });
    },
    []
  );

  const activeJob = useMemo(
    () => (activeJobId ? jobs.find((job) => job.id === activeJobId) ?? null : null),
    [jobs, activeJobId]
  );

  const activeJobState = useMemo(
    () => (activeJobId ? jobStates[activeJobId] ?? EMPTY_JOB_STATE : EMPTY_JOB_STATE),
    [jobStates, activeJobId]
  );

  const arrangement = activeJobState.arrangement ?? DEFAULT_ARRANGEMENT;

  const discoveredFolders = useMemo(() => {
    const knownPaths = new Set(recentMatters.map((entry) => entry.folderPath));
    return groupSessionsByProject(recentSessions).filter(
      (group) => group.path && !knownPaths.has(group.path)
    );
  }, [recentMatters, recentSessions]);

  return {
    isLoading,
    folderPath,
    matter,
    jobs,
    activeJobId,
    activeJob,
    jobStates,
    activeJobState,
    arrangement,
    recentMatters,
    discoveredFolders,
    pendingFolder,
    error,
    chooseFolderAndOpen,
    openFolderPath,
    confirmInitMatter,
    cancelInitMatter,
    selectJob,
    createJob,
    renameJob,
    updateJobState,
    recordJobChat,
    selectJobChat,
    updateArrangement,
    refreshRecent,
  };
}
