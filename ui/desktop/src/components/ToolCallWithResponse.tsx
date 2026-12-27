import React, { useMemo, useState } from 'react';
import { AppWindow, CircleAlert, ExternalLink } from 'lucide-react';
import type { CallToolResult } from '@modelcontextprotocol/sdk/types.js';
import { getToolActionIcon } from '../utils/toolIconMapping';
import { ToolCallArguments, type ToolCallArgumentValue } from './ToolCallArguments';
import MarkdownContent from './MarkdownContent';
import type {
  ContentBlock,
  LiveOutputNotificationParams,
  NotificationEvent,
  ToolConfirmationData,
  ToolRequestMessageContent,
  ToolResponseMessageContent,
} from '../types/message';
import { cn } from '../utils';
import { escapeBidiControls } from '../utils/textDirection';
import { TooltipWrapper } from './settings/providers/subcomponents/buttons/TooltipWrapper';
import McpAppRenderer from './McpApps/McpAppRenderer';
import ToolApprovalButtons from './ToolApprovalButtons';
import { defineMessages, useIntl } from '../i18n';
import {
  extractAgentViewFromToolCall,
  type AgentViewDescriptor,
} from '../workbench/views/agentViewExtractor';
import { ToolCallResponsePackages } from '../workbench/response';
import { offerFromToolCall } from '../workbench/response/offerFromToolCall';
import {
  WorkLogChevron,
  WorkLogDetails,
  WorkLogFilePath,
  WorkLogRow,
  WorkLogTimestamp,
} from './toolcalls/WorkLog';
import {
  extractToolCallInfo,
  formatToolCallLabel,
  prettyPrintToolText,
  resolveToolStatus,
  type ToolCallInfo,
  type ToolExecutionStatus,
} from './toolcalls/toolCallPresentation';
import { useWorkLogSettings } from './toolcalls/useWorkLogSettings';

const i18n = defineMessages({
  viewSubagentSession: {
    id: 'toolCallWithResponse.viewSubagentSession',
    defaultMessage: 'View subagent session',
  },
  code: {
    id: 'toolCallWithResponse.code',
    defaultMessage: 'Code',
  },
  toolResultAlt: {
    id: 'toolCallWithResponse.toolResultAlt',
    defaultMessage: 'Tool result',
  },
  activityCount: {
    id: 'toolCallWithResponse.activityCount',
    defaultMessage: 'Activity ({count})',
  },
  logs: {
    id: 'toolCallWithResponse.logs',
    defaultMessage: 'Logs',
  },
});

interface ToolGraphNode {
  tool: string;
  description: string;
  depends_on: number[];
}

type UiMeta = {
  ui?: {
    resourceUri?: string;
  };
  extensionName?: string;
  toolName?: string;
  toolNameIsActual?: boolean;
  subagent_session_id?: string;
};

type ToolResultValue = {
  content: ContentBlock[];
  structuredContent?: unknown;
  isError: boolean;
  _meta?: UiMeta;
};

type ToolResultWithMeta = {
  status?: string;
  value?: ToolResultValue & {
    _meta?: UiMeta;
  };
};

type ToolRequestWithMeta = ToolRequestMessageContent & {
  _meta?: UiMeta;
  toolCall: {
    status: 'success';
    value: {
      name: string;
      arguments?: Record<string, unknown>;
    };
  };
};

export interface ToolCallWithResponseProps {
  sessionId?: string;
  isCancelledMessage: boolean;
  toolRequest: ToolRequestMessageContent;
  toolResponse?: ToolResponseMessageContent;
  notifications?: NotificationEvent[];
  isStreamingMessage?: boolean;
  isPendingApproval: boolean;
  append?: (value: string) => void;
  confirmationContent?: ToolConfirmationData;
  isApprovalClicked?: boolean;
  onOpenView?: (view: AgentViewDescriptor) => void;
  workingDir?: string;
  timestamp?: string;
  suppressAttachments?: boolean;
  onExpandChange?: (expanded: boolean) => void;
}

