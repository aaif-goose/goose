import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  Circle,
  CircleCheck,
  CircleDot,
  CircleOff,
  Pencil,
  Plus,
  Search,
  SquarePen,
  Trash2,
  X,
} from 'lucide-react';
import type { Job, JobState, PersonJobState } from '@patbeam/craft';
import type { SessionListItem } from '../../acp/sessions';
import { AppEvents } from '../../constants/events';
import { cn } from '../../utils';
import { formatCompactRelativeTime } from './chatSidebarState';

export interface ChatSessionMeta {
  title?: string;
  updatedAt?: string;
}

type StreamState = 'idle' | 'loading' | 'streaming' | 'error';

export interface ChatSidebarProps {
  matterName: string;
  jobs: readonly Job[];
  activeJobId: string | null;
  activeChatId: string | undefined;
  jobStates: Record<string, PersonJobState>;
  sessionMetaById: Record<string, ChatSessionMeta>;
  open: boolean;
  hidden?: boolean;
  onClose: () => void;
  onSelectChat: (jobId: string, chatId: string) => void;
  onNewChat: (jobId: string) => void;
  onRenameChat: (chatId: string, newTitle: string) => Promise<void>;
  onRemoveChat: (jobId: string, chatId: string) => Promise<void>;
  onCreateJob?: (title: string) => Promise<Job | null>;
}

function JobStateIndicator({ state }: { state: JobState }) {
  const className = 'h-3 w-3 flex-none';
  switch (state) {
    case 'done':
      return <CircleCheck className={cn(className, 'text-text-success')} />;
    case 'in_progress':
      return <CircleDot className={cn(className, 'text-text-info')} />;
    case 'cancelled':
      return <CircleOff className={cn(className, 'text-text-tertiary')} />;
    case 'to_do':
    default:
      return <Circle className={cn(className, 'text-text-tertiary')} />;
  }
}

export function sessionMetaFromListItem(item: SessionListItem): ChatSessionMeta {
  return {
    title: item.name || undefined,
    updatedAt: item.lastMessageAt || item.updatedAt || item.createdAt || undefined,
  };
}

/**
 * Collapsible, resizable chat sidebar inspired by T3 Code's thread sidebar.
 * Groups chats under their Job folders for the open matter, with live search,
 * streaming/unread indicators, inline rename, and one-click new chat.
 */
