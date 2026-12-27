import React, { useId, useLayoutEffect, useRef } from 'react';
import { ChevronRight } from 'lucide-react';
import { cn } from '../../utils';

const FOCUS_RING =
  'rounded-md focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring-primary/70';

interface WorkLogLineContent {
  icon?: React.ReactNode;
  label: React.ReactNode;
  trailing?: React.ReactNode;
  wrapLabel?: boolean;
  shimmer?: boolean;
}

interface WorkLogHeaderProps extends WorkLogLineContent {
  interactive?: boolean;
  expanded?: boolean;
  controlsId?: string;
  ariaLabel?: string;
  onToggle?: () => void;
}

function WorkLogHeader({
  icon,
  label,
  trailing,
  wrapLabel = false,
  shimmer = false,
  interactive = false,
  expanded,
  controlsId,
  ariaLabel,
  onToggle,
}: WorkLogHeaderProps) {
  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (!interactive || !onToggle) return;
    if (event.target === event.currentTarget && (event.key === 'Enter' || event.key === ' ')) {
      event.preventDefault();
      onToggle();
    }
  };

  return (
    <div
      role={interactive ? 'button' : undefined}
      tabIndex={interactive ? 0 : undefined}
      aria-expanded={interactive ? expanded : undefined}
      aria-controls={interactive ? controlsId : undefined}
      aria-label={ariaLabel}
      onClick={interactive ? onToggle : undefined}
      onKeyDown={handleKeyDown}
      className={cn(
        'flex min-h-6 min-w-0 gap-1.5 rounded-md px-1 py-0.5 text-sm leading-relaxed select-none transition-colors',
        wrapLabel ? 'items-start' : 'items-center',
        interactive && 'cursor-pointer hover:bg-background-secondary/60',
        interactive && FOCUS_RING
      )}
    >
      {icon && (
        <span
          className={cn(
            'flex size-5 shrink-0 items-center justify-center',
            wrapLabel && 'mt-0.5'
          )}
        >
          {icon}
        </span>
      )}
      <div
        className={cn(
          'min-w-0 flex-1 text-text-secondary',
          !wrapLabel && 'truncate',
          shimmer && 'work-log-shimmer'
        )}
      >
        {label}
      </div>
      {trailing && <div className="flex shrink-0 items-center gap-1">{trailing}</div>}
    </div>
  );
}

export interface WorkLogRowProps extends WorkLogLineContent {
  interactive?: boolean;
  expanded?: boolean;
  ariaLabel?: string;
  onToggle?: () => void;
  className?: string;
  children?: React.ReactNode;
  'data-testid'?: string;
}

/**
 * Borderless work-log row modeled after T3 Code's WorkLogRow.
 * Uses a clickable header div rather than wrapping children in a button so
 * expanded content remains selectable and supports nested interactive controls.
 */
export function WorkLogRow({
  icon,
  label,
  trailing,
  wrapLabel = false,
  shimmer = false,
  interactive = false,
  expanded = false,
  ariaLabel,
  onToggle,
  className,
  children,
  'data-testid': dataTestId,
}: WorkLogRowProps) {
  const detailsId = useId();

  return (
    <div
      data-testid={dataTestId}
      className={cn('group/timeline-row relative w-full min-w-0 text-left', className)}
    >
      <WorkLogHeader
        icon={icon}
        label={label}
        trailing={trailing}
        wrapLabel={wrapLabel}
        shimmer={shimmer}
        interactive={interactive}
        expanded={expanded}
        controlsId={children ? detailsId : undefined}
        ariaLabel={ariaLabel}
        onToggle={onToggle}
      />
      {children ? <div id={detailsId}>{children}</div> : null}
    </div>
  );
}

export interface WorkLogButtonProps extends WorkLogLineContent {
  expanded?: boolean;
  ariaLabel?: string;
  onClick?: () => void;
  className?: string;
  'data-testid'?: string;
}