function getSubagentSessionId(
  toolResponse?: ToolResponseMessageContent,
  notifications?: NotificationEvent[]
): string | null {
  const result = toolResponse?.toolResult as ToolResultWithMeta | undefined;
  const sessionId =
    result?.status === 'success' ? result?.value?._meta?.subagent_session_id : undefined;
  if (typeof sessionId === 'string') return sessionId;

  if (notifications) {
    for (const n of notifications) {
      const message = n.message as { method?: string; params?: Record<string, unknown> };
      if (message.method !== 'notifications/message') continue;
      const data = message.params?.data;
      if (data && typeof data === 'object' && 'type' in data && 'subagent_id' in data) {
        const record = data as Record<string, unknown>;
        if (record.type === 'subagent_tool_request' && typeof record.subagent_id === 'string') {
          return record.subagent_id;
        }
      }
    }
  }

  return null;
}

function getToolResultContent(toolResult: Record<string, unknown>): ContentBlock[] {
  if (toolResult.status === 'error') {
    return typeof toolResult.error === 'string' ? [{ type: 'text', text: toolResult.error }] : [];
  }
  if (toolResult.status !== 'success') {
    return [];
  }
  const value = toolResult.value as ToolResultValue;
  return value.content.filter((item) => {
    const annotations = (item as { annotations?: { audience?: string[] } }).annotations;
    return !annotations?.audience || annotations.audience.includes('user');
  });
}

interface McpAppWrapperProps {
  toolRequest: ToolRequestMessageContent;
  toolResponse?: ToolResponseMessageContent;
  sessionId: string;
  append?: (value: string) => void;
  onOpenView?: (view: AgentViewDescriptor) => void;
}

export function resolveMcpAppMetadata(
  responseMeta: UiMeta | undefined
): { resourceUri: string; extensionName: string; toolName: string } | null {
  const resourceUri = responseMeta?.ui?.resourceUri;
  const extensionName = responseMeta?.extensionName;
  const toolName = responseMeta?.toolName;
  if (resourceUri && extensionName && toolName) {
    const legacyPrefix = `${extensionName}__`;
    const actualToolName = responseMeta.toolNameIsActual
      ? toolName
      : toolName.startsWith(legacyPrefix)
        ? toolName.slice(legacyPrefix.length)
        : toolName;
    if (actualToolName) {
      return { resourceUri, extensionName, toolName: actualToolName };
    }
  }

  return null;
}

function McpAppWrapper({
  toolRequest,
  toolResponse,
  sessionId,
  append,
  onOpenView,
}: McpAppWrapperProps): React.ReactNode {
  const requestWithMeta = toolRequest as ToolRequestWithMeta;
  const resultWithMeta = toolResponse?.toolResult as ToolResultWithMeta | undefined;
  const responseMeta =
    resultWithMeta?.status === 'success' && resultWithMeta.value
      ? resultWithMeta.value._meta
      : undefined;
  const appMetadata = resolveMcpAppMetadata(responseMeta);

  const toolArguments =
    requestWithMeta.toolCall.status === 'success'
      ? requestWithMeta.toolCall.value.arguments
      : undefined;

  const toolInput = { arguments: toolArguments || {} };

  const toolResult =
    resultWithMeta?.status === 'success' && resultWithMeta.value
      ? (resultWithMeta.value as unknown as CallToolResult)
      : undefined;

  if (!appMetadata) return null;
  if (requestWithMeta.toolCall.status !== 'success') return null;

  const { resourceUri, extensionName, toolName } = appMetadata;
  const viewDescriptor = onOpenView
    ? extractAgentViewFromToolCall(toolRequest, toolResponse, sessionId)
    : null;

  return (
    <div className="mt-2">
      {onOpenView && viewDescriptor && (
        <div className="mb-1.5 flex items-center justify-end">
          <button
            type="button"
            onClick={() => onOpenView(viewDescriptor)}
            className="inline-flex h-6 items-center gap-1.5 rounded-full border border-border-secondary bg-background-secondary/70 px-2.5 text-xs font-medium text-text-secondary transition-colors hover:border-border-primary hover:bg-background-secondary hover:text-text-primary"
            data-testid="open-view-in-tab-button"
          >
            <AppWindow className="size-3 text-text-tertiary" aria-hidden="true" />
            <span>Open in tab</span>
          </button>
        </div>
      )}
      <McpAppRenderer
        resourceUri={resourceUri}
        toolInput={toolInput}
        toolResult={toolResult}
        extensionName={extensionName}
        toolName={toolName}
        sessionId={sessionId}
        append={append}
      />
    </div>
  );
}

