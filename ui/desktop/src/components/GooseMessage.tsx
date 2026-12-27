import { memo, useCallback, useMemo, useRef, type MouseEvent } from 'react';
import { AlertTriangle, ExternalLink, FileSpreadsheet, FileText } from 'lucide-react';
import ImagePreview from './ImagePreview';
import type { WorkspaceDocumentSummary } from '../utils/workspaceDocuments';
import type { AgentViewDescriptor } from '../workbench/views/agentViewExtractor';
import {
  extractMentionedWorkspaceDocuments,
  extractSourceChips,
  type SourceChip,
} from './workspace/extractMentionedFiles';
import { formatMessageTimestamp } from '../utils/timeUtils';
import MarkdownContent from './MarkdownContent';
import ThinkingContent from './ThinkingContent';
import ToolCallWithResponse from './ToolCallWithResponse';
import WorkGroup, { type WorkGroupItem } from './toolcalls/WorkGroup';
import { useWorkLogSettings } from './toolcalls/useWorkLogSettings';
import FinalOutputLine, { isFinalOutputToolRequest } from './FinalOutputLine';
import {
  getTextAndImageContent,
  getThinkingContent,
  getToolRequests,
  getToolConfirmationContent,
  getElicitationContent,
  type Message,
  type NotificationEvent,
  type OutputTokenLimitKind,
} from '../types/message';
import ToolCallConfirmation from './ToolCallConfirmation';
import ElicitationRequest from './ElicitationRequest';
import MessageCopyLink from './MessageCopyLink';
import MessageUsageStats from './MessageUsageStats';
import { getTextDirection } from '../utils/textDirection';
import { cn } from '../utils';
import type { ToolRenderState } from './messageRowContext';
import {
  STREAMING_RENDER_COOLDOWN_MS,
  useThrottledStreamingText,
} from '../hooks/useThrottledStreamingText';

const OUTPUT_TOKEN_LIMIT_NOTICES: Record<OutputTokenLimitKind, string> = {
  partial: "Response reached the model's output-token limit and may be incomplete.",
  empty: "Response reached the model's output-token limit before returning content.",
  reasoning:
    "Reasoning used the model's output-token budget before producing an answer. Resend your message or run /compact to continue.",
};

const MAX_STREAMING_MARKDOWN_LENGTH = 16_000;
const LARGE_STREAMING_RENDER_COOLDOWN_MS = 250;

function formatSourceChipTooltip(chip: SourceChip): string {
  const location = [chip.doc, chip.page !== undefined ? `p. ${chip.page}` : undefined]
    .filter(Boolean)
    .join(', ');
  const excerpt = chip.quote
    ? chip.quote.length > 140
      ? `“${chip.quote.slice(0, 139).trimEnd()}…”`
      : `“${chip.quote}”`
    : undefined;
  return [location, excerpt, 'Option-click to open beside'].filter(Boolean).join('\n');
}