export function WorkLogButton({
  icon,
  label,
  trailing,
  wrapLabel = false,
  shimmer = false,
  expanded,
  ariaLabel,
  onClick,
  className,
  'data-testid': dataTestId,
}: WorkLogButtonProps) {
  return (
    <button
      type="button"
      data-testid={dataTestId}
      aria-expanded={expanded}
      aria-label={ariaLabel}
      onClick={onClick}
      className={cn(
        'group/timeline-row relative w-full min-w-0 cursor-pointer rounded-md px-1 py-0.5 text-left transition-colors hover:bg-background-secondary/60',
        FOCUS_RING,
        className
      )}
    >
      <div
        className={cn(
          'flex min-h-6 min-w-0 gap-1.5 text-sm leading-relaxed select-none',
          wrapLabel ? 'items-start' : 'items-center'
        )}
      >
        {icon && (
          <span
            className={cn(
              'flex size-5 shrink-0 items-center justify-center',
              wrapLabel && 'mt-0.5'
            )}
          >
            {icon}
          </span>
        )}
        <div
          className={cn(
            'min-w-0 flex-1 text-text-secondary',
            !wrapLabel && 'truncate',
            shimmer && 'work-log-shimmer'
          )}
        >
          {label}
        </div>
        {trailing && <div className="flex shrink-0 items-center gap-1">{trailing}</div>}
      </div>
    </button>
  );
}

export function WorkLogChevron({ expanded }: { expanded: boolean }) {
  return (
    <span className="flex size-4 shrink-0 items-center justify-center" aria-hidden="true">
      <ChevronRight
        className={cn(
          'size-3 shrink-0 text-text-tertiary opacity-70 transition-transform duration-150 group-hover/timeline-row:opacity-100',
          expanded && 'rotate-90'
        )}
      />
    </span>
  );
}

export function WorkLogTimestamp({
  timestamp,
  alwaysVisible = false,
}: {
  timestamp?: string;
  alwaysVisible?: boolean;
}) {
  if (!timestamp) return null;
  return (
    <span
      className={cn(
        'pointer-events-none absolute right-6 shrink-0 whitespace-nowrap text-xs text-text-tertiary tabular-nums opacity-0 transition-opacity',
        'group-hover/timeline-row:pointer-events-auto group-hover/timeline-row:static group-hover/timeline-row:opacity-100',
        'group-focus-within/timeline-row:pointer-events-auto group-focus-within/timeline-row:static group-focus-within/timeline-row:opacity-100',
        alwaysVisible && 'pointer-events-auto static opacity-100'
      )}
    >
      {timestamp}
    </span>
  );
}

const LIVE_EDGE_PX = 8;

export function WorkLogDetails({
  children,
  followLive = false,
  className,
}: {
  children: React.ReactNode;
  followLive?: boolean;
  className?: string;
}) {
  const scrollerRef = useRef<HTMLDivElement>(null);
  const atLiveEdgeRef = useRef(true);

  useLayoutEffect(() => {
    const scroller = scrollerRef.current;
    if (followLive && atLiveEdgeRef.current && scroller) {
      scroller.scrollTop = scroller.scrollHeight;
    }
  });

  return (
    <div
      ref={scrollerRef}
      onScroll={(event) => {
        const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
        atLiveEdgeRef.current = scrollHeight - scrollTop - clientHeight <= LIVE_EDGE_PX;
      }}
      onClick={(event) => event.stopPropagation()}
      onPointerDown={(event) => event.stopPropagation()}
      className={cn(
        'ms-6 mt-0.5 mb-1.5 flex max-h-80 cursor-auto flex-col gap-2 overflow-auto px-1 py-1 select-text',
        className
      )}
    >
      {children}
    </div>
  );
}

/**
 * Displays a file path while preserving the filename during narrow-pane truncation.
 */
export function WorkLogFilePath({
  path,
  className,
}: {
  path: string;
  className?: string;
}) {
  const slash = path.lastIndexOf('/');
  if (slash < 0) {
    return <span className={cn('truncate text-text-primary/90', className)}>{path}</span>;
  }

  const directory = path.slice(0, slash + 1);
  const filename = path.slice(slash + 1);

  return (
    <span className={cn('inline-flex min-w-0 max-w-full items-baseline overflow-hidden', className)}>
      <span className="min-w-0 truncate text-text-tertiary [direction:rtl]">
        <bdi dir="ltr">{directory}</bdi>
      </span>
      <span className="max-w-full shrink-0 truncate text-text-primary/90">{filename}</span>
    </span>
  );
}