export interface ToolCallAttachmentsProps {
  sessionId?: string;
  toolRequest: ToolRequestMessageContent;
  toolResponse?: ToolResponseMessageContent;
  isPendingApproval: boolean;
  confirmationContent?: ToolConfirmationData;
  isApprovalClicked?: boolean;
  append?: (value: string) => void;
  onOpenView?: (view: AgentViewDescriptor) => void;
  includeApprovalCard?: boolean;
}

export function hasToolCallAttachments(props: ToolCallAttachmentsProps): boolean {
  const info = extractToolCallInfo(props.toolRequest);
  if (!info) return false;
  if (props.includeApprovalCard && props.isPendingApproval && props.confirmationContent && props.sessionId) {
    return true;
  }
  if (offerFromToolCall(info.rawName, info.arguments, props.toolResponse?.toolResult)) {
    return true;
  }
  const resultWithMeta = props.toolResponse?.toolResult as ToolResultWithMeta | undefined;
  if (!props.isPendingApproval && Boolean(resultWithMeta?.value?._meta?.ui?.resourceUri) && props.sessionId) {
    return true;
  }
  if (
    !props.isPendingApproval &&
    props.onOpenView &&
    extractAgentViewFromToolCall(props.toolRequest, props.toolResponse, props.sessionId)
  ) {
    return true;
  }
  return false;
}

function InlineApprovalSection({
  sessionId,
  toolName,
  confirmationContent,
  isApprovalClicked,
}: {
  sessionId: string;
  toolName: string;
  confirmationContent: ToolConfirmationData;
  isApprovalClicked?: boolean;
}) {
  const approvedPath = toolName === 'write' ? confirmationContent.arguments.path : undefined;
  const displayedPath =
    typeof approvedPath === 'string' ? escapeBidiControls(JSON.stringify(approvedPath)) : undefined;

  return (
    <div className="border-t border-amber-500/30">
      {displayedPath !== undefined && (
        <code dir="ltr" className="block px-3 pt-2 whitespace-pre-wrap break-all text-xs">
          {displayedPath}
        </code>
      )}
      {confirmationContent.prompt && (
        <div className="bg-amber-50/10 px-3 py-2 text-sm text-amber-600 dark:text-amber-400">
          {confirmationContent.prompt}
        </div>
      )}
      <div className="px-3 pb-2">
        <ToolApprovalButtons
          data={{
            generation: confirmationContent.generation,
            id: confirmationContent.id,
            toolName: confirmationContent.toolName,
            prompt: confirmationContent.prompt ?? undefined,
            sessionId,
            isClicked: isApprovalClicked,
          }}
        />
      </div>
    </div>
  );
}

/**
 * Surfaces interactive tool outputs (inline approvals, Response Packages, MCP Apps,
 * and "Open in tab" chips) outside collapsed work groups so actionable UI is never hidden.
 */
