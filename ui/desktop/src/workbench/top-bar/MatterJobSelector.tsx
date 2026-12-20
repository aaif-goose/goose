import React, { useEffect, useRef, useState } from 'react';
import {
  Check,
  ChevronDown,
  Circle,
  CircleCheck,
  CircleDot,
  CircleOff,
  FolderOpen,
  Pencil,
  Plus,
} from 'lucide-react';
import {
  JOB_STATES,
  type Job,
  type JobState,
  type Matter,
  type PersonJobState,
  type RecentMatterEntry,
} from '@patbeam/craft';
import type { ProjectGroup } from '../../utils/projectSessions';
import { cn } from '../../utils';

interface MatterJobSelectorProps {
  matter: Matter | null;
  folderPath: string | null;
  jobs: Job[];
  activeJob: Job | null;
  jobStates: Record<string, PersonJobState>;
  recentMatters: RecentMatterEntry[];
  discoveredFolders: ProjectGroup[];
  onChooseFolder: () => void;
  onOpenFolderPath: (folderPath: string) => void;
  onSelectJob: (jobId: string) => void;
  onCreateJob: (title: string) => Promise<Job | null>;
  onRenameJob: (jobId: string, newTitle: string) => Promise<Job | null>;
  onUpdateJobState: (jobId: string, state: JobState) => Promise<Job | null>;
}

const JOB_STATE_LABELS: Record<JobState, string> = {
  to_do: 'To do',
  in_progress: 'In progress',
  done: 'Done',
  cancelled: 'Cancelled',
};

function JobStateIcon({ state, className }: { state: JobState; className?: string }) {
  switch (state) {
    case 'done':
      return <CircleCheck className={cn('h-3.5 w-3.5 text-text-success', className)} />;
    case 'in_progress':
      return <CircleDot className={cn('h-3.5 w-3.5 text-text-info', className)} />;
    case 'cancelled':
      return <CircleOff className={cn('h-3.5 w-3.5 text-text-tertiary', className)} />;
    case 'to_do':
    default:
      return <Circle className={cn('h-3.5 w-3.5 text-text-tertiary', className)} />;
  }
}

function nextJobState(current: JobState): JobState {
  const index = JOB_STATES.indexOf(current);
  return JOB_STATES[(index + 1) % JOB_STATES.length];
}