export const ChatSidebar: React.FC<ChatSidebarProps> = ({
  matterName,
  jobs,
  activeJobId,
  activeChatId,
  jobStates,
  sessionMetaById,
  open,
  hidden = false,
  onClose,
  onSelectChat,
  onNewChat,
  onRenameChat,
  onRemoveChat,
  onCreateJob,
}) => {
  const [searchQuery, setSearchQuery] = useState('');
  const [collapsedJobIds, setCollapsedJobIds] = useState<ReadonlySet<string>>(() => new Set());
  const [renamingChatId, setRenamingChatId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState('');
  const [creatingJob, setCreatingJob] = useState(false);
  const [newJobTitle, setNewJobTitle] = useState('');
  const [streamStates, setStreamStates] = useState<Record<string, StreamState>>({});
  const [unreadChatIds, setUnreadChatIds] = useState<ReadonlySet<string>>(() => new Set());
  const searchInputRef = useRef<HTMLInputElement>(null);
  const activeChatIdRef = useRef(activeChatId);
  activeChatIdRef.current = activeChatId;
  const previousStreamStatesRef = useRef<Record<string, StreamState>>({});

  useEffect(() => {
    const handleStatusUpdate = (event: Event) => {
      const detail = (
        event as CustomEvent<{ sessionId?: string; streamState?: StreamState }>
      ).detail;
      if (!detail?.sessionId || !detail.streamState) {
        return;
      }
      const { sessionId, streamState } = detail;
      const prev = previousStreamStatesRef.current[sessionId];
      previousStreamStatesRef.current[sessionId] = streamState;

      setStreamStates((current) =>
        current[sessionId] === streamState ? current : { ...current, [sessionId]: streamState }
      );

      if (
        prev === 'streaming' &&
        streamState === 'idle' &&
        activeChatIdRef.current !== sessionId
      ) {
        setUnreadChatIds((current) => {
          if (current.has(sessionId)) return current;
          const next = new Set(current);
          next.add(sessionId);
          return next;
        });
      }
    };

    window.addEventListener(AppEvents.SESSION_STATUS_UPDATE, handleStatusUpdate);
    return () => window.removeEventListener(AppEvents.SESSION_STATUS_UPDATE, handleStatusUpdate);
  }, []);

  useEffect(() => {
    if (!activeChatId) return;
    setUnreadChatIds((current) => {
      if (!current.has(activeChatId)) return current;
      const next = new Set(current);
      next.delete(activeChatId);
      return next;
    });
  }, [activeChatId]);

  const normalizedQuery = searchQuery.trim().toLowerCase();
  const isSearching = normalizedQuery.length > 0;

  const toggleJobCollapsed = (jobId: string) => {
    setCollapsedJobIds((prev) => {
      const next = new Set(prev);
      if (next.has(jobId)) {
        next.delete(jobId);
      } else {
        next.add(jobId);
      }
      return next;
    });
  };

  const startRename = (chatId: string, currentLabel: string) => {
    setRenamingChatId(chatId);
    setRenameDraft(currentLabel);
  };

  const commitRename = async (chatId: string) => {
    const trimmed = renameDraft.trim();
    setRenamingChatId(null);
    if (!trimmed) return;
    await onRenameChat(chatId, trimmed);
  };

  const handleCreateJobSubmit = async (event: React.FormEvent) => {
    event.preventDefault();
    const trimmed = newJobTitle.trim();
    if (!trimmed || !onCreateJob) return;
    setNewJobTitle('');
    setCreatingJob(false);
    await onCreateJob(trimmed);
  };

  const targetNewChatJobId = activeJobId ?? jobs[0]?.id ?? null;

  const jobSections = useMemo(() => {
    return jobs.map((job) => {
      const chats = jobStates[job.id]?.chats ?? [];
      const jobMatches = isSearching && job.title.toLowerCase().includes(normalizedQuery);
      const visibleChats = isSearching
        ? chats.filter((chatId, idx) => {
            if (jobMatches) return true;
            const title = sessionMetaById[chatId]?.title || `Chat ${chats.length - idx}`;
            return title.toLowerCase().includes(normalizedQuery);
          })
        : chats;
      return {
        job,
        allChats: chats,
        visibleChats,
        jobMatches,
      };
    });
  }, [jobs, jobStates, isSearching, normalizedQuery, sessionMetaById]);

  const totalMatches = useMemo(
    () =>
      jobSections.reduce(
        (sum, section) => sum + section.visibleChats.length + (section.jobMatches ? 1 : 0),
        0
      ),
    [jobSections]
  );

  if (!open || hidden) {
    return null;
  }

  return (
    <>
      {/* Backdrop for narrow viewports where the sidebar overlays the workspace */}
      <div
        aria-hidden="true"
        onClick={onClose}
        data-testid="chat-sidebar-backdrop"
        className="fixed inset-0 left-[44px] top-[44px] z-30 bg-black/20 md:hidden"
      />
      <aside
        aria-label="Chats"
        data-testid="chat-sidebar"
        className={cn(
          'flex min-h-0 flex-none flex-col border-r border-border-secondary bg-background-secondary/60 text-text-primary',
          'fixed bottom-0 left-[44px] top-[44px] z-40 w-[264px] max-w-[calc(100vw-56px)] bg-background-primary shadow-lg',
          'md:static md:z-auto md:w-[var(--workbench-chat-sidebar-width,248px)] md:max-w-[max(200px,35%)] md:bg-background-secondary/40 md:shadow-none'
        )}
      >
        {/* Sticky search + new chat header */}
        <div className="flex flex-none items-center gap-1 border-b border-border-secondary px-2 py-1.5">
          <label className="flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-lg bg-background-secondary px-2 text-text-tertiary focus-within:bg-background-primary focus-within:text-text-primary focus-within:ring-1 focus-within:ring-inset focus-within:ring-border-primary">
            <Search className="h-3.5 w-3.5 flex-none" />
            <input
              ref={searchInputRef}
              type="search"
              value={searchQuery}
              onChange={(event) => setSearchQuery(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Escape' && searchQuery) {
                  event.preventDefault();
                  setSearchQuery('');
                }
              }}
              placeholder="Search chats"
              aria-label="Search chats"
              data-testid="chat-sidebar-search"
              className="w-full min-w-0 bg-transparent text-xs text-text-primary placeholder:text-text-tertiary outline-none [&::-webkit-search-cancel-button]:hidden"
            />
            {isSearching && (
              <button
                type="button"
                onClick={() => {
                  setSearchQuery('');
                  searchInputRef.current?.focus();
                }}
                aria-label="Clear chat search"
                className="flex h-4 w-4 flex-none items-center justify-center rounded-full text-text-tertiary hover:bg-background-tertiary hover:text-text-primary"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </label>

          <button
            type="button"
            disabled={!targetNewChatJobId}
            onClick={() => {
              if (!targetNewChatJobId) return;
              onNewChat(targetNewChatJobId);
            }}
            aria-label="New chat"
            title="New chat"
            data-testid="chat-sidebar-new-chat"
            className="flex h-7 w-7 flex-none items-center justify-center rounded-lg text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary disabled:pointer-events-none disabled:opacity-40"
          >
            <SquarePen className="h-3.5 w-3.5" />
          </button>
        </div>

        {/* Jobs → Chats list */}
        <div className="min-h-0 flex-1 overflow-y-auto px-1.5 py-2">
          {isSearching && totalMatches === 0 ? (
            <p className="px-2 py-6 text-center text-xs text-text-tertiary">
              No chats matching &ldquo;{searchQuery.trim()}&rdquo;
            </p>
          ) : jobs.length === 0 ? (
            <p className="px-2 py-6 text-center text-xs text-text-tertiary">
              No jobs in {matterName} yet.
            </p>
          ) : (
            <ul role="list" className="flex flex-col gap-2">
              {jobSections.map(({ job, allChats, visibleChats, jobMatches }) => {
                if (isSearching && visibleChats.length === 0 && !jobMatches) {
                  return null;
                }
                const isCollapsed = !isSearching && collapsedJobIds.has(job.id);
                const isCurrentJob = job.id === activeJobId;
                const hasHiddenWorking =
                  isCollapsed && allChats.some((id) => streamStates[id] === 'streaming');
                const hasHiddenUnread =
                  isCollapsed &&
                  !hasHiddenWorking &&
                  allChats.some((id) => unreadChatIds.has(id));

                return (
                  <li key={job.id} className="list-none" data-testid={`sidebar-job-${job.id}`}>
                    <div className="group/job relative flex items-center">
                      <button
                        type="button"
                        onClick={() => toggleJobCollapsed(job.id)}
                        aria-expanded={!isCollapsed}
                        className={cn(
                          'flex h-7 w-full items-center gap-1.5 rounded-lg px-1.5 text-left text-xs font-medium transition-colors hover:bg-background-tertiary/70',
                          isCurrentJob ? 'text-text-primary' : 'text-text-secondary'
                        )}
                      >
                        <ChevronDown
                          className={cn(
                            'h-3 w-3 flex-none text-text-tertiary transition-transform',
                            isCollapsed && '-rotate-90'
                          )}
                        />
                        <JobStateIndicator state={job.state} />
                        <span className="min-w-0 flex-1 truncate">{job.title}</span>
                        {hasHiddenWorking && (
                          <span
                            aria-label="Working"
                            className="h-1.5 w-1.5 flex-none animate-pulse rounded-full bg-text-info"
                          />
                        )}
                        {hasHiddenUnread && (
                          <span
                            aria-label="Finished"
                            className="h-1.5 w-1.5 flex-none rounded-full bg-text-success"
                          />
                        )}
                        {isCollapsed && allChats.length > 0 && (
                          <span className="text-[11px] tabular-nums text-text-tertiary group-hover/job:invisible">
                            {allChats.length}
                          </span>
                        )}
                      </button>

                      <button
                        type="button"
                        onClick={() => {
                          if (isCollapsed) {
                            toggleJobCollapsed(job.id);
                          }
                          onNewChat(job.id);
                        }}
                        aria-label={`New chat in ${job.title}`}
                        title={`New chat in ${job.title}`}
                        data-testid={`sidebar-job-new-chat-${job.id}`}
                        className="absolute right-1 flex h-5 w-5 items-center justify-center rounded-md text-text-tertiary opacity-0 transition-opacity hover:bg-background-tertiary hover:text-text-primary group-hover/job:opacity-100 focus-visible:opacity-100"
                      >
                        <Plus className="h-3 w-3" />
                      </button>
                    </div>

                    {!isCollapsed && (
                      <ul role="list" className="mt-0.5 flex flex-col gap-0.5 pl-2">
                        {visibleChats.length === 0 ? (
                          <li className="list-none px-2.5 py-1 text-[11px] text-text-tertiary">
                            No chats yet
                          </li>
                        ) : (
                          visibleChats.map((chatId) => {
                            const originalIndex = allChats.indexOf(chatId);
                            const meta = sessionMetaById[chatId];
                            const label =
                              meta?.title ||
                              `Chat ${Math.max(1, allChats.length - Math.max(0, originalIndex))}`;
                            const timeLabel = formatCompactRelativeTime(meta?.updatedAt);
                            const isActive = isCurrentJob && chatId === activeChatId;
                            const streamState = streamStates[chatId] ?? 'idle';
                            const isWorking =
                              streamState === 'streaming' || streamState === 'loading';
                            const isError = streamState === 'error';
                            const isUnread = unreadChatIds.has(chatId) && !isActive;
                            const isRenaming = renamingChatId === chatId;

                            return (
                              <li key={chatId} className="group/chat relative list-none">
                                {isRenaming ? (
                                  <div className="flex items-center gap-1.5 rounded-lg bg-background-primary px-2 py-1 ring-1 ring-border-inverse">
                                    <input
                                      type="text"
                                      value={renameDraft}
                                      autoFocus
                                      aria-label="Rename chat"
                                      onChange={(event) => setRenameDraft(event.target.value)}
                                      onBlur={() => void commitRename(chatId)}
                                      onKeyDown={(event) => {
                                        if (event.key === 'Enter') {
                                          event.preventDefault();
                                          void commitRename(chatId);
                                        } else if (event.key === 'Escape') {
                                          event.preventDefault();
                                          setRenamingChatId(null);
                                        }
                                      }}
                                      className="w-full min-w-0 bg-transparent text-xs text-text-primary outline-none"
                                    />
                                  </div>
                                ) : (
                                  <>
                                    <button
                                      type="button"
                                      onClick={() => onSelectChat(job.id, chatId)}
                                      onDoubleClick={() => startRename(chatId, label)}
                                      aria-current={isActive ? 'page' : undefined}
                                      data-testid={`sidebar-chat-${chatId}`}
                                      className={cn(
                                        'flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors',
                                        isActive
                                          ? 'bg-background-tertiary font-medium text-text-primary'
                                          : 'text-text-secondary hover:bg-background-tertiary/60 hover:text-text-primary'
                                      )}
                                    >
                                      <span
                                        aria-label={
                                          isWorking
                                            ? 'Working'
                                            : isError
                                              ? 'Error'
                                              : isUnread
                                                ? 'Finished'
                                                : undefined
                                        }
                                        className={cn(
                                          'h-1.5 w-1.5 flex-none rounded-full',
                                          isWorking
                                            ? 'animate-pulse bg-text-info'
                                            : isError
                                              ? 'bg-text-danger'
                                              : isUnread
                                                ? 'bg-text-success'
                                                : isActive
                                                  ? 'bg-text-primary/50'
                                                  : 'border border-border-primary'
                                        )}
                                      />
                                      <span className="min-w-0 flex-1 truncate">{label}</span>
                                      {timeLabel && (
                                        <span className="flex-none text-[10px] tabular-nums text-text-tertiary group-hover/chat:invisible group-focus-within/chat:invisible">
                                          {timeLabel}
                                        </span>
                                      )}
                                    </button>

                                    <div className="absolute right-1 top-1/2 flex -translate-y-1/2 items-center gap-0.5 opacity-0 transition-opacity group-hover/chat:opacity-100 group-focus-within/chat:opacity-100">
                                      <button
                                        type="button"
                                        onClick={(event) => {
                                          event.stopPropagation();
                                          startRename(chatId, label);
                                        }}
                                        aria-label={`Rename ${label}`}
                                        title="Rename chat"
                                        className="flex h-5 w-5 items-center justify-center rounded-md bg-background-primary/90 text-text-tertiary hover:bg-background-primary hover:text-text-primary"
                                      >
                                        <Pencil className="h-3 w-3" />
                                      </button>
                                      <button
                                        type="button"
                                        onClick={(event) => {
                                          event.stopPropagation();
                                          void onRemoveChat(job.id, chatId);
                                        }}
                                        aria-label={`Remove ${label}`}
                                        title="Remove chat from job"
                                        className="flex h-5 w-5 items-center justify-center rounded-md bg-background-primary/90 text-text-tertiary hover:bg-background-primary hover:text-text-danger"
                                      >
                                        <Trash2 className="h-3 w-3" />
                                      </button>
                                    </div>
                                  </>
                                )}
                              </li>
                            );
                          })
                        )}
                      </ul>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        {/* Subtle footer: quick new job action */}
        {onCreateJob && (
          <div className="flex-none border-t border-border-secondary px-2 py-1.5">
            {creatingJob ? (
              <form onSubmit={handleCreateJobSubmit} className="flex items-center gap-1">
                <input
                  type="text"
                  value={newJobTitle}
                  autoFocus
                  onChange={(event) => setNewJobTitle(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Escape') {
                      setCreatingJob(false);
                      setNewJobTitle('');
                    }
                  }}
                  placeholder="New job title…"
                  aria-label="New job title"
                  className="min-w-0 flex-1 rounded-md border border-border-primary bg-background-primary px-2 py-1 text-xs text-text-primary placeholder:text-text-tertiary outline-none focus:border-border-inverse"
                />
                <button
                  type="submit"
                  disabled={!newJobTitle.trim()}
                  className="h-6 rounded-md bg-background-inverse px-2 text-[11px] font-medium text-text-inverse disabled:opacity-40"
                >
                  Add
                </button>
              </form>
            ) : (
              <button
                type="button"
                onClick={() => setCreatingJob(true)}
                data-testid="chat-sidebar-new-job"
                className="flex h-7 w-full items-center gap-1.5 rounded-lg px-2 text-xs font-medium text-text-tertiary transition-colors hover:bg-background-tertiary/70 hover:text-text-primary"
              >
                <Plus className="h-3.5 w-3.5" />
                <span>New job</span>
              </button>
            )}
          </div>
        )}
      </aside>
    </>
  );
};