export function ToolCallAttachments({
  sessionId,
  toolRequest,
  toolResponse,
  isPendingApproval,
  confirmationContent,
  isApprovalClicked,
  append,
  onOpenView,
  includeApprovalCard = false,
}: ToolCallAttachmentsProps) {
  const info = extractToolCallInfo(toolRequest);
  if (!info) return null;

  const resultWithMeta = toolResponse?.toolResult as ToolResultWithMeta | undefined;
  const hasMcpAppResourceURI = Boolean(resultWithMeta?.value?._meta?.ui?.resourceUri);
  const gooseAppView =
    !hasMcpAppResourceURI && onOpenView
      ? extractAgentViewFromToolCall(toolRequest, toolResponse, sessionId)
      : null;
  const shouldShowMcpContent = !isPendingApproval;
  const showStandaloneApprovalCard =
    includeApprovalCard && isPendingApproval && confirmationContent && sessionId;
  const label = formatToolCallLabel(info, 'loading');

  return (
    <>
      {showStandaloneApprovalCard && (
        <div className="mt-1.5 w-full overflow-hidden rounded-lg border border-amber-500/50 bg-amber-50/5 font-sans text-sm">
          <div className="px-3 py-2 text-xs font-medium text-text-primary">{label.fullText}</div>
          <InlineApprovalSection
            sessionId={sessionId}
            toolName={info.rawName}
            confirmationContent={confirmationContent}
            isApprovalClicked={isApprovalClicked}
          />
        </div>
      )}

      <ToolCallResponsePackages
        toolName={info.rawName}
        toolArguments={info.arguments}
        toolResult={toolResponse?.toolResult}
        onChoose={append}
      />

      {shouldShowMcpContent && hasMcpAppResourceURI && sessionId && (
        <McpAppWrapper
          toolRequest={toolRequest}
          toolResponse={toolResponse}
          sessionId={sessionId}
          append={append}
          onOpenView={onOpenView}
        />
      )}

      {shouldShowMcpContent && !hasMcpAppResourceURI && gooseAppView && onOpenView && (
        <div className="mt-1.5 flex items-center">
          <button
            type="button"
            onClick={() => onOpenView(gooseAppView)}
            className="inline-flex h-6 items-center gap-1.5 rounded-full border border-border-secondary bg-background-secondary/70 px-2.5 text-xs font-medium text-text-secondary transition-colors hover:border-border-primary hover:bg-background-secondary hover:text-text-primary"
            data-testid="open-view-in-tab-button"
          >
            <AppWindow className="size-3 text-text-tertiary" aria-hidden="true" />
            <span>Open {gooseAppView.title} in tab</span>
          </button>
        </div>
      )}
    </>
  );
}

interface Progress {
  progress: number;
  progressToken: string;
  total?: number;
  message?: string;
}

interface SubagentToolRequestData {
  type: 'subagent_tool_request';
  subagent_id: string;
  tool_call: {
    name: string;
    arguments?: { tool_graph?: ToolGraphNode[] };
  };
}

const isSubagentToolRequestData = (data: unknown): data is SubagentToolRequestData => {
  if (!data || typeof data !== 'object') return false;
  const record = data as Record<string, unknown>;
  if (record.type !== 'subagent_tool_request' || typeof record.subagent_id !== 'string') {
    return false;
  }
  if (!record.tool_call || typeof record.tool_call !== 'object') return false;
  return typeof (record.tool_call as Record<string, unknown>).name === 'string';
};

const formatSubagentToolCall = (data: SubagentToolRequestData): string => {
  const shortId = data.subagent_id?.split('_').pop() || data.subagent_id;
  const parts = data.tool_call.name.split('__').reverse();
  const toolName = parts[0] || 'unknown';
  const extensionName = parts.slice(1).reverse().join('__') || '';
  const toolGraph = data.tool_call.arguments?.tool_graph;

  if (
    ['execute_javascript', 'execute_typescript'].includes(toolName) &&
    toolGraph &&
    toolGraph.length > 0
  ) {
    const plural = toolGraph.length === 1 ? '' : 's';
    const header = `[subagent:${shortId}] ${toolGraph.length} tool call${plural} | ${toolName}`;
    const lines = toolGraph.map((node, idx) => {
      const deps =
        node.depends_on && node.depends_on.length > 0
          ? ` (uses ${node.depends_on.map((d) => d + 1).join(', ')})`
          : '';
      return `  ${idx + 1}. ${node.tool}: ${node.description}${deps}`;
    });
    return [header, ...lines].join('\n');
  }

  return extensionName
    ? `[subagent:${shortId}] ${toolName} | ${extensionName}`
    : `[subagent:${shortId}] ${toolName}`;
};

