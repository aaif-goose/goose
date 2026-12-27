import React from 'react';
import * as Popover from '@radix-ui/react-popover';
import {
  AlertTriangle,
  Gauge,
  TrendingDown,
  TrendingUp,
} from 'lucide-react';
import {
  formatResetsIn,
  formatUpcomingTimestamp,
  paceOf,
  paceRemainingPercent,
  remainingPercent,
  usageLimitDisplayPercent,
  type LimitPace,
} from '../../usage/format';
import type {
  ProviderUsageLimits,
  ProviderUsageWindow,
  UsageLimitsSnapshot,
} from '../../usage/types';
import { Tooltip, TooltipContent, TooltipTrigger } from '../../components/ui/Tooltip';
import { Skeleton } from '../../components/ui/skeleton';
import { cn } from '../../utils';
import { getProviderPresentation, ProviderMark } from './ProviderIcons';

const PACE_META: Record<LimitPace, { label: string; icon: typeof Gauge }> = {
  ahead: {
    label: 'Ahead of pace: spending faster than the window elapses',
    icon: TrendingUp,
  },
  on: {
    label: 'On pace with the window',
    icon: Gauge,
  },
  under: {
    label: 'Under pace: headroom left for the rest of the window',
    icon: TrendingDown,
  },
};

const PaceIcon: React.FC<{ pace: LimitPace }> = ({ pace }) => {
  const { label, icon: Icon } = PACE_META[pace];
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span
          role="img"
          aria-label={label}
          className="inline-flex items-center text-text-tertiary"
        >
          <Icon className="h-3.5 w-3.5" aria-hidden="true" />
        </span>
      </TooltipTrigger>
      <TooltipContent side="top">{label}</TooltipContent>
    </Tooltip>
  );
};

const DetailRow: React.FC<{ label: string; children: React.ReactNode }> = ({ label, children }) => (
  <div className="grid grid-cols-[5rem_minmax(0,1fr)] gap-x-3">
    <dt className="text-text-tertiary">{label}</dt>
    <dd className="min-w-0 tabular-nums text-text-primary">{children}</dd>
  </div>
);

