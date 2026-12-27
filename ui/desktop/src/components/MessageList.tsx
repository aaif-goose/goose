import { Fragment, memo, useCallback, useEffect, useMemo, useState } from 'react';
import { isEqual } from 'lodash';
import { defineMessages, useIntl } from '../i18n';
import GooseMessage from './GooseMessage';
import UserMessage from './UserMessage';
import WorkGroup from './toolcalls/WorkGroup';
import { buildMessageListSegments } from './toolcalls/workGroupSegments';
import { useWorkLogSettings } from './toolcalls/useWorkLogSettings';
import {
  SystemNotificationInline,
  getInlineSystemNotification,
} from './context_management/SystemNotificationInline';
import {
  CreditsExhaustedNotification,
  getCreditsExhaustedNotification,
} from './context_management/CreditsExhaustedNotification';
import type {
  ImageData,
  Message,
  NotificationEvent,
  SystemNotificationContent,
} from '../types/message';
import type { WorkspaceDocumentSummary } from '../utils/workspaceDocuments';
import type { SourceChip } from './workspace/extractMentionedFiles';
import type { AgentViewDescriptor } from '../workbench/views/agentViewExtractor';
import { getModelDisplayName } from './settings/models/predefinedModelsUtils';
import {
  deriveMessageRowContexts,
  type InferenceModel,
  inferenceModel,
  isModelChange,
  type MessageRowContext,
} from './messageRowContext';

const i18n = defineMessages({
  modelChanged: {
    id: 'messageList.modelChanged',
    defaultMessage: 'Model changed: {previousModel} → {currentModel}',
  },
  requestedModel: {
    id: 'messageList.requestedModel',
    defaultMessage: '{model} (requested)',
  },
  hiddenMessages: {
    id: 'messageList.hiddenMessages',
    defaultMessage: '{count, plural, one {# message hidden} other {# messages hidden}}',
  },
  showAllMessages: {
    id: 'messageList.showAllMessages',
    defaultMessage: 'Show all',
  },
});

const emptyToolCallNotifications = new Map<string, NotificationEvent[]>();
const emptyAppend = () => {};
const HEAD_MESSAGE_COUNT = 20;
const TAIL_MESSAGE_COUNT = 200;
const MESSAGE_DISPLAY_LIMIT = HEAD_MESSAGE_COUNT + TAIL_MESSAGE_COUNT;

function getSystemNotification(message: Message): SystemNotificationContent | undefined {
  return getCreditsExhaustedNotification(message) ?? getInlineSystemNotification(message);
}

function renderSystemNotification(notification: SystemNotificationContent) {
  switch (notification.notificationType) {
    case 'creditsExhausted':
      return <CreditsExhaustedNotification notification={notification} />;
    case 'inlineMessage':
      return <SystemNotificationInline notification={notification} />;
    default:
      return null;
  }
}

interface MessageRowProps {
  append: (value: string) => void;
  index: number;
  isStreaming: boolean;
  isUser: boolean;
  message: Message;
  modelChangeMessage: string | null;
  onMessageUpdate?: (
    messageId: string,
    newContent: string,
    editType: 'fork' | 'edit',
    retainedImages: ImageData[]
  ) => void;
  rowContext: MessageRowContext;
  sessionId: string;
  submitElicitationResponse?: (
    elicitationId: string,
    userData: Record<string, unknown>
  ) => Promise<boolean>;
  toolNotifications: readonly (NotificationEvent[] | undefined)[];
  workspaceFiles?: readonly WorkspaceDocumentSummary[];
  workingDir?: string;
  onOpenDocument?: (filePath: string) => void;
  onOpenSourceChip?: (chip: SourceChip, options: { beside: boolean }) => void;
  onOpenView?: (view: AgentViewDescriptor) => void;
}