const logToString = (logMessage: NotificationEvent) => {
  const message = logMessage.message as { method: string; params: unknown };
  const params = message.params as Record<string, unknown>;

  if (
    params?.data &&
    typeof params.data === 'object' &&
    'type' in params.data &&
    params.data.type === 'subagent_tool_request' &&
    isSubagentToolRequestData(params.data)
  ) {
    return formatSubagentToolCall(params.data);
  }

  if (
    params?.data &&
    typeof params.data === 'object' &&
    'output' in params.data &&
    'stream' in params.data
  ) {
    return `[${params.data.stream}] ${params.data.output}`;
  }

  return typeof params?.data === 'string' ? params.data : JSON.stringify(params?.data);
};

const notificationToProgress = (notification: NotificationEvent): Progress => {
  const message = notification.message as { method: string; params: unknown };
  return message.params as Progress;
};

const liveOutputToString = (notifications: NotificationEvent[] | undefined): string =>
  notifications
    ?.filter((notification) => {
      const message = notification.message as { method?: string };
      return message.method === 'goose/live_output';
    })
    .flatMap((notification) => {
      const message = notification.message as { params?: LiveOutputNotificationParams };
      return message.params?.chunks.map((chunk) => chunk.output) ?? [];
    })
    .join('') ?? '';

const CODE_MODE_TOOL_NAMES = new Set([
  'execute_javascript',
  'code_execution__execute_javascript',
  'execute_typescript',
  'code_execution__execute_typescript',
]);