export const MatterJobSelector: React.FC<MatterJobSelectorProps> = ({
  matter,
  folderPath,
  jobs,
  activeJob,
  jobStates,
  recentMatters,
  discoveredFolders,
  onChooseFolder,
  onOpenFolderPath,
  onSelectJob,
  onCreateJob,
  onRenameJob,
  onUpdateJobState,
}) => {
  const [openMenu, setOpenMenu] = useState<'matter' | 'job' | null>(null);
  const [newJobTitle, setNewJobTitle] = useState('');
  const [isCreatingJob, setIsCreatingJob] = useState(false);
  const [editingJobId, setEditingJobId] = useState<string | null>(null);
  const [editingTitle, setEditingTitle] = useState('');
  const containerRef = useRef<HTMLDivElement>(null);
  const newJobInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!openMenu) {
      return undefined;
    }
    const handlePointerDown = (event: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(event.target as Node)) {
        setOpenMenu(null);
        setEditingJobId(null);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setOpenMenu(null);
        setEditingJobId(null);
      }
    };
    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [openMenu]);

  const handleCreateJobSubmit = async (event: React.FormEvent) => {
    event.preventDefault();
    const trimmed = newJobTitle.trim();
    if (!trimmed || isCreatingJob) {
      return;
    }
    setIsCreatingJob(true);
    try {
      const created = await onCreateJob(trimmed);
      if (created) {
        setNewJobTitle('');
        setOpenMenu(null);
      }
    } finally {
      setIsCreatingJob(false);
    }
  };

  const commitRename = async (jobId: string) => {
    const trimmed = editingTitle.trim();
    setEditingJobId(null);
    if (!trimmed) {
      return;
    }
    await onRenameJob(jobId, trimmed);
  };

  return (
    <div ref={containerRef} className="no-drag relative flex min-w-0 items-center gap-1 text-[13px]">
      {/* Matter trigger */}
      <button
        type="button"
        onClick={() => setOpenMenu((prev) => (prev === 'matter' ? null : 'matter'))}
        aria-haspopup="menu"
        aria-expanded={openMenu === 'matter'}
        className={cn(
          'inline-flex h-7 min-w-0 max-w-[160px] items-center gap-1 rounded-full px-2 font-medium transition-colors',
          matter
            ? 'text-text-secondary hover:bg-background-tertiary hover:text-text-primary'
            : 'text-text-primary hover:bg-background-tertiary',
          matter && activeJob && 'hidden sm:inline-flex'
        )}
        title={
          matter
            ? [matter.name, folderPath].filter(Boolean).join('\n')
            : (folderPath ?? 'Choose a matter folder')
        }
        data-testid="matter-selector-button"
      >
        <span className="truncate">{matter ? matter.name : 'Open matter'}</span>
        {!matter && <ChevronDown className="h-3.5 w-3.5 flex-none text-text-tertiary" />}
      </button>

      {/* Separator + Job trigger */}
      {matter && activeJob && (
        <>
          <span
            className="hidden flex-none select-none text-text-tertiary sm:inline"
            aria-hidden="true"
          >
            ›
          </span>
          <button
            type="button"
            onClick={() => setOpenMenu((prev) => (prev === 'job' ? null : 'job'))}
            aria-haspopup="menu"
            aria-expanded={openMenu === 'job'}
            className="inline-flex h-7 min-w-0 max-w-[220px] items-center gap-1 rounded-full px-2 font-medium text-text-primary hover:bg-background-tertiary transition-colors"
            title={`${activeJob.title}\nJobs of this matter`}
            data-testid="job-selector-button"
          >
            <span className="truncate">{activeJob.title}</span>
            <ChevronDown className="h-3.5 w-3.5 flex-none text-text-tertiary" />
          </button>
        </>
      )}

      {/* Matter menu popover */}
      {openMenu === 'matter' && (
        <div
          role="menu"
          className="absolute left-0 top-9 z-50 w-72 max-w-[calc(100vw-24px)] rounded-xl border border-border-primary bg-background-primary p-1.5 shadow-lg"
        >
          <div className="px-2.5 py-1.5 text-[11px] font-medium text-text-tertiary">Matters</div>

          <div className="max-h-64 overflow-y-auto">
            {recentMatters.length === 0 ? (
              <div className="px-2.5 py-2 text-xs text-text-tertiary">No recent matters yet.</div>
            ) : (
              recentMatters.map((entry) => {
                const isCurrent = entry.folderPath === folderPath;
                return (
                  <button
                    key={entry.folderPath}
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setOpenMenu(null);
                      onOpenFolderPath(entry.folderPath);
                    }}
                    className={cn(
                      'flex w-full items-start gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-background-secondary',
                      isCurrent && 'bg-background-secondary'
                    )}
                  >
                    <span className="mt-0.5 flex h-4 w-4 flex-none items-center justify-center">
                      {isCurrent ? (
                        <Check className="h-3.5 w-3.5 text-text-primary" />
                      ) : (
                        <FolderOpen className="h-3.5 w-3.5 text-text-tertiary" />
                      )}
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-[13px] font-medium text-text-primary">
                        {entry.name}
                      </span>
                      <span className="block truncate text-[11px] text-text-tertiary">
                        {entry.folderPath}
                      </span>
                    </span>
                  </button>
                );
              })
            )}

            {discoveredFolders.length > 0 && (
              <>
                <div className="mt-1.5 border-t border-border-secondary px-2.5 pb-1 pt-2 text-[11px] font-medium text-text-tertiary">
                  Folders with recent chats
                </div>
                {discoveredFolders.slice(0, 6).map((group) => (
                  <button
                    key={group.path}
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setOpenMenu(null);
                      onOpenFolderPath(group.path);
                    }}
                    className="flex w-full items-start gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-background-secondary"
                  >
                    <FolderOpen className="mt-0.5 h-3.5 w-3.5 flex-none text-text-tertiary" />
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-[13px] font-medium text-text-primary">
                        {group.label}
                      </span>
                      <span className="block truncate text-[11px] text-text-tertiary">
                        {group.path}
                      </span>
                    </span>
                  </button>
                ))}
              </>
            )}
          </div>

          <div className="mt-1 border-t border-border-secondary pt-1">
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setOpenMenu(null);
                onChooseFolder();
              }}
              className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] font-medium text-text-primary hover:bg-background-secondary transition-colors"
            >
              <FolderOpen className="h-3.5 w-3.5 text-text-secondary" />
              <span>Open folder…</span>
            </button>
          </div>
        </div>
      )}

      {/* Job menu popover */}
      {openMenu === 'job' && matter && (
        <div
          role="menu"
          className="absolute left-0 top-9 z-50 w-80 max-w-[calc(100vw-24px)] rounded-xl border border-border-primary bg-background-primary p-1.5 shadow-lg"
        >
          <div className="flex items-center justify-between px-2.5 py-1.5">
            <span className="text-[11px] font-medium text-text-tertiary">
              Jobs · {matter.name}
            </span>
            <button
              type="button"
              onClick={() => {
                setOpenMenu('matter');
              }}
              className="text-[11px] font-medium text-text-secondary hover:text-text-primary"
            >
              Switch matter
            </button>
          </div>

          <div className="max-h-64 overflow-y-auto space-y-0.5">
            {jobs.map((job) => {
              const isCurrent = job.id === activeJob?.id;
              const personState = jobStates[job.id];
              const chatCount = personState?.chats.length ?? 0;
              const docCount = job.documents.length;
              const isEditing = editingJobId === job.id;

              return (
                <div
                  key={job.id}
                  className={cn(
                    'group flex items-start gap-2 rounded-lg px-2 py-1.5 transition-colors hover:bg-background-secondary',
                    isCurrent && 'bg-background-secondary'
                  )}
                >
                  <button
                    type="button"
                    onClick={() => void onUpdateJobState(job.id, nextJobState(job.state))}
                    title={`State: ${JOB_STATE_LABELS[job.state]}. Click to cycle.`}
                    aria-label={`Change state of ${job.title}`}
                    className="mt-0.5 flex-none rounded-full p-0.5 hover:bg-background-tertiary"
                  >
                    <JobStateIcon state={job.state} />
                  </button>

                  {isEditing ? (
                    <input
                      type="text"
                      value={editingTitle}
                      autoFocus
                      onChange={(event) => setEditingTitle(event.target.value)}
                      onBlur={() => void commitRename(job.id)}
                      onKeyDown={(event) => {
                        if (event.key === 'Enter') {
                          event.preventDefault();
                          void commitRename(job.id);
                        } else if (event.key === 'Escape') {
                          event.preventDefault();
                          setEditingJobId(null);
                        }
                      }}
                      className="min-w-0 flex-1 rounded border border-border-inverse bg-background-primary px-1.5 py-0.5 text-[13px] text-text-primary outline-none"
                    />
                  ) : (
                    <button
                      type="button"
                      role="menuitem"
                      onClick={() => {
                        onSelectJob(job.id);
                        setOpenMenu(null);
                      }}
                      onDoubleClick={() => {
                        setEditingJobId(job.id);
                        setEditingTitle(job.title);
                      }}
                      className="min-w-0 flex-1 text-left"
                    >
                      <span className="block truncate text-[13px] font-medium text-text-primary">
                        {job.title}
                      </span>
                      <span className="block truncate text-[11px] text-text-tertiary">
                        {JOB_STATE_LABELS[job.state]} · {chatCount}{' '}
                        {chatCount === 1 ? 'chat' : 'chats'} · {docCount}{' '}
                        {docCount === 1 ? 'document' : 'documents'}
                      </span>
                    </button>
                  )}

                  {!isEditing && (
                    <button
                      type="button"
                      onClick={(event) => {
                        event.stopPropagation();
                        setEditingJobId(job.id);
                        setEditingTitle(job.title);
                      }}
                      title="Rename job"
                      aria-label={`Rename ${job.title}`}
                      className="mt-0.5 flex h-6 w-6 flex-none items-center justify-center rounded-full text-text-tertiary opacity-0 transition-opacity hover:bg-background-tertiary hover:text-text-primary group-hover:opacity-100 focus:opacity-100"
                    >
                      <Pencil className="h-3 w-3" />
                    </button>
                  )}
                </div>
              );
            })}
          </div>

          <form
            onSubmit={handleCreateJobSubmit}
            className="mt-1.5 flex items-center gap-1.5 border-t border-border-secondary pt-2 px-1"
          >
            <input
              ref={newJobInputRef}
              type="text"
              value={newJobTitle}
              onChange={(event) => setNewJobTitle(event.target.value)}
              placeholder="New job…"
              aria-label="New job title"
              className="min-w-0 flex-1 rounded-lg border border-border-primary bg-background-secondary px-2.5 py-1 text-xs text-text-primary placeholder:text-text-tertiary outline-none focus:border-border-inverse"
            />
            <button
              type="submit"
              disabled={!newJobTitle.trim() || isCreatingJob}
              className="inline-flex h-7 flex-none items-center gap-1 rounded-lg bg-background-inverse px-2.5 text-xs font-medium text-text-inverse hover:opacity-90 disabled:opacity-40 transition-opacity"
            >
              <Plus className="h-3.5 w-3.5" />
              <span>Add</span>
            </button>
          </form>
        </div>
      )}
    </div>
  );
};
