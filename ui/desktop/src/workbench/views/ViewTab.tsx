import React, { useCallback, useEffect, useRef, useState } from 'react';
import type { CallToolResult } from '@modelcontextprotocol/sdk/types.js';
import {
  Bookmark,
  BookmarkCheck,
  ExternalLink,
  LayoutGrid,
  MessageSquare,
  RotateCw,
} from 'lucide-react';
import McpAppRenderer from '../../components/McpApps/McpAppRenderer';
import type { McpAppToolInput } from '../../components/McpApps/types';
import { cn } from '../../utils';
import {
  PATBEAM_VIEW_OPEN_LINK_EVENT,
  classifyAppLink,
  type PatbeamOpenTarget,
  type PatbeamViewOpenLinkDetail,
} from './patbeamLinkRouter';

export interface ViewTabProps {
  /** MCP App resource URI (e.g. `ui://apps/claim-chart`). */
  resourceUri: string;
  /** Goose extension name serving the view resource. */
  extensionName: string;
  /** Active ACP session ID used to read the resource and call view tools. */
  sessionId?: string | null;
  /** Optional MCP tool name associated with this view. */
  toolName?: string;
  /** Optional tool arguments forwarded to the app bridge. */
  toolInput?: McpAppToolInput;
  /** Optional tool result forwarded to `McpAppRenderer` as `toolResult`. */
  toolOutput?: CallToolResult;
  /** Optional cached HTML for instant initial render. */
  cachedHtml?: string;
  /** Human-readable view title shown in the subtle top bar. */
  title: string;
  /** Called when the view emits a valid `patbeam://open?...` passage link. */
  onOpenPassage?: (target: PatbeamOpenTarget) => void;
  /** Optional callback for the subtle "Ask agent" action in the view header. */
  onAskAgent?: (prompt: string) => void;
  /** Optional message append hook passed directly to `McpAppRenderer`. */
  append?: (text: string) => void;
  /** When `true`, shows a calm static "Kept" badge indicating the view is saved for other matters. */
  isKept?: boolean;
  /** Optional callback to save this matter view for use in other matters. */
  onKeep?: () => Promise<void> | void;
  /** Optional callback to detach this view into its own standalone OS window (e.g. for a second screen). */
  onPopOut?: () => Promise<void> | void;
  className?: string;
}

/**
 * Calm workbench tab surface for Goose / MCP Agent Views (ADR 0002 M1-T4).
 *
 * Wraps Goose's existing `McpAppRenderer` in `displayMode="inline"` filling 100%
 * of the pane with zero PiP chrome and a minimal 36px utility bar.
 */
