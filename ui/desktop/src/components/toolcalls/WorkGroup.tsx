import { memo, useCallback, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Brain, CircleAlert } from 'lucide-react';
import type {
  NotificationEvent,
  ToolConfirmationData,
  ToolRequestMessageContent,
  ToolResponseMessageContent,
} from '../../types/message';
import type { AgentViewDescriptor } from '../../workbench/views/agentViewExtractor';
import { cn } from '../../utils';
import { getToolActionIcon } from '../../utils/toolIconMapping';
import ThinkingContent from '../ThinkingContent';
import ToolCallWithResponse, { ToolCallAttachments } from '../ToolCallWithResponse';
import {
  WorkLogButton,
  WorkLogChevron,
  WorkLogFilePath,
  WorkLogTimestamp,
} from './WorkLog';
import {
  extractToolCallInfo,
  formatThoughtPreview,
  formatToolCallLabel,
  resolveToolStatus,
  summarizeWorkGroup,
  type WorkGroupSummaryEntry,
} from './toolCallPresentation';
import { useWorkLogSettings } from './useWorkLogSettings';

export type WorkGroupItem =
  | {
      kind: 'thinking';
      id: string;
      content: string;
      timestamp?: string;
      isStreaming: boolean;
    }
  | {
      kind: 'tool';
      id: string;
      toolRequest: ToolRequestMessageContent;
      toolResponse?: ToolResponseMessageContent;
      notifications?: NotificationEvent[];
      confirmationContent?: ToolConfirmationData;
      isPendingApproval: boolean;
      isApprovalClicked: boolean;
      isStreaming: boolean;
      timestamp?: string;
    };

export interface WorkGroupProps {
  sessionId: string;
  items: readonly WorkGroupItem[];
  isStreaming: boolean;
  append?: (value: string) => void;
  workingDir?: string;
  onOpenView?: (view: AgentViewDescriptor) => void;
  className?: string;
}

const BASE_LIST_MAX_HEIGHT_REM = 18;
const EXPANDED_INNER_ALLOWANCE_PX = 220;

