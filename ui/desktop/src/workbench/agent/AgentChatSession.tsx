import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AppEvents } from '../../constants/events';
import { ChatState } from '../../types/chatState';
import { getTextAndImageContent, type Message, type UserInput } from '../../types/message';
import { useChatSession } from '../../hooks/useChatSession';
import { useAutoSubmit } from '../../hooks/useAutoSubmit';
import { useFileDrop } from '../../hooks/useFileDrop';
import { useNavigation } from '../../hooks/useNavigation';
import { isAcpRecovering, subscribeToAcpRecovery } from '../../acp/acpConnection';
import { acpGetLiveVoiceAvailability } from '../../acp/liveVoice';
import type { LiveVoiceAvailabilityResponse_unstable } from '@aaif/goose-acp-client';
import type { LiveVoiceController } from '../../liveVoice/useLiveVoice';
import type { WorkspaceDocumentSummary } from '../../utils/workspaceDocuments';
import type { SourceChip } from '../../components/workspace/extractMentionedFiles';
import {
  extractAgentViewsFromMessages,
  type AgentViewDescriptor,
} from '../views/agentViewExtractor';
import { useAiProvider } from '../../components/onboarding/AiProviderContext';
import MessageList from '../../components/MessageList';
import ChatInput, { type ChatInputAttachment } from '../../components/ChatInput';
import { ChatInputCard } from '../../components/ChatInputCard';
import LoadingGoose from '../../components/LoadingGoose';
import { ScrollArea, type ScrollAreaHandle } from '../../components/ui/scroll-area';
import { Button } from '../../components/ui/button';
import { cn } from '../../utils';
import { ResponseChatContext, type ResponseChatContextValue } from '../response';
import { NeedsProviderCard } from './NeedsProviderCard';

const isUserMessage = (message: Message) => message.role === 'user';

export interface AgentChatSessionProps {
  sessionId: string;
  matterFolder: string;
  isActive: boolean;
  isCentered: boolean;
  initialMessage?: UserInput;
  noAutoSubmit?: boolean;
  liveVoice: LiveVoiceController;
  onSessionTitleChange?: (sessionId: string, title: string) => void;
  onOpenDocument?: (filePath: string) => void;
  onOpenSourceChip?: (chip: SourceChip, options: { beside: boolean }) => void;
  onOpenView?: (
    view: AgentViewDescriptor,
    options?: { autoOpen?: boolean; beside?: boolean }
  ) => void;
  appendAttachment?: ChatInputAttachment | null;
  onAppendAttachmentConsumed?: () => void;
}

/**
 * Renders one Goose ACP chat session inside the Workbench Agent panel,
 * reusing MessageList, ChatInput (without branch/folder chrome), and useChatSession.
 */
