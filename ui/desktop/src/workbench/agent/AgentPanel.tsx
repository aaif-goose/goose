import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  File,
  FileImage,
  FilePlus2,
  FileText,
  FileType,
  History,
  PanelLeft,
  PanelRight,
  Plus,
  X,
} from 'lucide-react';
import type { AgentSide, Job, Matter, PersonJobState } from '@patbeam/craft';
import type { MatterFileEntry, MatterFileKind } from '../../matter/types';
import { AppEvents } from '../../constants/events';
import { createSession } from '../../sessions';
import { acpGetSessionListItem, acpListRecentSessions, type SessionListItem } from '../../acp/sessions';
import { formatAcpError } from '../../acp/errors';
import { toastError } from '../../toasts';
import { useConfig } from '../../components/ConfigContext';
import { useNavigation } from '../../hooks/useNavigation';
import { ChatState } from '../../types/chatState';
import type { UserInput } from '../../types/message';
import type { LiveVoiceController } from '../../liveVoice/useLiveVoice';
import ChatInput, { type ChatInputAttachment } from '../../components/ChatInput';
import type { SourceChip } from '../../components/workspace/extractMentionedFiles';
import type { AgentViewDescriptor } from '../views/agentViewExtractor';
import { ChatInputCard } from '../../components/ChatInputCard';
import { useAiProvider } from '../../components/onboarding/AiProviderContext';
import LoadingGoose from '../../components/LoadingGoose';
import { cn } from '../../utils';
import { ZoomButton } from '../panes/ZoomButton';
import { AgentChatSession } from './AgentChatSession';
import { NeedsProviderCard } from './NeedsProviderCard';

export interface ActiveWorkbenchSession {
  sessionId: string;
  initialMessage?: UserInput;
  noAutoSubmit?: boolean;
}

interface AgentPanelProps {
  matter: Matter;
  matterFolder: string;
  job: Job;
  jobState: PersonJobState;
  matterFiles?: readonly MatterFileEntry[];
  isSidePanel: boolean;
  agentSide: AgentSide;
  activeSessions: ActiveWorkbenchSession[];
  liveVoice: LiveVoiceController;
  onRecordJobChat: (sessionId: string) => Promise<void>;
  onSelectJobChat: (chatId: string | undefined) => Promise<void>;
  onRenameJob: (jobId: string, newTitle: string) => Promise<Job | null>;
  onSwapSide: () => void;
  onHidePanel: () => void;
  onOpenDocument?: (filePath: string, options?: { beside?: boolean }) => void;
  onOpenSourceChip?: (chip: SourceChip, options: { beside: boolean }) => void;
  onOpenView?: (view: AgentViewDescriptor, options?: { autoOpen?: boolean; beside?: boolean }) => void;
  onOpenFilesMenu?: () => void;
  /** Copies files from the computer into the matter folder and points this job to them. */
  onAddFiles?: () => void;
  /** `true` while an import runs. */
  addingFiles?: boolean;
  appendAttachment?: ChatInputAttachment | null;
  onAppendAttachmentConsumed?: () => void;
  /** True when the panel fills the workspace for now (the zoom). The documents stay mounted. */
  zoomed?: boolean;
  /** True when a zoomed document pane covers the panel. It stays mounted: a chat keeps its stream. */
  hidden?: boolean;
  /** The zoom button of the header. Absent: no button (a zoom would give the panel no more room). */
  onToggleZoom?: () => void;
  /** When true, the left chat sidebar is open beside the panel, so the header hides the redundant History popover button. */
  chatSidebarOpen?: boolean;
  /** Optional external chat titles owned by the shell so sidebar renames reflect immediately. */
  externalSessionTitles?: Record<string, string>;
  /** Notifies the shell when an active chat learns or updates its title. */
  onSessionTitleChange?: (sessionId: string, title: string) => void;
}

const MAX_FRESH_CHAT_CARDS = 8;

function formatCardSize(sizeBytes: number): string {
  if (sizeBytes < 1024) return `${sizeBytes} B`;
  if (sizeBytes < 1024 * 1024) return `${Math.round(sizeBytes / 1024)} KB`;
  return `${(sizeBytes / (1024 * 1024)).toFixed(1)} MB`;
}