function WorkGroupComponent({
  sessionId,
  items,
  isStreaming,
  append,
  workingDir,
  onOpenView,
  className,
}: WorkGroupProps) {
  const { responseStyle, showThinking } = useWorkLogSettings();
  const [manualExpanded, setManualExpanded] = useState<boolean | null>(null);
  const [expandedInnerCount, setExpandedInnerCount] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);
  const [scrollFades, setScrollFades] = useState<{ top: boolean; bottom: boolean }>({
    top: false,
    bottom: false,
  });

  const visibleItems = useMemo(
    () =>
      items.filter((item) => {
        if (item.kind === 'thinking') {
          return showThinking !== 'never';
        }
        return true;
      }),
    [items, showThinking]
  );

  const toolItems = useMemo(
    () => visibleItems.filter((item): item is Extract<WorkGroupItem, { kind: 'tool' }> => item.kind === 'tool'),
    [visibleItems]
  );

  const summaryEntries = useMemo<WorkGroupSummaryEntry[]>(() => {
    const entries: WorkGroupSummaryEntry[] = [];
    for (const item of visibleItems) {
      if (item.kind === 'thinking') {
        entries.push({
          kind: 'thinking',
          action: 'thinking',
          status: item.isStreaming ? 'loading' : 'success',
        });
        continue;
      }
      const info = extractToolCallInfo(item.toolRequest);
      if (!info) continue;
      const status = resolveToolStatus(item.toolResponse, item.isStreaming || isStreaming);
      const formatted = formatToolCallLabel(info, status, workingDir);
      entries.push({
        kind: 'tool',
        action: formatted.action,
        status,
        filePath: formatted.filePath,
        serverName: formatted.serverName,
      });
    }
    return entries;
  }, [isStreaming, visibleItems, workingDir]);

  const groupSummary = useMemo(() => summarizeWorkGroup(summaryEntries), [summaryEntries]);

  const defaultExpanded = responseStyle === 'detailed';
  const isExpanded = manualExpanded !== null ? manualExpanded : defaultExpanded;
  const isLive = isStreaming || groupSummary.isRunning;

  const updateScrollFades = useCallback(() => {
    const el = listRef.current;
    if (!el) return;
    const top = el.scrollTop > 2;
    const bottom = el.scrollHeight - el.clientHeight - el.scrollTop > 2;
    setScrollFades((prev) => (prev.top === top && prev.bottom === bottom ? prev : { top, bottom }));
  }, []);

  useLayoutEffect(() => {
    if (!isExpanded) return;
    updateScrollFades();
    const el = listRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(updateScrollFades);
    observer.observe(el);
    if (el.firstElementChild) {
      observer.observe(el.firstElementChild);
    }
    return () => observer.disconnect();
  }, [isExpanded, visibleItems.length, expandedInnerCount, updateScrollFades]);

  const handleInnerExpandChange = useCallback((expanded: boolean) => {
    setExpandedInnerCount((count) => Math.max(0, count + (expanded ? 1 : -1)));
  }, []);

  if (visibleItems.length === 0) {
    return null;
  }

  // Skip the group wrapper for a single bare tool call or single thinking block.
  if (visibleItems.length === 1) {
    const only = visibleItems[0];
    if (only.kind === 'thinking') {
      return (
        <div className={className}>
          <ThinkingContent
            content={only.content}
            timestamp={only.timestamp}
            isStreaming={only.isStreaming}
          />
        </div>
      );
    }
    return (
      <div className={className}>
        <ToolCallWithResponse
          sessionId={sessionId}
          isCancelledMessage={false}
          toolRequest={only.toolRequest}
          toolResponse={only.toolResponse}
          notifications={only.notifications}
          isStreamingMessage={only.isStreaming || isStreaming}
          isPendingApproval={only.isPendingApproval}
          append={append}
          confirmationContent={only.confirmationContent}
          isApprovalClicked={only.isApprovalClicked}
          onOpenView={onOpenView}
          workingDir={workingDir}
          timestamp={only.timestamp}
        />
      </div>
    );
  }

  const lastTimestamp = [...visibleItems].reverse().find((item) => item.timestamp)?.timestamp;

  // Determine the active step to display while streaming in collapsed mode.
  const activeLiveItem = (() => {
    for (let i = visibleItems.length - 1; i >= 0; i--) {
      const item = visibleItems[i];
      if (item.kind === 'tool' && !item.toolResponse) {
        return item;
      }
    }
    return visibleItems[visibleItems.length - 1];
  })();

  const renderHeader = () => {
    if (isLive && !isExpanded && activeLiveItem) {
      if (activeLiveItem.kind === 'thinking') {
        const preview = formatThoughtPreview(activeLiveItem.content);
        return (
          <WorkLogButton
            data-testid="work-group-live-row"
            expanded={false}
            shimmer
            ariaLabel={preview}
            onClick={() => setManualExpanded(true)}
            icon={<Brain className="size-3.5 shrink-0 text-text-secondary" aria-hidden="true" />}
            label={<span className="block truncate">{preview}</span>}
            trailing={<WorkLogChevron expanded={false} />}
          />
        );
      }

      const info = extractToolCallInfo(activeLiveItem.toolRequest);
      if (info) {
        const status = resolveToolStatus(activeLiveItem.toolResponse, true);
        const formatted = formatToolCallLabel(info, status, workingDir);
        const LiveIcon = getToolActionIcon(formatted.action, info.rawName);
        const failed = status === 'error';
        return (
          <WorkLogButton
            data-testid="work-group-live-row"
            expanded={false}
            shimmer={!failed}
            ariaLabel={formatted.fullText}
            onClick={() => setManualExpanded(true)}
            icon={
              failed ? (
                <CircleAlert className="size-3.5 shrink-0 text-text-danger" aria-hidden="true" />
              ) : (
                <LiveIcon className="size-3.5 shrink-0 text-text-secondary" aria-hidden="true" />
              )
            }
            label={
              formatted.filePath ? (
                <span className="flex min-w-0 items-baseline gap-1.5">
                  {formatted.verb && <span className="shrink-0">{formatted.verb}</span>}
                  <WorkLogFilePath path={formatted.filePath} />
                </span>
              ) : (
                <span className="block truncate">
                  {formatted.verb ? `${formatted.verb} ${formatted.subject}` : formatted.subject}
                  {formatted.secondary && (
                    <span className="text-text-tertiary"> · {formatted.secondary}</span>
                  )}
                </span>
              )
            }
            trailing={<WorkLogChevron expanded={false} />}
          />
        );
      }
    }

    const SummaryIcon = getToolActionIcon(groupSummary.primaryAction);
    const hasFailure = groupSummary.hasFailure;

    return (
      <WorkLogButton
        data-testid="work-group-toggle"
        expanded={isExpanded}
        shimmer={isLive && !hasFailure}
        ariaLabel={hasFailure ? `${groupSummary.summary}, tool call failed` : groupSummary.summary}
        onClick={() => setManualExpanded(!isExpanded)}
        icon={
          hasFailure ? (
            <CircleAlert className="size-3.5 shrink-0 text-text-danger" aria-hidden="true" />
          ) : (
            <SummaryIcon className="size-3.5 shrink-0 text-text-tertiary" aria-hidden="true" />
          )
        }
        label={
          <span className={cn('block truncate', hasFailure && 'text-text-danger')}>
            {groupSummary.summary}
          </span>
        }
        trailing={
          <>
            <WorkLogTimestamp timestamp={lastTimestamp} />
            <WorkLogChevron expanded={isExpanded} />
          </>
        }
      />
    );
  };

  const fadeClass =
    scrollFades.top && scrollFades.bottom
      ? 'work-group-fade-both'
      : scrollFades.top
        ? 'work-group-fade-top'
        : scrollFades.bottom
          ? 'work-group-fade-bottom'
          : undefined;

  return (
    <div className={cn('flex w-full min-w-0 flex-col', className)} data-testid="work-group">
      {renderHeader()}

      {isExpanded && (
        <div
          ref={listRef}
          onScroll={updateScrollFades}
          data-testid="work-group-list"
          style={{
            maxHeight: `calc(${BASE_LIST_MAX_HEIGHT_REM}rem + ${expandedInnerCount * EXPANDED_INNER_ALLOWANCE_PX}px)`,
          }}
          className={cn(
            'mt-0.5 flex flex-col gap-0.5 overflow-y-auto overflow-x-hidden pl-2',
            fadeClass
          )}
        >
          {visibleItems.map((item) =>
            item.kind === 'thinking' ? (
              <ThinkingContent
                key={item.id}
                content={item.content}
                timestamp={item.timestamp}
                isStreaming={item.isStreaming}
                showPreview
                onExpandChange={handleInnerExpandChange}
              />
            ) : (
              <ToolCallWithResponse
                key={item.id}
                sessionId={sessionId}
                isCancelledMessage={false}
                toolRequest={item.toolRequest}
                toolResponse={item.toolResponse}
                notifications={item.notifications}
                isStreamingMessage={item.isStreaming || isStreaming}
                isPendingApproval={item.isPendingApproval}
                append={append}
                confirmationContent={item.confirmationContent}
                isApprovalClicked={item.isApprovalClicked}
                onOpenView={onOpenView}
                workingDir={workingDir}
                timestamp={item.timestamp}
                suppressAttachments
                onExpandChange={handleInnerExpandChange}
              />
            )
          )}
        </div>
      )}

      {toolItems.map((item) => (
        <ToolCallAttachments
          key={`att-${item.id}`}
          sessionId={sessionId}
          toolRequest={item.toolRequest}
          toolResponse={item.toolResponse}
          isPendingApproval={item.isPendingApproval}
          confirmationContent={item.confirmationContent}
          isApprovalClicked={item.isApprovalClicked}
          append={append}
          onOpenView={onOpenView}
          includeApprovalCard
        />
      ))}
    </div>
  );
}

export default memo(WorkGroupComponent);