function MessageRowComponent({
  append,
  index,
  isStreaming,
  isUser,
  message,
  modelChangeMessage,
  onMessageUpdate,
  rowContext,
  sessionId,
  submitElicitationResponse,
  toolNotifications,
  workspaceFiles,
  workingDir,
  onOpenDocument,
  onOpenSourceChip,
  onOpenView,
}: MessageRowProps) {
  const notification = getSystemNotification(message);

  if (notification) {
    return (
      <div
        className={`relative ${index === 0 ? 'mt-0' : 'mt-4'} assistant`}
        data-testid="message-container"
      >
        {renderSystemNotification(notification)}
      </div>
    );
  }

  const hasOnlyToolResponses =
    message.content.length > 0 && message.content.every((content) => content.type === 'toolResponse');

  if (isUser && hasOnlyToolResponses) {
    return null;
  }

  return (
    <Fragment>
      {modelChangeMessage && (
        <SystemNotificationInline
          notification={{
            msg: modelChangeMessage,
            notificationType: 'inlineMessage',
          }}
        />
      )}
      <div
        className={`relative ${index === 0 ? 'mt-0' : 'mt-4'} ${isUser ? 'user' : 'assistant'} ${rowContext.isInToolCallChain ? 'in-chain' : ''}`}
        data-testid="message-container"
      >
        {isUser ? (
          <UserMessage message={message} onMessageUpdate={onMessageUpdate} />
        ) : (
          <GooseMessage
            sessionId={sessionId}
            message={message}
            hideTimestamp={rowContext.hideTimestamp}
            toolStates={rowContext.toolStates}
            toolNotifications={toolNotifications}
            toolConfirmationShownInline={rowContext.toolConfirmationShownInline}
            append={append}
            isStreaming={isStreaming}
            submitElicitationResponse={submitElicitationResponse}
            workspaceFiles={workspaceFiles}
            workingDir={workingDir}
            onOpenDocument={onOpenDocument}
            onOpenSourceChip={onOpenSourceChip}
            onOpenView={onOpenView}
          />
        )}
      </div>
    </Fragment>
  );
}

const MessageRow = memo(MessageRowComponent, isEqual);

interface MessageListProps {
  messages: Message[];
  sessionId: string;
  toolCallNotifications?: Map<string, NotificationEvent[]>;
  append?: (value: string) => void;
  isUserMessage: (message: Message) => boolean;
  isStreamingMessage?: boolean;
  onMessageUpdate?: (
    messageId: string,
    newContent: string,
    editType: 'fork' | 'edit',
    retainedImages: ImageData[]
  ) => void;
  onRenderingComplete?: () => void;
  submitElicitationResponse?: (
    elicitationId: string,
    userData: Record<string, unknown>
  ) => Promise<boolean>;
  workspaceFiles?: readonly WorkspaceDocumentSummary[];
  workingDir?: string;
  onOpenDocument?: (filePath: string) => void;
  onOpenSourceChip?: (chip: SourceChip, options: { beside: boolean }) => void;
  onOpenView?: (view: AgentViewDescriptor) => void;
}