function CardFileIcon({ kind }: { kind: MatterFileKind }) {
  const className = 'mt-0.5 h-3.5 w-3.5 flex-none text-text-tertiary';
  switch (kind) {
    case 'pdf':
    case 'markdown':
      return <FileText className={className} />;
    case 'docx':
      return <FileType className={className} />;
    case 'image':
      return <FileImage className={className} />;
    default:
      return <File className={className} />;
  }
}

function fileCardDetail(entry: MatterFileEntry): string {
  const lastSlash = entry.path.lastIndexOf('/');
  const folder = lastSlash > 0 ? entry.path.slice(0, lastSlash) : '';
  const size = formatCardSize(entry.sizeBytes);
  return folder ? `${folder} · ${size}` : size;
}

/**
 * The Workbench Agent home/panel.
 * Manages per-job private chats, creates ACP sessions scoped to the matter folder,
 * and keeps mounted chats alive when switching between jobs or chats.
 */
export const AgentPanel: React.FC<AgentPanelProps> = ({
  matter,
  matterFolder,
  job,
  jobState,
  matterFiles = [],
  isSidePanel,
  agentSide,
  activeSessions,
  liveVoice,
  onRecordJobChat,
  onSelectJobChat,
  onRenameJob,
  onSwapSide,
  onHidePanel,
  onOpenDocument,
  onOpenSourceChip,
  onOpenView,
  onOpenFilesMenu,
  onAddFiles,
  addingFiles = false,
  appendAttachment,
  onAppendAttachmentConsumed,
  zoomed = false,
  hidden = false,
  onToggleZoom,
  chatSidebarOpen = false,
  externalSessionTitles,
  onSessionTitleChange,
}) => {
  const { extensionsList } = useConfig();
  const setView = useNavigation();
  const aiProvider = useAiProvider();
  const [isCreatingChat, setIsCreatingChat] = useState(false);
  const [chatsMenuOpen, setChatsMenuOpen] = useState(false);
  const [sessionTitles, setSessionTitles] = useState<Record<string, string>>({});
  const [isEditingJobTitle, setIsEditingJobTitle] = useState(false);
  const [jobTitleDraft, setJobTitleDraft] = useState(job.title);
  const newChatInputRef = useRef<HTMLTextAreaElement>(null);
  const chatsMenuRef = useRef<HTMLDivElement>(null);
  const attemptedTitleIdsRef = useRef<Set<string>>(new Set());

  const activeChatId = jobState.activeChatId;

  useEffect(() => {
    setJobTitleDraft(job.title);
    setIsEditingJobTitle(false);
  }, [job.id, job.title]);

  // Fetch human-readable names once per chat ID without looping when a session is untitled
  useEffect(() => {
    if (jobState.chats.length === 0) {
      return;
    }
    let mounted = true;
    const missingIds = jobState.chats.filter((id) => !attemptedTitleIdsRef.current.has(id));
    if (missingIds.length === 0) {
      return;
    }
    for (const id of missingIds) {
      attemptedTitleIdsRef.current.add(id);
    }

    const loadTitles = async () => {
      try {
        const recent = await acpListRecentSessions(50);
        const byId = new Map<string, SessionListItem>(recent.map((item) => [item.id, item]));
        const nextTitles: Record<string, string> = {};

        for (const id of missingIds) {
          const matched = byId.get(id);
          if (matched?.name) {
            nextTitles[id] = matched.name;
          } else {
            try {
              const info = await acpGetSessionListItem(id);
              if (info.name) {
                nextTitles[id] = info.name;
              }
            } catch {
              // Session may not be loaded yet
            }
          }
        }

        if (mounted && Object.keys(nextTitles).length > 0) {
          setSessionTitles((prev) => ({ ...prev, ...nextTitles }));
        }
      } catch {
        // Allow retry on next chat list change if ACP wasn't ready yet
        for (const id of missingIds) {
          attemptedTitleIdsRef.current.delete(id);
        }
      }
    };

    void loadTitles();
    return () => {
      mounted = false;
    };
  }, [jobState.chats]);

  useEffect(() => {
    if (!chatsMenuOpen) {
      return undefined;
    }
    const handlePointerDown = (event: MouseEvent) => {
      if (chatsMenuRef.current && !chatsMenuRef.current.contains(event.target as Node)) {
        setChatsMenuOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setChatsMenuOpen(false);
      }
    };
    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [chatsMenuOpen]);

  // Ensure the active chat is mounted in App's activeSessions list
  useEffect(() => {
    if (!activeChatId) {
      return;
    }
    if (!activeSessions.some((s) => s.sessionId === activeChatId)) {
      window.dispatchEvent(
        new CustomEvent(AppEvents.ADD_ACTIVE_SESSION, {
          detail: { sessionId: activeChatId },
        })
      );
    }
  }, [activeChatId, activeSessions]);

  const handleSessionTitleChange = useCallback(
    (sessionId: string, title: string) => {
      setSessionTitles((prev) =>
        prev[sessionId] === title ? prev : { ...prev, [sessionId]: title }
      );
      onSessionTitleChange?.(sessionId, title);
    },
    [onSessionTitleChange]
  );

  const handleStartNewChatSubmit = useCallback(
    async (input: UserInput) => {
      const hasContent = input.msg.trim().length > 0 || input.images.length > 0;
      if (!hasContent || isCreatingChat) {
        return;
      }
      setIsCreatingChat(true);
      try {
        const session = await createSession(matterFolder, {
          allExtensions: extensionsList,
        });
        await onRecordJobChat(session.id);
        window.dispatchEvent(new CustomEvent(AppEvents.SESSION_CREATED, { detail: { session } }));
        window.dispatchEvent(
          new CustomEvent(AppEvents.ADD_ACTIVE_SESSION, {
            detail: {
              sessionId: session.id,
              initialMessage: input,
            },
          })
        );
      } catch (error) {
        console.error('Failed to start job chat:', error);
        toastError({ title: "Couldn't start chat", msg: formatAcpError(error) });
      } finally {
        setIsCreatingChat(false);
      }
    },
    [extensionsList, isCreatingChat, matterFolder, onRecordJobChat]
  );

  const commitJobTitle = async () => {
    setIsEditingJobTitle(false);
    const trimmed = jobTitleDraft.trim();
    if (!trimmed || trimmed === job.title) {
      setJobTitleDraft(job.title);
      return;
    }
    await onRenameJob(job.id, trimmed);
  };

  const sessionsToRender = useMemo(() => {
    if (!activeChatId || activeSessions.some((s) => s.sessionId === activeChatId)) {
      return activeSessions;
    }
    return [...activeSessions, { sessionId: activeChatId }];
  }, [activeSessions, activeChatId]);

  const noopWorkingDirChange = useCallback(() => {}, []);

  const { freshChatCards, freshChatHeading, totalAvailableFiles } = useMemo(() => {
    const byPath = new Map<string, MatterFileEntry>(matterFiles.map((file) => [file.path, file]));
    const jobCards: MatterFileEntry[] = [];
    for (const relPath of job.documents) {
      const matched = byPath.get(relPath);
      if (matched) {
        jobCards.push(matched);
      }
    }
    if (jobCards.length > 0) {
      return {
        freshChatCards: jobCards.slice(0, MAX_FRESH_CHAT_CARDS),
        freshChatHeading: 'Files of this job',
        totalAvailableFiles: matterFiles.length,
      };
    }
    return {
      freshChatCards: matterFiles.slice(0, MAX_FRESH_CHAT_CARDS),
      freshChatHeading: matterFiles.length > 0 ? 'Files of this matter' : 'Files of this job',
      totalAvailableFiles: matterFiles.length,
    };
  }, [job.documents, matterFiles]);

  const isMac = (window?.electron?.platform || 'darwin') === 'darwin';
  const resolvedTitle = (chatId: string) =>
    externalSessionTitles?.[chatId] ?? sessionTitles[chatId];
  const headerTitle = activeChatId ? resolvedTitle(activeChatId) || job.title : job.title;
  const fillsWorkspace = !isSidePanel || zoomed;

  return (
    <section
      aria-label="Agent"
      data-zoom-surface="agent"
      className={cn(
        'flex min-h-0 min-w-0 flex-col bg-background-primary',
        !fillsWorkspace
          ? cn(
              // The shell holds the width in a variable; the documents keep at least half.
              'w-full md:w-[var(--workbench-agent-width,372px)] md:max-w-[max(280px,50%)] md:flex-none',
              agentSide === 'right'
                ? 'md:order-3 md:border-l md:border-border-secondary'
                : 'md:border-r md:border-border-secondary'
            )
          : 'flex-1',
        hidden && 'hidden'
      )}
    >
      {/* 40px Agent panel header */}
      <div className="flex h-10 flex-none items-center gap-1 border-b border-border-secondary px-3 min-w-0">
        <span className="truncate text-[13px] font-medium text-text-primary">{headerTitle}</span>
        <span className="flex-1" />

        <div ref={chatsMenuRef} className="relative flex flex-none items-center gap-0.5">
          {!chatSidebarOpen && (
            <button
              type="button"
              onClick={() => setChatsMenuOpen((prev) => !prev)}
              aria-haspopup="menu"
              aria-expanded={chatsMenuOpen}
              aria-label="Chats of this job"
              title="Chats of this job"
              className={cn(
                'flex h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary',
                chatsMenuOpen && 'bg-background-tertiary text-text-primary'
              )}
              data-testid="job-chats-button"
            >
              <History className="h-3.5 w-3.5" />
            </button>
          )}

          <button
            type="button"
            onClick={() => {
              setChatsMenuOpen(false);
              void onSelectJobChat(undefined);
              requestAnimationFrame(() => newChatInputRef.current?.focus());
            }}
            aria-label="New chat"
            title="New chat in this job"
            className="flex h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary"
            data-testid="job-new-chat-button"
          >
            <Plus className="h-3.5 w-3.5" />
          </button>

          {isSidePanel && (
            <>
              <button
                type="button"
                onClick={onSwapSide}
                aria-label={
                  agentSide === 'left' ? 'Move agent panel to right' : 'Move agent panel to left'
                }
                title={agentSide === 'left' ? 'Move panel right' : 'Move panel left'}
                className={cn(
                  'hidden h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary md:flex',
                  // A zoomed panel has no side.
                  zoomed && 'md:hidden'
                )}
              >
                {agentSide === 'left' ? (
                  <PanelRight className="h-3.5 w-3.5" />
                ) : (
                  <PanelLeft className="h-3.5 w-3.5" />
                )}
              </button>

              {onToggleZoom && (
                <ZoomButton
                  zoomed={zoomed}
                  onToggle={onToggleZoom}
                  // In a narrow window the panel has the full width already.
                  className={cn(!zoomed && 'hidden md:inline-flex')}
                />
              )}

              <button
                type="button"
                onClick={onHidePanel}
                aria-label="Hide agent panel"
                title="Hide panel (⌘\)"
                className="flex h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </>
          )}

          {chatsMenuOpen && (
            <div
              role="menu"
              className="absolute right-0 top-9 z-50 w-72 max-w-[calc(100vw-24px)] rounded-xl border border-border-primary bg-background-primary p-1.5 shadow-lg"
            >
              <div className="px-2.5 py-1.5 text-[11px] font-medium text-text-tertiary">
                Chats of this job
              </div>
              <div className="max-h-60 overflow-y-auto space-y-0.5">
                {jobState.chats.length === 0 ? (
                  <div className="px-2.5 py-2 text-xs text-text-tertiary">
                    No chats in this job yet.
                  </div>
                ) : (
                  jobState.chats.map((chatId, idx) => {
                    const isCurrent = chatId === activeChatId;
                    const label =
                      resolvedTitle(chatId) || `Chat ${jobState.chats.length - idx}`;
                    return (
                      <button
                        key={chatId}
                        type="button"
                        role="menuitem"
                        onClick={() => {
                          setChatsMenuOpen(false);
                          void onSelectJobChat(chatId);
                        }}
                        className={cn(
                          'flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] transition-colors hover:bg-background-secondary',
                          isCurrent
                            ? 'bg-background-secondary font-medium text-text-primary'
                            : 'text-text-secondary'
                        )}
                      >
                        <span className="truncate">{label}</span>
                      </button>
                    );
                  })
                )}
              </div>
              <div className="mt-1 border-t border-border-secondary pt-1">
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setChatsMenuOpen(false);
                    void onSelectJobChat(undefined);
                  }}
                  className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[13px] font-medium text-text-primary hover:bg-background-secondary transition-colors"
                >
                  <Plus className="h-3.5 w-3.5 text-text-secondary" />
                  <span>New chat</span>
                </button>
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Main chat body */}
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        {/* Keep active sessions mounted to preserve streaming state */}
        {sessionsToRender.map((session) => {
          const isVisible = activeChatId === session.sessionId;
          return (
            <div
              key={session.sessionId}
              className={cn('min-h-0 min-w-0 flex-1 flex-col', isVisible ? 'flex' : 'hidden')}
              data-session-id={session.sessionId}
            >
              <AgentChatSession
                sessionId={session.sessionId}
                matterFolder={matterFolder}
                isActive={isVisible}
                isCentered={fillsWorkspace}
                initialMessage={session.initialMessage}
                noAutoSubmit={session.noAutoSubmit}
                liveVoice={liveVoice}
                onSessionTitleChange={handleSessionTitleChange}
                onOpenDocument={onOpenDocument}
                onOpenSourceChip={onOpenSourceChip}
                onOpenView={onOpenView}
                appendAttachment={isVisible ? appendAttachment : null}
                onAppendAttachmentConsumed={onAppendAttachmentConsumed}
              />
            </div>
          );
        })}

        {/* Fresh chat composer when no active chat is selected for this job */}
        {!activeChatId && (
          <div
            className={cn(
              'flex min-h-0 min-w-0 flex-1 flex-col justify-center overflow-y-auto px-3 py-6',
              fillsWorkspace && 'mx-auto w-full max-w-[760px]'
            )}
          >
            <div className="px-2 pb-4">
              {isEditingJobTitle ? (
                <input
                  type="text"
                  value={jobTitleDraft}
                  autoFocus
                  onChange={(event) => setJobTitleDraft(event.target.value)}
                  onBlur={() => void commitJobTitle()}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      void commitJobTitle();
                    } else if (event.key === 'Escape') {
                      event.preventDefault();
                      setJobTitleDraft(job.title);
                      setIsEditingJobTitle(false);
                    }
                  }}
                  className="w-full rounded-md border border-border-inverse bg-background-primary px-2 py-0.5 text-lg font-semibold text-text-primary outline-none"
                />
              ) : (
                <h1
                  onClick={() => setIsEditingJobTitle(true)}
                  title="Click to rename this job"
                  className="cursor-text truncate text-lg font-semibold tracking-tight text-text-primary"
                >
                  {job.title}
                </h1>
              )}
              <p className="mt-0.5 truncate text-xs text-text-tertiary">
                {matter.name} · {job.documents.length}{' '}
                {job.documents.length === 1 ? 'document' : 'documents'}
              </p>
            </div>

            {aiProvider.missing ? (
              <NeedsProviderCard
                title="The chat needs an AI provider"
                description="You can open documents and check the basis of claims without it."
              />
            ) : (
              <ChatInputCard>
                <ChatInput
                  inputRef={newChatInputRef}
                  sessionId={null}
                  handleSubmit={handleStartNewChatSubmit}
                  chatState={isCreatingChat ? ChatState.LoadingConversation : ChatState.Idle}
                  hasActiveRun={false}
                  onStop={() => {}}
                  initialValue=""
                  setView={setView}
                  totalTokens={0}
                  accumulatedInputTokens={0}
                  accumulatedOutputTokens={0}
                  droppedFiles={[]}
                  onFilesProcessed={() => {}}
                  messages={[]}
                  disableAnimation={true}
                  workingDir={matterFolder}
                  onWorkingDirChange={noopWorkingDirChange}
                  hideDirectoryAndBranch={true}
                  appendAttachment={appendAttachment}
                  onAppendAttachmentConsumed={onAppendAttachmentConsumed}
                />
              </ChatInputCard>
            )}

            {isCreatingChat && (
              <div className="mt-3 px-2">
                <LoadingGoose chatState={ChatState.LoadingConversation} />
              </div>
            )}

            {((freshChatCards.length > 0 && onOpenDocument) || onAddFiles) && (
              <div className="mt-5 px-1" data-testid="fresh-chat-file-cards">
                <div className="mb-2 flex items-center justify-between gap-1 px-1">
                  <span className="min-w-0 flex-1 truncate text-[11px] font-medium text-text-tertiary">
                    {freshChatHeading}
                  </span>
                  {onAddFiles && (
                    <button
                      type="button"
                      onClick={onAddFiles}
                      disabled={addingFiles}
                      title="Copy files from your computer into the matter folder"
                      data-testid="fresh-chat-add-files"
                      className="inline-flex flex-none items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium text-text-tertiary transition-colors hover:bg-background-secondary hover:text-text-primary disabled:pointer-events-none disabled:opacity-50"
                    >
                      <FilePlus2 className="h-3 w-3" />
                      <span>{addingFiles ? 'Adding…' : 'Add files'}</span>
                    </button>
                  )}
                  {onOpenFilesMenu && freshChatCards.length > 0 && (
                    <button
                      type="button"
                      onClick={onOpenFilesMenu}
                      className="inline-flex flex-none items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium text-text-tertiary transition-colors hover:bg-background-secondary hover:text-text-primary"
                    >
                      <span>
                        {totalAvailableFiles > freshChatCards.length
                          ? `All ${totalAvailableFiles} files`
                          : 'All files'}
                      </span>
                      <kbd className="font-sans">{isMac ? '⌘P' : 'Ctrl+P'}</kbd>
                    </button>
                  )}
                </div>
                {freshChatCards.length === 0 && onAddFiles && (
                  <button
                    type="button"
                    onClick={onAddFiles}
                    disabled={addingFiles}
                    data-testid="fresh-chat-empty-add-files"
                    className="flex w-full flex-col items-center rounded-lg border border-dashed border-border-primary px-4 py-5 text-center transition-colors hover:bg-background-secondary disabled:pointer-events-none disabled:opacity-60"
                  >
                    <FilePlus2 className="h-4 w-4 text-text-tertiary" />
                    <span className="mt-2 text-[13px] font-medium text-text-primary">
                      {addingFiles ? 'Adding files…' : 'Add files to this matter'}
                    </span>
                    <span className="mt-0.5 text-[11px] leading-relaxed text-text-tertiary">
                      PDF, Word, prior art and letters. Or drop them on the window.
                    </span>
                  </button>
                )}
                <div
                  className={cn(
                    'grid gap-1.5',
                    freshChatCards.length === 0 && 'hidden',
                    fillsWorkspace ? 'grid-cols-1 sm:grid-cols-2' : 'grid-cols-1'
                  )}
                >
                  {freshChatCards.map((file) => (
                    <button
                      key={file.path}
                      type="button"
                      onClick={(event) => onOpenDocument?.(file.path, { beside: event.altKey })}
                      title={`Open ${file.name} beside the agent`}
                      className="flex min-w-0 items-start gap-2.5 rounded-lg border border-border-secondary bg-background-primary px-3 py-2 text-left transition-colors hover:border-border-primary hover:bg-background-secondary"
                    >
                      <CardFileIcon kind={file.kind} />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-[13px] font-medium text-text-primary">
                          {file.name}
                        </span>
                        <span className="block truncate text-[11px] text-text-tertiary">
                          {fileCardDetail(file)}
                        </span>
                      </span>
                    </button>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    </section>
  );
};