interface GooseMessageProps {
  sessionId: string;
  message: Message;
  hideTimestamp: boolean;
  toolStates: readonly ToolRenderState[];
  toolNotifications: readonly (NotificationEvent[] | undefined)[];
  toolConfirmationShownInline: boolean;
  append: (value: string) => void;
  isStreaming: boolean;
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

function GooseMessage({
  sessionId,
  message,
  hideTimestamp,
  toolStates,
  toolNotifications,
  toolConfirmationShownInline,
  append,
  isStreaming,
  submitElicitationResponse,
  workspaceFiles,
  workingDir,
  onOpenDocument,
  onOpenSourceChip,
  onOpenView,
}: GooseMessageProps) {
  const contentRef = useRef<HTMLDivElement | null>(null);
  const { showThinking } = useWorkLogSettings();

  const outputTokenLimitReached = message.metadata.outputTokenLimitReached === true;
  const isOutputTokenLimitFallback =
    outputTokenLimitReached && message.metadata.fallbackContent === true;
  const { textContent, imagePaths: allImagePaths } = getTextAndImageContent(message);
  const displayText = isOutputTokenLimitFallback ? '' : textContent;
  const imagePaths = isOutputTokenLimitFallback ? [] : allImagePaths;
  const thinkingContent = isOutputTokenLimitFallback ? null : getThinkingContent(message);

  const timestamp = useMemo(() => formatMessageTimestamp(message.created), [message.created]);
  const toolRequests = getToolRequests(message);
  const hasProseOrImages = displayText.trim().length > 0 || imagePaths.length > 0;
  const shouldThrottleStreamingText =
    isStreaming && displayText.length > 0 && toolRequests.length === 0 && imagePaths.length === 0;
  const streamingRenderCooldownMs =
    displayText.length > MAX_STREAMING_MARKDOWN_LENGTH
      ? LARGE_STREAMING_RENDER_COOLDOWN_MS
      : STREAMING_RENDER_COOLDOWN_MS;
  const markdownText = useThrottledStreamingText(
    displayText,
    shouldThrottleStreamingText,
    streamingRenderCooldownMs
  );
  const toolConfirmationContent = getToolConfirmationContent(message);
  const messageDir = useMemo(() => getTextDirection(displayText) ?? undefined, [displayText]);
  const elicitationContent = getElicitationContent(message);
  const hasToolConfirmation = toolConfirmationContent !== undefined;
  const hasElicitation = elicitationContent !== undefined;
  const hasMessageDetails =
    message.metadata.usage != null || (message.metadata.operationLogs?.length ?? 0) > 0;
  const outputTokenLimitNotice =
    OUTPUT_TOKEN_LIMIT_NOTICES[
      message.metadata.outputTokenLimitKind ?? (isOutputTokenLimitFallback ? 'empty' : 'partial')
    ];
  const elicitationData =
    elicitationContent?.data.actionType === 'elicitation'
      ? (elicitationContent.data as typeof elicitationContent.data & {
          isSubmitted?: boolean;
          isCancelled?: boolean;
        })
      : undefined;

  const { regularToolItems, finalOutputEntries } = useMemo(() => {
    const regular: Extract<WorkGroupItem, { kind: 'tool' }>[] = [];
    const finalOutputs: Array<{
      id: string;
      response: ToolRenderState['response'];
    }> = [];

    toolRequests.forEach((toolRequest, toolIndex) => {
      const toolState = toolStates[toolIndex];
      if (!toolState) return;
      if (isFinalOutputToolRequest(toolRequest)) {
        finalOutputs.push({ id: toolRequest.id, response: toolState.response });
        return;
      }
      const hasResponse = toolState.response !== undefined;
      const isApprovalClicked = Boolean(
        toolState.confirmation && !toolState.isPending && hasResponse
      );
      regular.push({
        kind: 'tool',
        id: toolRequest.id,
        toolRequest,
        toolResponse: toolState.response,
        notifications: toolNotifications[toolIndex],
        confirmationContent: toolState.confirmation,
        isPendingApproval: toolState.isPending,
        isApprovalClicked,
        isStreaming,
        timestamp: hideTimestamp ? undefined : timestamp,
      });
    });

    return { regularToolItems: regular, finalOutputEntries: finalOutputs };
  }, [hideTimestamp, isStreaming, timestamp, toolNotifications, toolRequests, toolStates]);

  const mergeThinkingWithTools =
    Boolean(thinkingContent) &&
    showThinking !== 'never' &&
    !hasProseOrImages &&
    regularToolItems.length > 0;

  const combinedWorkItems = useMemo<WorkGroupItem[]>(() => {
    const items: WorkGroupItem[] = [];
    if (mergeThinkingWithTools && thinkingContent) {
      items.push({
        kind: 'thinking',
        id: `${message.id ?? message.created}-thinking`,
        content: thinkingContent,
        timestamp: hideTimestamp ? undefined : timestamp,
        isStreaming: false,
      });
    }
    items.push(...regularToolItems);
    return items;
  }, [hideTimestamp, mergeThinkingWithTools, message.created, message.id, regularToolItems, thinkingContent, timestamp]);

  const mentionedFiles = useMemo(() => {
    if (isStreaming || !workspaceFiles || workspaceFiles.length === 0 || !onOpenDocument) {
      return [];
    }
    return extractMentionedWorkspaceDocuments(message, workspaceFiles, workingDir);
  }, [isStreaming, message, onOpenDocument, workingDir, workspaceFiles]);

  const sourceChips = useMemo(() => {
    if (!displayText || !onOpenSourceChip) {
      return [];
    }
    return extractSourceChips(displayText);
  }, [displayText, onOpenSourceChip]);

  const handleMarkdownClickCapture = useCallback(
    (event: MouseEvent<HTMLDivElement>) => {
      if (!onOpenSourceChip) {
        return;
      }
      const target = event.target instanceof Element ? event.target : null;
      const anchor = target?.closest('a[href]');
      const href = anchor?.getAttribute('href');
      if (!href || !/^patbeam:\/\/open(?:[/?#]|$)/i.test(href)) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();

      const existing = sourceChips.find((chip) => chip.rawUrl === href);
      const parsed = existing ?? extractSourceChips(href)[0];
      if (!parsed) {
        return;
      }
      const anchorText = anchor?.textContent?.trim();
      onOpenSourceChip(
        !existing && anchorText ? { ...parsed, label: anchorText } : parsed,
        { beside: event.altKey }
      );
    },
    [onOpenSourceChip, sourceChips]
  );

  return (
    <div className="goose-message flex w-[90%] justify-start min-w-0">
      <div className="flex flex-col w-full min-w-0">
        {thinkingContent && !mergeThinkingWithTools && (
          <div className="group mb-1">
            <ThinkingContent
              content={thinkingContent}
              timestamp={
                !hasProseOrImages && toolRequests.length === 0 && !isStreaming && !hideTimestamp
                  ? timestamp
                  : undefined
              }
              isStreaming={isStreaming && !hasProseOrImages && toolRequests.length === 0}
            />
            {!hasProseOrImages && toolRequests.length === 0 && !isStreaming && hasMessageDetails && (
              <div className="flex items-center justify-end pt-0.5 transition-opacity duration-200 opacity-0 group-hover:opacity-100">
                <MessageUsageStats
                  usage={message.metadata.usage}
                  operationLogs={message.metadata.operationLogs}
                />
              </div>
            )}
          </div>
        )}

        {hasProseOrImages && (
          <div className="flex flex-col group">
            {displayText.trim() && (
              <div
                ref={contentRef}
                className="agent-message-bubble w-full"
                dir={messageDir}
                onClickCapture={handleMarkdownClickCapture}
              >
                <MarkdownContent content={markdownText} />
              </div>
            )}

            {imagePaths.length > 0 && (
              <div className="mt-4">
                {imagePaths.map((imagePath, index) => (
                  <ImagePreview key={index} src={imagePath} />
                ))}
              </div>
            )}

            {toolRequests.length === 0 && (
              <div className="relative flex items-center justify-between">
                {!isStreaming && (
                  <div className="text-xs font-mono text-text-secondary pt-1 transition-all duration-200 group-hover:-translate-y-4 group-hover:opacity-0">
                    {timestamp}
                  </div>
                )}
                {displayText.trim() && !isStreaming && (
                  <div className="absolute left-0 pt-1">
                    <MessageCopyLink text={displayText} contentRef={contentRef} />
                  </div>
                )}
                {!isStreaming && hasMessageDetails && (
                  <div className="pt-1 transition-opacity duration-200 opacity-0 group-hover:opacity-100">
                    <MessageUsageStats
                      usage={message.metadata.usage}
                      operationLogs={message.metadata.operationLogs}
                    />
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {(combinedWorkItems.length > 0 || finalOutputEntries.length > 0) && (
          <div className={cn(displayText && 'mt-1.5')}>
            <div className="relative flex flex-col w-full group">
              {combinedWorkItems.length >= 2 ? (
                <WorkGroup
                  sessionId={sessionId}
                  items={combinedWorkItems}
                  isStreaming={isStreaming}
                  append={append}
                  workingDir={workingDir}
                  onOpenView={onOpenView}
                />
              ) : (
                combinedWorkItems.map((item) =>
                  item.kind === 'tool' ? (
                    <div className="goose-message-tool" key={item.id}>
                      <ToolCallWithResponse
                        sessionId={sessionId}
                        isCancelledMessage={false}
                        toolRequest={item.toolRequest}
                        toolResponse={item.toolResponse}
                        notifications={item.notifications}
                        isStreamingMessage={isStreaming}
                        isPendingApproval={item.isPendingApproval}
                        append={append}
                        confirmationContent={item.confirmationContent}
                        isApprovalClicked={item.isApprovalClicked}
                        onOpenView={onOpenView}
                        workingDir={workingDir}
                        timestamp={!isStreaming && !hideTimestamp ? timestamp : undefined}
                      />
                    </div>
                  ) : null
                )
              )}

              {finalOutputEntries.length > 0 && (
                <div className="flex flex-col gap-1">
                  {finalOutputEntries.map((entry) => (
                    <div className="goose-message-tool" key={entry.id}>
                      <FinalOutputLine
                        toolResponse={entry.response}
                        isStreaming={isStreaming}
                      />
                    </div>
                  ))}
                </div>
              )}

              {!isStreaming && hasMessageDetails && (
                <div className="flex items-center justify-end pt-0.5 transition-opacity duration-200 opacity-0 group-hover:opacity-100">
                  <MessageUsageStats
                    usage={message.metadata.usage}
                    operationLogs={message.metadata.operationLogs}
                  />
                </div>
              )}
            </div>
          </div>
        )}

        {sourceChips.length > 0 && onOpenSourceChip && (
          <div className="mt-2.5 flex flex-wrap gap-1.5" data-testid="source-chips">
            {sourceChips.map((chip, index) => (
              <button
                key={`${chip.rawUrl}-${index}`}
                type="button"
                onClick={(event) => onOpenSourceChip(chip, { beside: event.altKey })}
                title={formatSourceChipTooltip(chip)}
                className="inline-flex max-w-[260px] items-center gap-1.5 rounded-full border border-border-secondary bg-background-secondary/70 px-2.5 py-1 text-xs font-medium text-text-primary transition-colors hover:border-border-primary hover:bg-background-secondary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
              >
                <FileText className="size-3 flex-none text-text-tertiary" aria-hidden="true" />
                <span className="truncate">{chip.label}</span>
              </button>
            ))}
          </div>
        )}

        {mentionedFiles.length > 0 && onOpenDocument && (
          <div className="mt-3 flex flex-wrap gap-2">
            {mentionedFiles.map((file) => {
              const Icon = file.kind === 'docx' ? FileSpreadsheet : FileText;
              const badge = file.ext.replace('.', '').toUpperCase() || 'FILE';
              return (
                <div
                  key={file.path}
                  className="group/filecard flex items-center gap-2 rounded-lg border border-border-primary bg-background-secondary/60 px-2.5 py-1.5 text-xs transition-colors hover:bg-background-secondary"
                >
                  <button
                    type="button"
                    onClick={() => onOpenDocument(file.path)}
                    className="flex min-w-0 items-center gap-2 text-left focus-visible:outline-none"
                    title={`Preview ${file.relativePath}`}
                  >
                    <Icon className="size-4 flex-shrink-0 text-text-secondary" />
                    <span className="max-w-[240px] truncate font-medium text-text-primary">
                      {file.name}
                    </span>
                    <span className="rounded bg-background-tertiary px-1.5 py-0.5 text-[10px] font-semibold tracking-wide text-text-secondary">
                      {badge}
                    </span>
                  </button>
                  {workingDir && (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        void window.electron.openWorkspaceDocumentExternal(workingDir, file.path);
                      }}
                      className="rounded p-1 text-text-secondary opacity-70 transition-opacity hover:bg-background-tertiary hover:text-text-primary group-hover/filecard:opacity-100"
                      title={file.kind === 'docx' ? 'Open in Word' : 'Open externally'}
                      aria-label={`Open ${file.name} externally`}
                    >
                      <ExternalLink className="size-3.5" />
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        )}

        {outputTokenLimitReached && (
          <div className="mt-2 flex items-start gap-1.5 text-xs text-text-secondary">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-yellow-600 dark:text-yellow-400" />
            <span>{outputTokenLimitNotice}</span>
          </div>
        )}

        {hasToolConfirmation && !toolConfirmationShownInline && (
          <ToolCallConfirmation
            sessionId={sessionId}
            isClicked={false}
            actionRequiredContent={toolConfirmationContent}
          />
        )}

        {hasElicitation && submitElicitationResponse && (
          <ElicitationRequest
            isCancelledMessage={elicitationData?.isCancelled === true}
            isClicked={elicitationData?.isSubmitted === true}
            actionRequiredContent={elicitationContent}
            onSubmit={submitElicitationResponse}
          />
        )}
      </div>
    </div>
  );
}

export default memo(GooseMessage);