export const ViewTab: React.FC<ViewTabProps> = ({
  resourceUri,
  extensionName,
  sessionId,
  toolName,
  toolInput,
  toolOutput,
  cachedHtml,
  title,
  onOpenPassage,
  onAskAgent,
  append,
  isKept,
  onKeep,
  onPopOut,
  className,
}) => {
  const paneRef = useRef<HTMLDivElement>(null);
  const keepRequestRef = useRef(0);
  const [reloadKey, setReloadKey] = useState(0);
  const [isKeeping, setIsKeeping] = useState(false);
  const [localKept, setLocalKept] = useState(false);
  const [keepError, setKeepError] = useState<string | null>(null);

  const effectiveIsKept = Boolean(isKept) || localKept;

  useEffect(() => {
    keepRequestRef.current += 1;
    setIsKeeping(false);
    setLocalKept(false);
    setKeepError(null);
  }, [resourceUri]);

  useEffect(() => {
    if (isKept) {
      setKeepError(null);
    }
  }, [isKept]);

  useEffect(() => {
    return () => {
      keepRequestRef.current += 1;
    };
  }, []);

  const handleReload = useCallback(() => {
    setReloadKey((prev) => prev + 1);
  }, []);

  const handleAskAgentClick = useCallback(() => {
    if (!onAskAgent) return;
    onAskAgent(`Regarding the "${title}" view (${resourceUri}): `);
  }, [onAskAgent, resourceUri, title]);

  const handleKeepClick = useCallback(async () => {
    if (!onKeep || isKeeping || effectiveIsKept) return;
    const requestId = ++keepRequestRef.current;
    setIsKeeping(true);
    setKeepError(null);
    try {
      await onKeep();
      if (keepRequestRef.current === requestId) {
        setLocalKept(true);
      }
    } catch (error) {
      if (keepRequestRef.current === requestId) {
        const message =
          error instanceof Error && error.message.trim()
            ? error.message.trim()
            : 'Could not save this view.';
        setKeepError(message);
      }
    } finally {
      if (keepRequestRef.current === requestId) {
        setIsKeeping(false);
      }
    }
  }, [effectiveIsKept, isKeeping, onKeep]);

  // Forward `McpAppRenderer`'s message channel to `append`, falling back to `onAskAgent`.
  const resolvedAppend = append ?? onAskAgent;

  // Listen for bubbling `patbeam:view-open-link` events dispatched by `McpAppRenderer`
  // when a guest view clicks a `patbeam://open?...` row.
  useEffect(() => {
    const el = paneRef.current;
    if (!el || !onOpenPassage) return;

    const handleViewOpenLink = (event: Event) => {
      const customEvent = event as CustomEvent<PatbeamViewOpenLinkDetail>;
      const rawUrl = customEvent.detail?.url;
      if (typeof rawUrl !== 'string') return;

      const classified = classifyAppLink(rawUrl);
      if (classified.kind === 'patbeam-open') {
        event.preventDefault();
        onOpenPassage(classified.target);
      }
    };

    el.addEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, handleViewOpenLink);
    return () => {
      el.removeEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, handleViewOpenLink);
    };
  }, [onOpenPassage]);

  return (
    <div
      ref={paneRef}
      className={cn(
        'flex h-full min-h-0 w-full min-w-0 flex-col bg-background-primary',
        className
      )}
    >
      {/* Subtle 36px craft utility bar */}
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border-primary bg-background-primary px-3">
        <LayoutGrid className="h-3.5 w-3.5 shrink-0 text-text-tertiary" aria-hidden="true" />
        <span
          className="min-w-0 truncate text-xs font-medium text-text-primary"
          title={title}
        >
          {title}
        </span>

        <div className="flex-1" />

        {keepError && !effectiveIsKept && (
          <span
            role="alert"
            title={keepError}
            className="max-w-[240px] truncate text-xs text-text-danger"
          >
            {keepError}
          </span>
        )}

        {effectiveIsKept ? (
          <span
            title="Saved for use in other matters"
            aria-label="Kept"
            className="inline-flex h-6 shrink-0 select-none items-center gap-1.5 rounded-full border border-border-primary bg-background-secondary/70 px-2.5 text-xs font-medium text-text-secondary"
          >
            <BookmarkCheck className="h-3 w-3 text-text-tertiary" aria-hidden="true" />
            <span>Kept</span>
          </span>
        ) : onKeep ? (
          <button
            type="button"
            onClick={handleKeepClick}
            disabled={isKeeping}
            title="Save this view so you can use it in other matters"
            className="inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full border border-border-primary bg-background-secondary px-2.5 text-xs font-medium text-text-secondary transition-colors hover:bg-background-tertiary hover:text-text-primary disabled:cursor-default disabled:opacity-60"
          >
            <Bookmark className="h-3 w-3 text-text-tertiary" aria-hidden="true" />
            <span>{isKeeping ? 'Keeping…' : 'Keep'}</span>
          </button>
        ) : null}

        {onAskAgent && (
          <button
            type="button"
            onClick={handleAskAgentClick}
            className="inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full border border-border-primary bg-background-secondary px-2.5 text-xs font-medium text-text-secondary transition-colors hover:bg-background-tertiary hover:text-text-primary"
          >
            <MessageSquare className="h-3 w-3 text-text-tertiary" aria-hidden="true" />
            <span>Ask agent</span>
          </button>
        )}

        {onPopOut && (
          <button
            type="button"
            onClick={() => void onPopOut()}
            title="Open in separate window"
            aria-label="Open in separate window"
            className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary"
          >
            <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
        )}

        <button
          type="button"
          onClick={handleReload}
          title="Reload view"
          aria-label="Reload view"
          className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary"
        >
          <RotateCw className="h-3.5 w-3.5" aria-hidden="true" />
        </button>
      </div>

      {/* Sandboxed MCP App body filling 100% of pane with zero PiP/fullscreen chrome */}
      <div
        className={cn(
          'relative min-h-0 w-full flex-1 overflow-hidden bg-background-primary',
          '[&>div]:h-full [&>div]:w-full',
          '[&_.mcp-app-container]:!m-0 [&_.mcp-app-container]:!h-full [&_.mcp-app-container]:!w-full',
          '[&_.mcp-app-container]:!rounded-none [&_.mcp-app-container]:!border-0',
          '[&_.mcp-app-container]:flex [&_.mcp-app-container]:flex-col',
          '[&_.mcp-app-container_.absolute.top-2.right-2]:hidden',
          '[&_.mcp-app-container_[aria-label="Picture-in-Picture"]]:hidden',
          '[&_.mcp-app-container_[aria-label="Fullscreen"]]:hidden',
          '[&_iframe]:!h-full [&_iframe]:!w-full'
        )}
      >
        <McpAppRenderer
          key={reloadKey}
          resourceUri={resourceUri}
          extensionName={extensionName}
          toolName={toolName}
          sessionId={sessionId}
          toolInput={toolInput}
          toolResult={toolOutput}
          cachedHtml={cachedHtml}
          append={resolvedAppend}
          displayMode="inline"
        />
      </div>
    </div>
  );
};

export default ViewTab;