export default function MessageList({
  messages,
  sessionId,
  toolCallNotifications = emptyToolCallNotifications,
  append = emptyAppend,
  isUserMessage,
  isStreamingMessage = false,
  onMessageUpdate,
  onRenderingComplete,
  submitElicitationResponse,
  workspaceFiles,
  workingDir,
  onOpenDocument,
  onOpenSourceChip,
  onOpenView,
}: MessageListProps) {
  const intl = useIntl();
  const { showThinking } = useWorkLogSettings();
  const [showAllMessages, setShowAllMessages] = useState(false);
  const visibleMessages = useMemo(
    () =>
      messages.flatMap((message, index) =>
        message.metadata.userVisible ? [{ message, index }] : []
      ),
    [messages]
  );
  const hiddenMessageCount = showAllMessages
    ? 0
    : Math.max(0, visibleMessages.length - MESSAGE_DISPLAY_LIMIT);
  const hasHiddenMessages = hiddenMessageCount > 0;
  const displayedMessages = useMemo(() => {
    if (!hasHiddenMessages) {
      return visibleMessages;
    }

    const tailStart = visibleMessages.length - TAIL_MESSAGE_COUNT;
    return [...visibleMessages.slice(0, HEAD_MESSAGE_COUNT), ...visibleMessages.slice(tailStart)];
  }, [hasHiddenMessages, visibleMessages]);

  useEffect(() => {
    onRenderingComplete?.();
  }, [messages.length, onRenderingComplete, sessionId]);

  useEffect(() => {
    if (!hasHiddenMessages) return;

    const handleKeyDown = (event: KeyboardEvent) => {
      const isMac = window.electron.platform === 'darwin';
      const isSearchShortcut =
        (isMac ? event.metaKey : event.ctrlKey) && !event.shiftKey && event.key === 'f';

      if (isSearchShortcut) {
        setShowAllMessages(true);
      }
    };
    const handleFindCommand = () => setShowAllMessages(true);

    window.addEventListener('keydown', handleKeyDown);
    const unsubscribeFind = window.electron.on('find-command', handleFindCommand);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      unsubscribeFind();
    };
  }, [hasHiddenMessages]);

  const rowContexts = useMemo(() => deriveMessageRowContexts(messages), [messages]);
  const hasSystemNotification = useCallback(
    (message: Message) => getSystemNotification(message) !== undefined,
    []
  );
  const hasModelChange = useCallback((message: Message, rowContext: MessageRowContext) => {
    const currentModel = inferenceModel(message);
    const previousModel = rowContext.previousModel;
    return Boolean(currentModel && previousModel && isModelChange(previousModel, currentModel));
  }, []);

  const segments = useMemo(
    () =>
      buildMessageListSegments({
        displayedMessages,
        rowContexts,
        toolCallNotifications,
        isUserMessage,
        hasSystemNotification,
        hasModelChange,
        isStreamingMessage,
        totalMessageCount: messages.length,
        showThinking,
        hiddenBoundaryIndex: hiddenMessageCount > 0 ? HEAD_MESSAGE_COUNT : undefined,
      }),
    [
      displayedMessages,
      hasModelChange,
      hasSystemNotification,
      hiddenMessageCount,
      isStreamingMessage,
      isUserMessage,
      messages.length,
      rowContexts,
      showThinking,
      toolCallNotifications,
    ]
  );

  const modelLabel = (model: InferenceModel) =>
    model.confirmed
      ? getModelDisplayName(model.id)
      : intl.formatMessage(i18n.requestedModel, { model: getModelDisplayName(model.id) });

  const messageRows: React.ReactNode[] = [];
  let insertedHiddenDivider = false;

  segments.forEach((segment, segmentIndex) => {
    const segmentDisplayedIndex =
      segment.kind === 'message' ? segment.displayedIndex : segment.firstDisplayedIndex;

    if (
      hiddenMessageCount > 0 &&
      !insertedHiddenDivider &&
      segmentDisplayedIndex >= HEAD_MESSAGE_COUNT
    ) {
      insertedHiddenDivider = true;
      messageRows.push(
        <div
          key="hidden-messages"
          className="my-6 flex items-center justify-center gap-2 text-xs text-text-secondary"
        >
          <span>{intl.formatMessage(i18n.hiddenMessages, { count: hiddenMessageCount })}</span>
          <button
            type="button"
            className="underline underline-offset-2 hover:text-text-primary"
            onClick={() => setShowAllMessages(true)}
          >
            {intl.formatMessage(i18n.showAllMessages)}
          </button>
        </div>
      );
    }

    if (segment.kind === 'work-group') {
      messageRows.push(
        <div
          key={segment.key}
          className={`relative ${segmentIndex === 0 ? 'mt-0' : 'mt-2'} assistant in-chain`}
          data-testid="message-container"
        >
          <div className="goose-message flex w-[90%] justify-start min-w-0">
            <WorkGroup
              sessionId={sessionId}
              items={segment.items}
              isStreaming={segment.isStreaming}
              append={append}
              workingDir={workingDir}
              onOpenView={onOpenView}
            />
          </div>
        </div>
      );
      return;
    }

    const { message, index } = segment.entry;
    const isUser = isUserMessage(message);
    const messageIdentifier = message.id ?? `msg-${index}-${message.created}`;
    const messageKey = getSystemNotification(message)
      ? `notification-${messageIdentifier}`
      : messageIdentifier;
    const rowContext = rowContexts[index];
    const currentModel = inferenceModel(message);
    const previousModel = rowContext.previousModel;
    const modelChangeMessage =
      currentModel && previousModel && isModelChange(previousModel, currentModel)
        ? intl.formatMessage(i18n.modelChanged, {
            previousModel: modelLabel(previousModel),
            currentModel: modelLabel(currentModel),
          })
        : null;
    const toolNotifications = rowContext.toolStates.map((toolState) =>
      toolCallNotifications.get(toolState.requestId)
    );

    messageRows.push(
      <MessageRow
        key={messageKey}
        append={append}
        index={index}
        isStreaming={
          isStreamingMessage &&
          !isUser &&
          index === messages.length - 1 &&
          message.role === 'assistant'
        }
        isUser={isUser}
        message={message}
        modelChangeMessage={modelChangeMessage}
        onMessageUpdate={onMessageUpdate}
        rowContext={rowContext}
        sessionId={sessionId}
        submitElicitationResponse={submitElicitationResponse}
        toolNotifications={toolNotifications}
        workspaceFiles={workspaceFiles}
        workingDir={workingDir}
        onOpenDocument={onOpenDocument}
        onOpenSourceChip={onOpenSourceChip}
        onOpenView={onOpenView}
      />
    );
  });

  return <>{messageRows}</>;
}