const WindowCard: React.FC<{
  provider: ProviderUsageLimits;
  window: ProviderUsageWindow;
  color: string;
  now: number;
  showUsed: boolean;
}> = ({ provider, window, color, now, showUsed }) => {
  const remaining = remainingPercent(window);
  const displayed = usageLimitDisplayPercent(remaining, showUsed);
  const timeLeft = paceRemainingPercent(window, now);
  const pace = paceOf(window, now);
  const pacePercent = timeLeft === null ? null : usageLimitDisplayPercent(timeLeft, showUsed);
  const resetsRefill = formatResetsIn(window, now, 'refill');
  const resetsIn = formatResetsIn(window, now, 'in');
  const resetsAt = window.resetsAt ? formatUpcomingTimestamp(window.resetsAt, now) : null;

  const showRefillHatch = remaining < 100 && Boolean(window.resetsAt);
  const hatchWidth = 100 - remaining;
  const hatchPattern: React.CSSProperties = {
    backgroundImage: `repeating-linear-gradient(135deg, transparent 0 1px, ${color} 1px 2px, transparent 2px 50%)`,
    backgroundSize: '7px 7px',
  };

  const paceTickLeft =
    pacePercent !== null ? `clamp(3px, ${pacePercent}%, calc(100% - 3px))` : null;

  const ariaLabel = [
    `${provider.displayName} ${window.label}: ${displayed}% ${showUsed ? 'used' : 'left'}`,
    resetsIn ? `resets ${resetsIn}` : null,
    timeLeft !== null ? `${timeLeft}% of window left` : null,
  ]
    .filter(Boolean)
    .join(', ');

  return (
    <div
      data-testid={`limit-window-${provider.provider}-${window.id}`}
      className="grid items-center gap-x-6 gap-y-3 rounded-lg border border-border-secondary bg-background-primary p-4 md:grid-cols-[11rem_minmax(0,1fr)]"
    >
      <div className="flex flex-col gap-1">
        <span className="text-sm font-medium text-text-primary">{window.label}</span>
        <span className="flex items-baseline gap-2">
          <span className="text-3xl font-semibold leading-none tabular-nums text-text-primary">
            {displayed}%
          </span>
          <span className="inline-flex items-center gap-1.5 text-sm text-text-tertiary">
            <span>{showUsed ? 'used' : 'left'}</span>
            {pace ? <PaceIcon pace={pace} /> : null}
          </span>
        </span>
      </div>

      <Popover.Root>
        <Popover.Trigger asChild>
          <button
            type="button"
            aria-label={ariaLabel}
            className="relative h-8 w-full min-w-0 cursor-pointer overflow-hidden rounded-md bg-background-secondary text-left outline-none transition-shadow focus-visible:ring-2 focus-visible:ring-ring-primary"
          >
            {/* Filled allowance bar */}
            <div
              aria-hidden="true"
              className="absolute inset-y-0 left-0 overflow-hidden rounded-md transition-[width] duration-300"
              style={{ width: `${displayed}%` }}
            >
              <div
                className="absolute inset-0 opacity-35"
                style={{ backgroundColor: color }}
              />
              {showUsed && showRefillHatch && displayed > 0 ? (
                <div
                  className="absolute inset-y-0 right-0 opacity-20"
                  style={{
                    width: `${Math.min(100, (hatchWidth / displayed) * 100)}%`,
                    ...hatchPattern,
                  }}
                />
              ) : null}
            </div>

            {/* Diagonal hatched empty/refill area */}
            {!showUsed && showRefillHatch ? (
              <div
                aria-hidden="true"
                className="absolute inset-y-0 right-0 opacity-20"
                style={{
                  width: `${hatchWidth}%`,
                  ...hatchPattern,
                }}
              />
            ) : null}

            {/* Even-pace vertical marker */}
            {paceTickLeft !== null ? (
              <span
                aria-hidden="true"
                className="absolute inset-y-0 flex w-1.5 -translate-x-1/2 justify-center bg-background-primary py-0.5"
                style={{ left: paceTickLeft }}
              >
                <span className="w-0.5 rounded-full bg-text-primary" />
              </span>
            ) : null}

            {/* Reset countdown pill positioned away from the pace tick */}
            {resetsRefill ? (
              <div className="relative flex h-full w-full items-center px-2">
                <span
                  className={cn(
                    'inline-flex items-center rounded bg-background-primary/85 px-1.5 py-0.5 text-[11px] font-medium whitespace-nowrap tabular-nums text-text-primary shadow-xs',
                    pacePercent !== null
                      ? pacePercent > 50
                        ? 'mr-auto'
                        : 'ml-auto'
                      : 'ml-auto'
                  )}
                >
                  {resetsRefill}
                </span>
              </div>
            ) : null}
          </button>
        </Popover.Trigger>

        <Popover.Portal>
          <Popover.Content
            side="top"
            sideOffset={6}
            className="z-50 w-72 max-w-[calc(100vw-2rem)] rounded-xl border border-border-primary bg-background-primary p-3.5 text-xs shadow-lg outline-none"
          >
            <div className="flex flex-col gap-2.5">
              <div className="flex items-center gap-2 text-sm font-medium text-text-primary">
                <ProviderMark provider={provider.provider} className="h-4 w-4" />
                <span className="truncate">{provider.displayName}</span>
                {provider.plan ? (
                  <span className="ml-auto rounded-full bg-background-secondary px-2 py-0.5 text-[10px] font-medium text-text-secondary">
                    {provider.plan}
                  </span>
                ) : null}
              </div>

              {provider.email ? (
                <div className="truncate text-text-tertiary">{provider.email}</div>
              ) : null}

              <dl className="flex flex-col gap-1 border-t border-border-secondary pt-2.5">
                <DetailRow label="Window">{window.label}</DetailRow>
                <DetailRow label={showUsed ? 'Used' : 'Left'}>{displayed}%</DetailRow>
                {resetsAt ? (
                  <DetailRow label="Resets">
                    {resetsAt}
                    {resetsIn ? ` · ${resetsIn}` : ''}
                  </DetailRow>
                ) : null}
                {timeLeft !== null ? (
                  <DetailRow label="Even pace">
                    {showUsed
                      ? `${usageLimitDisplayPercent(timeLeft, true)}% used by now`
                      : `${timeLeft}% left by now`}
                  </DetailRow>
                ) : null}
              </dl>
            </div>
          </Popover.Content>
        </Popover.Portal>
      </Popover.Root>
    </div>
  );
};