export default function ToolCallWithResponse({
  sessionId,
  isCancelledMessage,
  toolRequest,
  toolResponse,
  notifications,
  isStreamingMessage = false,
  isPendingApproval,
  append,
  confirmationContent,
  isApprovalClicked,
  onOpenView,
  workingDir,
  timestamp,
  suppressAttachments = false,
  onExpandChange,
}: ToolCallWithResponseProps) {
  const intl = useIntl();
  const { responseStyle } = useWorkLogSettings();
  const [manualExpanded, setManualExpanded] = useState<boolean | null>(null);

  const info = useMemo(() => extractToolCallInfo(toolRequest), [toolRequest]);
  const progressEntries = useMemo(() => {
    const progress = notifications
      ?.filter((notification) => {
        const message = notification.message as { method?: string };
        return message.method === 'notifications/progress';
      })
      .map(notificationToProgress)
      .reduce((map, item) => {
        const key = item.progressToken;
        if (!map.has(key)) map.set(key, []);
        map.get(key)!.push(item);
        return map;
      }, new Map<string, Progress[]>());

    return [...(progress?.values() || [])].map(
      (entries) => entries.sort((a, b) => b.progress - a.progress)[0]
    );
  }, [notifications]);

  if (!info) {
    return null;
  }

  const showInlineApproval = Boolean(
    !suppressAttachments && isPendingApproval && confirmationContent && sessionId
  );

  const approvedPath =
    info.rawName === 'write' ? confirmationContent?.arguments.path : undefined;
  const displayedPath =
    typeof approvedPath === 'string' ? escapeBidiControls(JSON.stringify(approvedPath)) : undefined;
  const effectiveInfo: ToolCallInfo =
    showInlineApproval && displayedPath !== undefined
      ? {
          ...info,
          arguments: { ...confirmationContent!.arguments, path: displayedPath },
        }
      : info;

  const status: ToolExecutionStatus = resolveToolStatus(toolResponse, isStreamingMessage);
  const label = formatToolCallLabel(effectiveInfo, status, workingDir);

  const toolResult = toolResponse?.toolResult as Record<string, unknown> | undefined;
  const toolResults = toolResult ? getToolResultContent(toolResult) : [];
  const liveOutput = toolResponse ? '' : liveOutputToString(notifications);

  const logs =
    notifications
      ?.filter((notification) => {
        const message = notification.message as { method?: string };
        return message.method === 'notifications/message';
      })
      .map(logToString) ?? [];

  const code = effectiveInfo.arguments.code as string | undefined;
  const toolGraph = effectiveInfo.arguments.tool_graph as ToolGraphNode[] | undefined;
  const isCodeMode =
    CODE_MODE_TOOL_NAMES.has(effectiveInfo.rawName) &&
    (typeof code === 'string' || Array.isArray(toolGraph));
  const hasArguments = Object.keys(effectiveInfo.arguments).length > 0;
  const subagentSessionId =
    status !== 'loading' ? getSubagentSessionId(toolResponse, notifications) : null;

  const hasLiveActivity =
    status === 'loading' &&
    (progressEntries.length > 0 || logs.length > 0 || liveOutput.length > 0);
  const hasVisibleResults = !isCancelledMessage && toolResults.length > 0;
  const hasDetails =
    isCodeMode ||
    hasArguments ||
    logs.length > 0 ||
    liveOutput.length > 0 ||
    (toolResults.length === 0 && progressEntries.length > 0) ||
    hasVisibleResults ||
    subagentSessionId !== null;

  const defaultExpanded = responseStyle === 'detailed' || hasLiveActivity;
  const isExpanded = manualExpanded === null ? defaultExpanded : manualExpanded;

  const toggleExpand = () => {
    if (!hasDetails) return;
    const next = !isExpanded;
    setManualExpanded(next);
    onExpandChange?.(next);
  };

  const ActionIcon = getToolActionIcon(label.action, effectiveInfo.rawName);
  const isError = status === 'error';
  const isLoading = status === 'loading';

  const iconElement = isError ? (
    <CircleAlert className="size-3.5 shrink-0 text-text-danger" aria-hidden="true" />
  ) : (
    <ActionIcon
      className={cn(
        'size-3.5 shrink-0 transition-colors',
        isLoading ? 'text-text-secondary' : 'text-text-tertiary'
      )}
      aria-hidden="true"
    />
  );

  const labelContent = (
    <span className="flex min-w-0 items-baseline gap-1.5">
      {label.filePath ? (
        <>
          {label.verb && (
            <span className={cn('shrink-0', isError && 'text-text-danger')}>{label.verb}</span>
          )}
          <WorkLogFilePath
            path={label.filePath}
            className={cn(isError && 'text-text-danger')}
          />
        </>
      ) : (
        <span className={cn('min-w-0 truncate', isError && 'text-text-danger')}>
          {label.verb ? (
            <>
              <span className="shrink-0">{label.verb} </span>
              <span className={cn(!isError && 'text-text-primary/85')}>{label.subject}</span>
            </>
          ) : (
            label.subject
          )}
          {label.secondary && (
            <span className="text-text-tertiary"> · {label.secondary}</span>
          )}
        </span>
      )}
    </span>
  );

  const wrappedLabel = label.tooltip ? (
    <TooltipWrapper tooltipContent={label.tooltip} side="top" align="start">
      {labelContent}
    </TooltipWrapper>
  ) : (
    labelContent
  );

  const row = (
    <WorkLogRow
      icon={iconElement}
      label={wrappedLabel}
      shimmer={isLoading}
      interactive={hasDetails}
      expanded={isExpanded}
      ariaLabel={isError ? `${label.fullText}, tool call failed` : label.fullText}
      onToggle={hasDetails ? toggleExpand : undefined}
      trailing={
        <>
          <WorkLogTimestamp timestamp={timestamp} />
          {hasDetails && <WorkLogChevron expanded={isExpanded} />}
        </>
      }
    >
      {isExpanded && hasDetails && (
        <WorkLogDetails followLive={isLoading && (liveOutput.length > 0 || logs.length > 0)}>
          {isCodeMode ? (
            <CodeModeInspector toolGraph={toolGraph} code={code} />
          ) : (
            hasArguments && (
              <ToolCallArguments
                args={effectiveInfo.arguments as Record<string, ToolCallArgumentValue>}
              />
            )
          )}

          {logs.length > 0 && (
            <div className="flex flex-col gap-1 border-t border-border-secondary/50 pt-1.5">
              <div className="text-[11px] font-medium text-text-tertiary">
                {(() => {
                  const subagentLogCount = logs.filter((l) => l.startsWith('[subagent:')).length;
                  return subagentLogCount > 0
                    ? intl.formatMessage(i18n.activityCount, { count: subagentLogCount })
                    : intl.formatMessage(i18n.logs);
                })()}
              </div>
              <div className="flex flex-col gap-1">
                {logs.map((log, i) => (
                  <SubagentLogEntry key={i} log={log} />
                ))}
              </div>
            </div>
          )}

          {liveOutput && (
            <pre
              className={cn(
                'font-mono text-xs leading-relaxed whitespace-pre-wrap break-words text-text-secondary',
                hasArguments && 'border-t border-border-secondary/50 pt-1.5'
              )}
            >
              {liveOutput}
            </pre>
          )}

          {toolResults.length === 0 &&
            progressEntries.length > 0 &&
            progressEntries.map((entry, index) => (
              <ProgressBar
                key={index}
                progress={entry.progress}
                total={entry.total}
                message={entry.message}
              />
            ))}

          {hasVisibleResults && (
            <div
              className={cn(
                'flex flex-col gap-2',
                (hasArguments || isCodeMode || logs.length > 0) &&
                  'border-t border-border-secondary/50 pt-1.5'
              )}
            >
              {toolResults.map((result, index) => (
                <ToolResultBlock key={index} result={result} isError={isError} />
              ))}
            </div>
          )}

          {subagentSessionId && (
            <button
              type="button"
              onClick={() => {
                window.electron.createChatWindow({
                  resumeSessionId: subagentSessionId,
                  viewType: 'pair',
                });
              }}
              className="inline-flex w-fit items-center gap-1.5 text-xs text-text-secondary transition-colors hover:text-text-primary cursor-pointer"
            >
              <ExternalLink className="size-3 shrink-0" aria-hidden="true" />
              <span>{intl.formatMessage(i18n.viewSubagentSession)}</span>
            </button>
          )}
        </WorkLogDetails>
      )}
    </WorkLogRow>
  );

  return (
    <>
      {showInlineApproval ? (
        <div className="w-full overflow-hidden rounded-lg border border-amber-500/50 bg-amber-50/5 font-sans text-sm">
          <div className="px-2 py-1">{row}</div>
          <InlineApprovalSection
            sessionId={sessionId!}
            toolName={effectiveInfo.rawName}
            confirmationContent={confirmationContent!}
            isApprovalClicked={isApprovalClicked}
          />
        </div>
      ) : (
        row
      )}

      {!suppressAttachments && (
        <ToolCallAttachments
          sessionId={sessionId}
          toolRequest={toolRequest}
          toolResponse={toolResponse}
          isPendingApproval={isPendingApproval}
          confirmationContent={confirmationContent}
          isApprovalClicked={isApprovalClicked}
          append={append}
          onOpenView={onOpenView}
        />
      )}
    </>
  );
}

