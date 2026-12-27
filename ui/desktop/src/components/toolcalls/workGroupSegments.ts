import {
  getElicitationContent,
  getTextAndImageContent,
  getThinkingContent,
  getToolConfirmationContent,
  getToolRequests,
  type Message,
  type NotificationEvent,
} from '../../types/message';
import { formatMessageTimestamp } from '../../utils/timeUtils';
import type { ShowThinking } from '../../utils/settings';
import { isFinalOutputToolRequest } from '../FinalOutputLine';
import type { MessageRowContext } from '../messageRowContext';
import type { WorkGroupItem } from './WorkGroup';

export interface DisplayedMessageEntry {
  message: Message;
  index: number;
}

export type MessageListSegment =
  | {
      kind: 'message';
      entry: DisplayedMessageEntry;
      displayedIndex: number;
    }
  | {
      kind: 'work-group';
      key: string;
      firstDisplayedIndex: number;
      items: WorkGroupItem[];
      isStreaming: boolean;
    };

export function isToolResponseOnlyUserMessage(message: Message, isUser: boolean): boolean {
  return (
    isUser &&
    message.content.length > 0 &&
    message.content.every((content) => content.type === 'toolResponse')
  );
}

function isMergeableWorkOnlyAssistantMessage(
  message: Message,
  rowContext: MessageRowContext,
  isUser: boolean,
  hasSystemNotification: boolean,
  hasModelChange: boolean,
  showThinking: ShowThinking | null
): boolean {
  if (isUser || hasSystemNotification || hasModelChange) return false;
  if (message.metadata.outputTokenLimitReached === true) return false;
  if (getElicitationContent(message) !== undefined) return false;

  const hasToolConfirmation = getToolConfirmationContent(message) !== undefined;
  if (hasToolConfirmation && !rowContext.toolConfirmationShownInline) return false;

  const { textContent, imagePaths } = getTextAndImageContent(message);
  if (textContent.trim().length > 0 || imagePaths.length > 0) return false;

  const toolRequests = getToolRequests(message);
  if (toolRequests.some(isFinalOutputToolRequest)) return false;

  const thinkingContent = getThinkingContent(message);
  const hasVisibleThinking = thinkingContent !== null && showThinking !== 'never';

  return toolRequests.length > 0 || hasVisibleThinking;
}

function extractWorkItemsFromMessage(
  message: Message,
  messageIndex: number,
  rowContext: MessageRowContext,
  toolCallNotifications: Map<string, NotificationEvent[]>,
  isStreaming: boolean,
  showThinking: ShowThinking | null
): WorkGroupItem[] {
  const items: WorkGroupItem[] = [];
  const timestamp = formatMessageTimestamp(message.created);
  const messageId = message.id ?? `msg-${messageIndex}-${message.created}`;

  const thinkingContent = getThinkingContent(message);
  if (thinkingContent && showThinking !== 'never') {
    items.push({
      kind: 'thinking',
      id: `${messageId}-thinking`,
      content: thinkingContent,
      timestamp,
      isStreaming: isStreaming && getToolRequests(message).length === 0,
    });
  }

  const toolRequests = getToolRequests(message);
  toolRequests.forEach((toolRequest, toolIndex) => {
    const toolState = rowContext.toolStates[toolIndex];
    if (!toolState) return;
    const hasResponse = toolState.response !== undefined;
    const isApprovalClicked = Boolean(
      toolState.confirmation && !toolState.isPending && hasResponse
    );
    items.push({
      kind: 'tool',
      id: toolRequest.id,
      toolRequest,
      toolResponse: toolState.response,
      notifications: toolCallNotifications.get(toolState.requestId),
      confirmationContent: toolState.confirmation,
      isPendingApproval: toolState.isPending,
      isApprovalClicked,
      isStreaming,
      timestamp,
    });
  });

  return items;
}

export function buildMessageListSegments(params: {
  displayedMessages: readonly DisplayedMessageEntry[];
  rowContexts: readonly MessageRowContext[];
  toolCallNotifications: Map<string, NotificationEvent[]>;
  isUserMessage: (message: Message) => boolean;
  hasSystemNotification: (message: Message) => boolean;
  hasModelChange: (message: Message, rowContext: MessageRowContext) => boolean;
  isStreamingMessage: boolean;
  totalMessageCount: number;
  showThinking: ShowThinking | null;
  hiddenBoundaryIndex?: number;
}): MessageListSegment[] {
  const {
    displayedMessages,
    rowContexts,
    toolCallNotifications,
    isUserMessage,
    hasSystemNotification,
    hasModelChange,
    isStreamingMessage,
    totalMessageCount,
    showThinking,
    hiddenBoundaryIndex,
  } = params;

  const segments: MessageListSegment[] = [];

  interface PendingRun {
    entries: Array<{ entry: DisplayedMessageEntry; displayedIndex: number }>;
    items: WorkGroupItem[];
    isStreaming: boolean;
  }

  let pendingRun: PendingRun | null = null;

  const flushRun = () => {
    if (!pendingRun) return;
    if (pendingRun.items.length >= 2) {
      const firstEntry = pendingRun.entries[0];
      const first = firstEntry.entry;
      const firstId = first.message.id ?? `msg-${first.index}-${first.message.created}`;
      segments.push({
        kind: 'work-group',
        key: `work-group-${firstId}`,
        firstDisplayedIndex: firstEntry.displayedIndex,
        items: pendingRun.items,
        isStreaming: pendingRun.isStreaming,
      });
    } else {
      for (const item of pendingRun.entries) {
        segments.push({
          kind: 'message',
          entry: item.entry,
          displayedIndex: item.displayedIndex,
        });
      }
    }
    pendingRun = null;
  };

  displayedMessages.forEach((entry, displayedIndex) => {
    if (hiddenBoundaryIndex !== undefined && displayedIndex === hiddenBoundaryIndex) {
      flushRun();
    }

    const { message, index } = entry;
    const isUser = isUserMessage(message);
    const rowContext = rowContexts[index];

    if (isToolResponseOnlyUserMessage(message, isUser)) {
      // Transparent bridge between consecutive work-only messages; renders nothing visually.
      return;
    }

    const isMessageStreaming =
      isStreamingMessage &&
      !isUser &&
      index === totalMessageCount - 1 &&
      message.role === 'assistant';

    const mergeable = isMergeableWorkOnlyAssistantMessage(
      message,
      rowContext,
      isUser,
      hasSystemNotification(message),
      hasModelChange(message, rowContext),
      showThinking
    );

    if (mergeable) {
      const messageItems = extractWorkItemsFromMessage(
        message,
        index,
        rowContext,
        toolCallNotifications,
        isMessageStreaming,
        showThinking
      );

      if (!pendingRun) {
        pendingRun = {
          entries: [{ entry, displayedIndex }],
          items: [...messageItems],
          isStreaming: isMessageStreaming,
        };
      } else {
        pendingRun.entries.push({ entry, displayedIndex });
        pendingRun.items.push(...messageItems);
        pendingRun.isStreaming = pendingRun.isStreaming || isMessageStreaming;
      }
      return;
    }

    flushRun();
    segments.push({
      kind: 'message',
      entry,
      displayedIndex,
    });
  });

  flushRun();
  return segments;
}