export const UsageLimitsSection: React.FC<{
  snapshot: UsageLimitsSnapshot | null;
  loading: boolean;
  hiddenProviders: ReadonlySet<string>;
  now: number;
  showUsed: boolean;
}> = ({ snapshot, loading, hiddenProviders, now, showUsed }) => {
  if (loading && !snapshot) {
    return (
      <div className="flex flex-col gap-8" data-testid="usage-limits-skeleton">
        {[0, 1].map((group) => (
          <section key={group} className="flex flex-col gap-3">
            <div className="flex items-center gap-2">
              <Skeleton className="h-4 w-4 rounded-full" />
              <Skeleton className="h-4 w-24" />
            </div>
            {[0, 1].map((row) => (
              <div
                key={row}
                className="grid items-center gap-x-6 gap-y-3 rounded-lg border border-border-secondary p-4 md:grid-cols-[11rem_minmax(0,1fr)]"
              >
                <div className="flex flex-col gap-2">
                  <Skeleton className="h-4 w-20" />
                  <Skeleton className="h-7 w-24" />
                </div>
                <Skeleton className="h-8 w-full rounded-md" />
              </div>
            ))}
          </section>
        ))}
      </div>
    );
  }

  const visibleProviders = (snapshot?.providers ?? []).filter(
    (entry) => !hiddenProviders.has(entry.provider)
  );
  const providersWithWindows = visibleProviders.filter((entry) => entry.windows.length > 0);
  const notices = visibleProviders.flatMap((entry) => {
    if (entry.windows.length > 0) return [];
    if (!entry.installed || entry.unavailable?.reason === 'notInstalled') return [];
    if (entry.unavailable?.reason === 'unsupported' && !entry.unavailable.message) return [];
    const message = entry.unavailable?.message ?? 'Could not read subscription limits.';
    return [`${entry.displayName}: ${message}`];
  });

  if (providersWithWindows.length === 0 && notices.length === 0) {
    return (
      <div className="rounded-lg border border-border-secondary bg-background-secondary/40 px-5 py-8 text-center">
        <p className="text-sm font-medium text-text-primary">
          No provider reports subscription limits yet
        </p>
        <p className="mt-1 text-xs text-text-tertiary">
          Sign in to Claude Code, Antigravity CLI, or Codex CLI to track live session and weekly
          allowances here.
        </p>
      </div>
    );
  }

  return (
    <div
      className={cn(
        'flex flex-col gap-8 transition-opacity',
        loading && 'opacity-60'
      )}
    >
      {providersWithWindows.map((entry) => {
        const presentation = getProviderPresentation(entry.provider);
        return (
          <section
            key={entry.provider}
            data-testid={`limit-provider-${entry.provider}`}
            className="flex flex-col gap-3"
          >
            <div className="flex items-center gap-2">
              <ProviderMark provider={entry.provider} className="h-4 w-4" />
              <h2 className="text-sm font-medium text-text-primary">{entry.displayName}</h2>
              {entry.plan ? (
                <span className="rounded-full bg-background-secondary px-2 py-0.5 text-[11px] text-text-tertiary">
                  {entry.plan}
                </span>
              ) : null}
            </div>

            {entry.windows.map((window) => (
              <WindowCard
                key={`${entry.provider}:${window.id}`}
                provider={entry}
                window={window}
                color={presentation.color}
                now={now}
                showUsed={showUsed}
              />
            ))}
          </section>
        );
      })}

      {notices.length > 0 ? (
        <div
          role="status"
          className="flex items-start gap-2.5 rounded-lg border border-border-secondary bg-background-secondary/50 px-3.5 py-3 text-xs text-text-secondary"
        >
          <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-text-warning" />
          <div className="flex flex-col gap-1">
            {notices.map((notice) => (
              <span key={notice}>{notice}</span>
            ))}
          </div>
        </div>
      ) : null}
    </div>
  );
};