function CodeModeInspector({
  toolGraph,
  code,
}: {
  toolGraph?: ToolGraphNode[];
  code?: string;
}) {
  const intl = useIntl();
  const graphLines = (toolGraph ?? []).map((node, index) => {
    const deps =
      node.depends_on.length > 0 ? ` (uses ${node.depends_on.map((d) => d + 1).join(', ')})` : '';
    return `${index + 1}. ${node.tool}: ${node.description}${deps}`;
  });

  return (
    <div className="flex flex-col gap-2">
      {graphLines.length > 0 && (
        <pre className="font-mono text-xs leading-relaxed whitespace-pre-wrap text-text-secondary">
          {graphLines.join('\n')}
        </pre>
      )}
      {code && (
        <div className="flex flex-col gap-1">
          <span className="text-[11px] font-medium text-text-tertiary">
            {intl.formatMessage(i18n.code)}
          </span>
          <MarkdownContent
            content={'```javascript\n' + code + '\n```'}
            className="max-w-full overflow-x-auto whitespace-pre-wrap text-xs"
          />
        </div>
      )}
    </div>
  );
}

function ToolResultBlock({ result, isError }: { result: ContentBlock; isError: boolean }) {
  const intl = useIntl();
  const hasText = (c: ContentBlock): c is ContentBlock & { text: string } =>
    'text' in c && typeof (c as Record<string, unknown>).text === 'string';

  const hasImage = (c: ContentBlock): c is ContentBlock & { data: string; mimeType: string } => {
    if (!('data' in c && 'mimeType' in c)) return false;
    const mimeType = (c as Record<string, unknown>).mimeType;
    return typeof mimeType === 'string' && mimeType.startsWith('image');
  };

  const hasResource = (c: ContentBlock): c is ContentBlock & { resource: unknown } =>
    'resource' in c;

  if (hasText(result)) {
    const formatted = prettyPrintToolText(result.text);
    if (!formatted) return null;
    return (
      <pre
        className={cn(
          'max-w-full overflow-x-auto font-mono text-xs leading-relaxed whitespace-pre-wrap break-words',
          isError ? 'text-text-danger' : 'text-text-secondary'
        )}
      >
        {formatted}
      </pre>
    );
  }

  if (hasImage(result)) {
    return (
      <img
        src={`data:${result.mimeType};base64,${result.data}`}
        alt={intl.formatMessage(i18n.toolResultAlt)}
        className="my-1 max-h-64 max-w-full rounded-md object-contain"
        onError={(e) => {
          console.error('Failed to load image');
          e.currentTarget.style.display = 'none';
        }}
      />
    );
  }

  if (hasResource(result)) {
    return (
      <pre className="max-w-full overflow-x-auto font-mono text-xs leading-relaxed whitespace-pre-wrap break-words text-text-secondary">
        {JSON.stringify(result, null, 2)}
      </pre>
    );
  }

  return null;
}