export const AgentChatSession: React.FC<AgentChatSessionProps> = ({
  sessionId,
  matterFolder,
  isActive,
  isCentered,
  initialMessage,
  noAutoSubmit,
  liveVoice,
  onSessionTitleChange,
  onOpenDocument,
  onOpenSourceChip,
  onOpenView,
  appendAttachment,
  onAppendAttachmentConsumed,
}) => {
  const scrollRef = useRef<ScrollAreaHandle>(null);
  const chatInputRef = useRef<HTMLTextAreaElement>(null);
  const conversationRef = useRef<HTMLDivElement>(null);
  const setView = useNavigation();
  const aiProvider = useAiProvider();
  const { droppedFiles, setDroppedFiles, handleDrop, handleDragOver } = useFileDrop();
  const [acpRecovering, setAcpRecovering] = useState(isAcpRecovering);
  const [workspaceFiles, setWorkspaceFiles] = useState<WorkspaceDocumentSummary[]>([]);
  const [pendingQuote, setPendingQuote] = useState<string | null>(null);
  const [quoteButtonPos, setQuoteButtonPos] = useState<{ x: number; y: number } | null>(null);
  const [liveVoiceAvailability, setLiveVoiceAvailability] =
    useState<LiveVoiceAvailabilityResponse_unstable | null>(null);

  const onStreamFinish = useCallback(() => {}, []);

  const {
    session,
    messages,
    chatState,
    progressMessage,
    handleSubmit,
    onSteerQueuedMessage,
    submitElicitationResponse,
    stopStreaming,
    retrySessionLoad,
    sessionLoadError,
    tokenState,
    notifications: toolCallNotifications,
    pauseQueueOnStop,
    queueProcessingBlocked,
    hasActiveRun,
    onMessageUpdate,
  } = useChatSession({
    sessionId,
    onStreamFinish,
  });

  useEffect(() => subscribeToAcpRecovery(setAcpRecovering), []);

  useEffect(() => {
    if (session?.name && onSessionTitleChange) {
      onSessionTitleChange(sessionId, session.name);
    }
  }, [session?.name, sessionId, onSessionTitleChange]);

  const activeWorkingDir = session?.working_dir || matterFolder;
  const sessionLoaded = session !== undefined;
  const isSubagentSession = session?.session_type === 'sub_agent';
  const liveVoiceChatBusy = chatState !== ChatState.Idle;
  const ownsLiveVoice = liveVoice.liveVoiceSessionId === sessionId;
  const liveVoiceActiveInAnotherSession =
    liveVoice.activeSessionId !== null && liveVoice.activeSessionId !== sessionId;

  useEffect(() => {
    if (!activeWorkingDir || typeof window.electron?.listWorkspaceDocuments !== 'function') {
      setWorkspaceFiles([]);
      return;
    }
    let mounted = true;
    void window.electron
      .listWorkspaceDocuments(activeWorkingDir)
      .then((files) => {
        if (mounted) {
          setWorkspaceFiles(files);
        }
      })
      .catch(() => {});
    return () => {
      mounted = false;
    };
  }, [activeWorkingDir, messages.length, chatState]);

  useEffect(() => {
    if (!isActive || !sessionLoaded || acpRecovering || liveVoiceActiveInAnotherSession) {
      setLiveVoiceAvailability(null);
      return;
    }
    let mounted = true;
    void acpGetLiveVoiceAvailability(sessionId).then(
      (res) => {
        if (mounted) {
          setLiveVoiceAvailability(res);
        }
      },
      () => {
        if (mounted) {
          setLiveVoiceAvailability(null);
        }
      }
    );
    return () => {
      mounted = false;
    };
  }, [
    acpRecovering,
    hasActiveRun,
    isActive,
    liveVoice.phase,
    liveVoiceActiveInAnotherSession,
    liveVoiceChatBusy,
    session?.goose_mode,
    sessionId,
    sessionLoaded,
  ]);

  const suppressInitialAutoSubmit = noAutoSubmit && messages.length === 0;
  const canAutoSubmit = !acpRecovering && !suppressInitialAutoSubmit;

  useAutoSubmit({
    sessionId,
    session,
    messages,
    chatState,
    initialMessage,
    canAutoSubmit,
    handleSubmit,
  });

  useEffect(() => {
    let streamState: 'idle' | 'loading' | 'streaming' | 'error' = 'idle';
    if (chatState === ChatState.LoadingConversation) {
      streamState = 'loading';
    } else if (
      chatState === ChatState.Streaming ||
      chatState === ChatState.Thinking ||
      chatState === ChatState.Compacting
    ) {
      streamState = 'streaming';
    } else if (sessionLoadError) {
      streamState = 'error';
    }

    window.dispatchEvent(
      new CustomEvent(AppEvents.SESSION_STATUS_UPDATE, {
        detail: {
          sessionId,
          streamState,
          messageCount: messages.length,
        },
      })
    );
  }, [sessionId, chatState, messages.length, sessionLoadError]);

  useEffect(() => {
    if (!isActive) {
      return undefined;
    }
    const handleMouseUp = () => {
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed || !selection.toString().trim()) {
        setQuoteButtonPos(null);
        return;
      }
      if (!conversationRef.current || !conversationRef.current.contains(selection.anchorNode)) {
        setQuoteButtonPos(null);
        return;
      }
      const rect = selection.getRangeAt(0).getBoundingClientRect();
      setQuoteButtonPos({ x: rect.left + rect.width / 2, y: rect.top - 8 });
    };

    document.addEventListener('mouseup', handleMouseUp);
    return () => document.removeEventListener('mouseup', handleMouseUp);
  }, [isActive]);

  const appendToChat = useCallback(
    (text: string) => handleSubmit({ msg: text, images: [] }),
    [handleSubmit]
  );

  const commandHistory = useMemo(() => {
    return messages
      .reduce<string[]>((history, message) => {
        if (message.role === 'user') {
          const text = getTextAndImageContent(message).textContent.trim();
          if (text) {
            history.push(text);
          }
        }
        return history;
      }, [])
      .reverse();
  }, [messages]);

  const responseChat = useMemo<ResponseChatContextValue>(
    () => ({
      isAgentWorking: chatState !== ChatState.Idle || acpRecovering,
      isReadOnly: isSubagentSession,
      sentTexts: commandHistory,
    }),
    [chatState, acpRecovering, isSubagentSession, commandHistory]
  );

  const latestInference = useMemo(() => {
    for (let i = messages.length - 1; i >= 0; i--) {
      const msg = messages[i];
      if (msg.role === 'assistant' && msg.metadata.userVisible && msg.metadata.inference) {
        return msg.metadata.inference;
      }
    }
    return null;
  }, [messages]);

  const initialRenderRef = useRef(true);
  const handleRenderingComplete = useCallback(() => {
    if (initialRenderRef.current && messages.length > 0) {
      initialRenderRef.current = false;
      scrollRef.current?.scrollToBottom?.();
    } else if (scrollRef.current?.isFollowing) {
      scrollRef.current?.scrollToBottom?.();
    }
  }, [messages.length]);

  useEffect(() => {
    if (isActive && sessionId && chatState !== ChatState.LoadingConversation) {
      const timer = setTimeout(() => {
        chatInputRef.current?.focus();
      }, 100);
      return () => clearTimeout(timer);
    }
    return undefined;
  }, [isActive, sessionId, chatState]);

  const noopWorkingDirChange = useCallback(() => {}, []);

  const handleOpenViewFromChat = useCallback(
    (view: AgentViewDescriptor) => {
      onOpenView?.(view, { autoOpen: false });
    },
    [onOpenView]
  );

  // Track already-seen view tool call IDs so loading history or closing a tab never re-opens it.
  const openedViewToolIdsRef = useRef<Set<string>>(new Set());
  const historyBaselineRecordedRef = useRef(false);

  useEffect(() => {
    openedViewToolIdsRef.current = new Set();
    historyBaselineRecordedRef.current = false;
  }, [sessionId]);

  useEffect(() => {
    const detectedViews = extractAgentViewsFromMessages(messages, sessionId);
    if (!sessionLoaded || chatState === ChatState.LoadingConversation) {
      for (const view of detectedViews) {
        if (view.toolCallId) {
          openedViewToolIdsRef.current.add(view.toolCallId);
        }
      }
      return;
    }

    if (!historyBaselineRecordedRef.current) {
      historyBaselineRecordedRef.current = true;
      for (const view of detectedViews) {
        if (view.toolCallId) {
          openedViewToolIdsRef.current.add(view.toolCallId);
        }
      }
      return;
    }

    for (const view of detectedViews) {
      if (!view.toolCallId || openedViewToolIdsRef.current.has(view.toolCallId)) {
        continue;
      }
      openedViewToolIdsRef.current.add(view.toolCallId);
      if (isActive) {
        onOpenView?.(view, { autoOpen: true });
      }
    }
  }, [messages, sessionId, sessionLoaded, chatState, isActive, onOpenView]);

  if (sessionLoadError && aiProvider.missing) {
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center p-6">
        <NeedsProviderCard
          title="This chat needs an AI provider to open"
          description="The chat is still saved. It opens again when you connect a provider."
        />
      </div>
    );
  }

  if (sessionLoadError) {
    return (
      <div className="flex flex-1 min-h-0 flex-col items-center justify-center p-6 text-center">
        <p className="max-w-sm rounded-lg border border-border-danger bg-background-danger/10 p-3 text-xs text-text-danger">
          {sessionLoadError}
        </p>
        <Button
          variant="outline"
          size="sm"
          className="mt-3"
          onClick={() => void retrySessionLoad()}
        >
          Retry
        </Button>
      </div>
    );
  }

  const initialPrompt =
    noAutoSubmit && messages.length === 0 && initialMessage?.msg ? initialMessage.msg : '';

  return (
    <div
      className={cn(
        'flex min-h-0 min-w-0 flex-1 flex-col',
        isCentered && 'mx-auto w-full max-w-[760px]'
      )}
    >
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        <ScrollArea
          ref={scrollRef}
          className="relative min-h-0 flex-1 pb-6 pt-3"
          autoScroll
          onDrop={handleDrop}
          onDragOver={handleDragOver}
          data-drop-zone="true"
          paddingX={4}
          paddingY={0}
        >
          {messages.length > 0 ? (
            <div ref={conversationRef} className="min-w-0">
              <ResponseChatContext.Provider value={responseChat}>
                <MessageList
                  messages={messages}
                  sessionId={sessionId}
                  toolCallNotifications={toolCallNotifications}
                  append={isSubagentSession ? undefined : appendToChat}
                  isUserMessage={isUserMessage}
                  isStreamingMessage={chatState !== ChatState.Idle}
                  onRenderingComplete={handleRenderingComplete}
                  onMessageUpdate={isSubagentSession ? undefined : onMessageUpdate}
                  submitElicitationResponse={submitElicitationResponse}
                  workspaceFiles={workspaceFiles}
                  workingDir={activeWorkingDir}
                  onOpenDocument={onOpenDocument}
                  onOpenSourceChip={onOpenSourceChip}
                  onOpenView={onOpenView ? handleOpenViewFromChat : undefined}
                />
              </ResponseChatContext.Provider>
              <div className="block h-6" />
            </div>
          ) : (
            <div className="flex h-full min-h-[120px] items-center justify-center px-4 text-center text-xs text-text-tertiary">
              {chatState === ChatState.LoadingConversation
                ? 'Loading chat…'
                : 'Ask the agent anything about this matter.'}
            </div>
          )}
        </ScrollArea>

        {chatState !== ChatState.Idle && (
          <div className="pointer-events-none absolute bottom-1 left-4 z-20">
            <LoadingGoose chatState={chatState} message={progressMessage} />
          </div>
        )}
      </div>

      {acpRecovering && (
        <div role="status" className="mx-3 mb-2 text-xs text-text-secondary">
          Connection lost. Reconnecting…
        </div>
      )}

      {quoteButtonPos && !isSubagentSession && (
        <button
          type="button"
          className="fixed z-50 -translate-x-1/2 -translate-y-full rounded-md bg-background-inverse px-2 py-1 text-xs font-medium text-text-inverse shadow-md hover:opacity-90"
          style={{ left: quoteButtonPos.x, top: quoteButtonPos.y }}
          onMouseDown={(event) => {
            event.preventDefault();
            const selection = window.getSelection();
            const text = selection?.toString().trim() ?? '';
            if (text) {
              setPendingQuote(text);
              selection?.removeAllRanges();
            }
            setQuoteButtonPos(null);
          }}
        >
          Add to message
        </button>
      )}

      <ChatInputCard className="relative z-30 mx-3 mb-3">
        <ChatInput
          inputRef={chatInputRef}
          sessionId={sessionId}
          handleSubmit={handleSubmit}
          chatState={chatState}
          hasActiveRun={hasActiveRun}
          onStop={stopStreaming}
          onSteerQueuedMessage={onSteerQueuedMessage}
          pauseQueueOnStop={pauseQueueOnStop}
          queueProcessingBlocked={queueProcessingBlocked || acpRecovering}
          commandHistory={commandHistory}
          initialValue={initialPrompt}
          setView={setView}
          totalTokens={tokenState?.totalTokens ?? session?.usage?.total_tokens ?? undefined}
          contextLimit={tokenState?.contextLimit}
          accumulatedInputTokens={
            tokenState?.accumulatedInputTokens ??
            session?.accumulated_usage?.input_tokens ??
            undefined
          }
          accumulatedOutputTokens={
            tokenState?.accumulatedOutputTokens ??
            session?.accumulated_usage?.output_tokens ??
            undefined
          }
          accumulatedCost={tokenState?.accumulatedCost ?? session?.accumulated_cost ?? undefined}
          droppedFiles={droppedFiles}
          onFilesProcessed={() => setDroppedFiles([])}
          messages={messages}
          disableAnimation={true}
          sessionModel={session?.model_config?.model_name ?? null}
          sessionProvider={session?.provider_name ?? null}
          sessionLoaded={sessionLoaded}
          workingDir={activeWorkingDir}
          onWorkingDirChange={noopWorkingDirChange}
          hideDirectoryAndBranch={true}
          latestInference={latestInference}
          liveVoice={{
            availability: liveVoiceAvailability,
            phase: ownsLiveVoice ? liveVoice.phase : 'idle',
            muted: ownsLiveVoice ? liveVoice.muted : false,
            activeInAnotherSession: liveVoiceActiveInAnotherSession,
            start: async () => {
              await liveVoice.start(sessionId);
            },
            stop: liveVoice.stop,
            toggleMute: liveVoice.toggleMute,
          }}
          appendQuote={pendingQuote}
          onAppendQuoteConsumed={() => setPendingQuote(null)}
          appendAttachment={isActive ? appendAttachment : null}
          onAppendAttachmentConsumed={onAppendAttachmentConsumed}
        />
      </ChatInputCard>
    </div>
  );
};