function SubagentLogEntry({ log }: { log: string }) {
  const subagentMatch = log.match(/^\[subagent:(\w+)\]\s*([\s\S]*)/);
  if (!subagentMatch) {
    return <span className="font-mono text-xs text-text-secondary">{log}</span>;
  }

  const [, , rest] = subagentMatch;
  const [firstLine, ...detailLines] = rest.split('\n');
  const parts = firstLine.split(' | ');
  const toolName = parts[0]?.trim() || firstLine;
  const extensionName = parts[1]?.trim();

  return (
    <div className="font-sans text-xs text-text-secondary">
      <span className="flex items-center gap-1.5">
        <span className="inline-block size-1.5 shrink-0 rounded-full bg-blue-400" />
        <span className="font-medium text-text-primary/85">{toolName}</span>
        {extensionName && <span className="text-text-tertiary">· {extensionName}</span>}
      </span>
      {detailLines.length > 0 && (
        <pre className="ml-3 mt-0.5 font-mono text-xs whitespace-pre-wrap text-text-tertiary">
          {detailLines.join('\n')}
        </pre>
      )}
    </div>
  );
}

const ProgressBar = ({ progress, total, message }: Omit<Progress, 'progressToken'>) => {
  const isDeterminate = typeof total === 'number';
  const percent = isDeterminate ? Math.min((progress / total!) * 100, 100) : 0;

  return (
    <div className="w-full space-y-1.5">
      {message && <div className="font-sans text-xs text-text-secondary">{message}</div>}
      <div className="relative h-1.5 w-full overflow-hidden rounded-full bg-background-secondary">
        {isDeterminate ? (
          <div
            className="h-full bg-text-secondary transition-all duration-300"
            style={{ width: `${percent}%` }}
          />
        ) : (
          <div className="absolute inset-0 animate-indeterminate bg-text-secondary" />
        )}
      </div>
    </div>
  );
};
