import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import * as DropdownMenu from '@radix-ui/react-dropdown-menu';
import { Check, ChevronDown, RefreshCw, X } from 'lucide-react';
import {
  enumerateDays,
  enumerateHourStarts,
  formatCount,
  formatDateTimeShort,
  formatDayShort,
  formatHourShort,
  formatPercent,
  formatTokens,
  formatUsd,
  makeWindow,
} from '../../usage/format';
import type {
  UsageDailyTotals,
  UsageHourlyTotals,
  UsageLimitsSnapshot,
  UsageMetric,
  UsageSummary,
  UsageSummaryInput,
  UsageWindowDays,
} from '../../usage/types';
import { Skeleton } from '../../components/ui/skeleton';
import { cn } from '../../utils';
import { getProviderPresentation, ProviderMark } from './ProviderIcons';
import { UsageLimitsSection } from './UsageLimitsSection';
import { UsageModelDialog } from './UsageModelDialog';
import { UsageProviderChart } from './UsageProviderChart';
import { UsageShareBar, type ShareSegment } from './UsageShareBar';

const STORAGE_KEY = 'patbeam.usage.preferences.v1';

interface UsagePreferences {
  metric: UsageMetric;
  windowDays: UsageWindowDays;
  hiddenProviders: string[];
  showUsed: boolean;
}

const DEFAULT_PREFERENCES: UsagePreferences = {
  metric: 'limits',
  windowDays: 7,
  hiddenProviders: [],
  showUsed: false,
};

const WINDOW_OPTIONS: ReadonlyArray<{ days: UsageWindowDays; label: string }> = [
  { days: 1, label: 'Past 24h' },
  { days: 7, label: '7 days' },
  { days: 30, label: '30 days' },
  { days: 90, label: '90 days' },
];

const METRIC_OPTIONS: ReadonlyArray<{ value: UsageMetric; label: string }> = [
  { value: 'cost', label: 'Cost' },
  { value: 'tokens', label: 'Tokens' },
  { value: 'limits', label: 'Limits' },
];

const TYPE_COLORS = {
  input: 'color-mix(in oklab, var(--color-text-primary) 60%, var(--color-background-primary))',
  cacheRead: 'color-mix(in oklab, var(--color-text-primary) 30%, var(--color-background-primary))',
  cacheWrite: 'color-mix(in oklab, var(--color-text-primary) 75%, var(--color-background-primary))',
  output: 'var(--color-text-primary)',
  other: 'color-mix(in oklab, var(--color-text-primary) 45%, var(--color-background-primary))',
};

function readPreferences(): UsagePreferences {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return DEFAULT_PREFERENCES;
    const parsed = JSON.parse(raw) as Partial<UsagePreferences>;
    const metric: UsageMetric =
      parsed.metric === 'cost' || parsed.metric === 'tokens' || parsed.metric === 'limits'
        ? parsed.metric
        : DEFAULT_PREFERENCES.metric;
    const windowDays: UsageWindowDays =
      parsed.windowDays === 1 ||
      parsed.windowDays === 7 ||
      parsed.windowDays === 30 ||
      parsed.windowDays === 90
        ? parsed.windowDays
        : DEFAULT_PREFERENCES.windowDays;
    const hiddenProviders = Array.isArray(parsed.hiddenProviders)
      ? parsed.hiddenProviders.filter((p): p is string => typeof p === 'string')
      : [];
    return {
      metric,
      windowDays,
      hiddenProviders,
      showUsed: parsed.showUsed === true,
    };
  } catch {
    return DEFAULT_PREFERENCES;
  }
}

function savePreferences(prefs: UsagePreferences): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // ignore storage errors
  }
}

function filterSummaryByProviders(
  summary: UsageSummary,
  hiddenProviders: ReadonlySet<string>
): UsageSummary {
  if (hiddenProviders.size === 0) return summary;

  const models = summary.models.filter((m) => !hiddenProviders.has(m.provider));
  const providers = summary.providers.filter((p) => !hiddenProviders.has(p.provider));
  const costUsd = providers.reduce((sum, p) => sum + p.costUsd, 0);
  const totalTokens = providers.reduce((sum, p) => sum + p.totalTokens, 0);
  const sessions = providers.reduce((sum, p) => sum + p.sessions, 0);
  const uncachedInputTokens = models.reduce((sum, m) => sum + m.tokens.uncachedInputTokens, 0);
  const cachedInputTokens = models.reduce((sum, m) => sum + m.tokens.cachedInputTokens, 0);
  const cacheWriteTokens = models.reduce((sum, m) => sum + m.tokens.cacheWriteTokens, 0);
  const outputTokens = models.reduce((sum, m) => sum + m.tokens.outputTokens, 0);
  const unpricedTokens = models.reduce((sum, m) => sum + m.unpricedTokens, 0);

  const renormalizeDaily = (entries: readonly UsageDailyTotals[]): UsageDailyTotals[] =>
    entries.map((entry) => {
      const nextByProvider: UsageDailyTotals['byProvider'] = {};
      let dayCost = 0;
      let dayTokens = 0;
      for (const [key, bucket] of Object.entries(entry.byProvider)) {
        if (hiddenProviders.has(key)) continue;
        nextByProvider[key] = bucket;
        dayCost += bucket.costUsd;
        dayTokens += bucket.totalTokens;
      }
      return { day: entry.day, costUsd: dayCost, totalTokens: dayTokens, byProvider: nextByProvider };
    });

  const renormalizeHourly = (entries: readonly UsageHourlyTotals[]): UsageHourlyTotals[] =>
    entries.map((entry) => {
      const nextByProvider: UsageHourlyTotals['byProvider'] = {};
      let hourCost = 0;
      let hourTokens = 0;
      for (const [key, bucket] of Object.entries(entry.byProvider)) {
        if (hiddenProviders.has(key)) continue;
        nextByProvider[key] = bucket;
        hourCost += bucket.costUsd;
        hourTokens += bucket.totalTokens;
      }
      return {
        hourStart: entry.hourStart,
        costUsd: hourCost,
        totalTokens: hourTokens,
        byProvider: nextByProvider,
      };
    });

  return {
    ...summary,
    sessions,
    costUsd,
    totalTokens,
    uncachedInputTokens,
    cachedInputTokens,
    cacheWriteTokens,
    outputTokens,
    unpricedTokens,
    unpricedShare: totalTokens > 0 ? unpricedTokens / totalTokens : 0,
    providers: providers.map((p) => ({
      ...p,
      costShare: costUsd > 0 ? p.costUsd / costUsd : 0,
      tokenShare: totalTokens > 0 ? p.totalTokens / totalTokens : 0,
    })),
    models: models.map((m) => ({
      ...m,
      costShare: costUsd > 0 ? m.costUsd / costUsd : 0,
      tokenShare: totalTokens > 0 ? m.totalTokens / totalTokens : 0,
    })),
    daily: renormalizeDaily(summary.daily),
    hourly: renormalizeHourly(summary.hourly),
  };
}

const MetricKpi: React.FC<{ label: string; value: string }> = ({ label, value }) => (
  <div className="flex min-w-0 flex-col gap-0.5">
    <dt className="text-xs text-text-tertiary">{label}</dt>
    <dd className="text-base font-medium tabular-nums text-text-primary">{value}</dd>
  </div>
);

const UsageOverviewSkeleton: React.FC = () => (
  <div className="flex flex-col gap-6" data-testid="usage-overview-skeleton">
    <section className="grid gap-6 lg:grid-cols-[minmax(0,18rem)_minmax(0,1fr)]">
      <div className="flex flex-col gap-5">
        <div className="flex flex-col gap-1.5">
          <Skeleton className="h-10 w-36" />
          <Skeleton className="h-4 w-32" />
        </div>
        {[0, 1, 2].map((idx) => (
          <div key={idx} className="flex flex-col gap-1">
            <div className="flex items-center justify-between gap-4">
              <Skeleton className="h-4 w-28" />
              <Skeleton className="h-4 w-14" />
            </div>
            <Skeleton className="h-3.5 w-40" />
          </div>
        ))}
      </div>
      <div className="flex flex-col gap-3">
        <Skeleton className="h-4 w-28" />
        <Skeleton className="h-56 w-full" />
      </div>
    </section>
    <div className="grid grid-cols-2 gap-x-6 gap-y-4 md:grid-cols-5">
      {[0, 1, 2, 3, 4].map((idx) => (
        <div key={idx} className="flex flex-col gap-1">
          <Skeleton className="h-3.5 w-24" />
          <Skeleton className="h-6 w-16" />
        </div>
      ))}
    </div>
    <Skeleton className="h-44 w-full" />
  </div>
);

export interface UsageViewProps {
  onClose?: () => void;
}

export const UsageView: React.FC<UsageViewProps> = ({ onClose }) => {
  const [preferences, setPreferences] = useState<UsagePreferences>(readPreferences);
  const [windowInput, setWindowInput] = useState<UsageSummaryInput>(() =>
    makeWindow(preferences.windowDays, new Date(), preferences.windowDays === 1 ? 'hour' : 'day')
  );
  const [summary, setSummary] = useState<UsageSummary | null>(null);
  const [summaryLoading, setSummaryLoading] = useState(false);
  const [summaryError, setSummaryError] = useState<string | null>(null);

  const [limits, setLimits] = useState<UsageLimitsSnapshot | null>(null);
  const [limitsLoading, setLimitsLoading] = useState(false);
  const [limitsNow, setLimitsNow] = useState(() => Date.now());

  const [breakdown, setBreakdown] = useState<'model' | 'time'>('model');
  const [selectedModelKey, setSelectedModelKey] = useState<string | null>(null);
  const refreshingRef = useRef(false);

  const metric = preferences.metric;
  const windowDays = preferences.windowDays;
  const showingLimits = metric === 'limits';
  const hiddenProviders = useMemo(
    () => new Set(preferences.hiddenProviders),
    [preferences.hiddenProviders]
  );

  const updatePreferences = useCallback((patch: Partial<UsagePreferences>) => {
    setPreferences((prev) => {
      const next = { ...prev, ...patch };
      savePreferences(next);
      return next;
    });
  }, []);

  const selectWindow = useCallback(
    (days: UsageWindowDays) => {
      updatePreferences({ windowDays: days });
      setWindowInput(makeWindow(days, new Date(), days === 1 ? 'hour' : 'day'));
    },
    [updatePreferences]
  );

  const selectMetric = useCallback(
    (nextMetric: UsageMetric) => {
      if (nextMetric === 'limits') {
        setLimitsNow(Date.now());
      }
      updatePreferences({ metric: nextMetric });
    },
    [updatePreferences]
  );

  const fetchSummary = useCallback(async (input: UsageSummaryInput) => {
    const api = window.electron?.usage;
    if (!api) return;
    setSummaryLoading(true);
    setSummaryError(null);
    try {
      const next = await api.getSummary(input);
      setSummary(next);
    } catch (error) {
      setSummaryError(error instanceof Error ? error.message : 'Could not load usage summary.');
    } finally {
      setSummaryLoading(false);
    }
  }, []);

  const fetchLimits = useCallback(async (fresh = false) => {
    const api = window.electron?.usage;
    if (!api) return;
    setLimitsLoading(true);
    try {
      const next = await api.getLimits({ fresh });
      setLimits(next);
      setLimitsNow(Date.now());
    } catch {
      // keep previous snapshot if refresh fails
    } finally {
      setLimitsLoading(false);
    }
  }, []);

  useEffect(() => {
    void fetchSummary(windowInput);
  }, [fetchSummary, windowInput]);

  useEffect(() => {
    if (showingLimits) {
      void fetchLimits(false);
    }
  }, [showingLimits, fetchLimits]);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      const target = event.target;
      if (
        target instanceof HTMLElement &&
        (target.tagName === 'INPUT' ||
          target.tagName === 'TEXTAREA' ||
          target.tagName === 'SELECT' ||
          target.isContentEditable)
      ) {
        return;
      }
      if (event.key === '1') {
        selectMetric('cost');
      } else if (event.key === '2') {
        selectMetric('tokens');
      } else if (event.key === '3') {
        selectMetric('limits');
      } else if (event.key === 'Escape' && !selectedModelKey && onClose) {
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [onClose, selectMetric, selectedModelKey]);

  const handleRefresh = useCallback(() => {
    if (refreshingRef.current) return;
    refreshingRef.current = true;
    const finish = () => {
      refreshingRef.current = false;
    };
    if (showingLimits) {
      void fetchLimits(true).finally(finish);
      return;
    }
    const nextWindow = makeWindow(windowDays, new Date(), windowDays === 1 ? 'hour' : 'day');
    setWindowInput(nextWindow);
    void fetchSummary(nextWindow).finally(finish);
  }, [fetchLimits, fetchSummary, showingLimits, windowDays]);

  const allProviderKeys = useMemo(() => {
    const keys = new Set<string>();
    for (const p of summary?.providers ?? []) keys.add(p.provider);
    for (const p of limits?.providers ?? []) {
      if (p.installed || p.windows.length > 0) keys.add(p.provider);
    }
    return [...keys];
  }, [summary, limits]);

  const filteredSummary = useMemo(
    () => (summary ? filterSummaryByProviders(summary, hiddenProviders) : null),
    [summary, hiddenProviders]
  );

  const days = useMemo(
    () => enumerateDays(windowInput.sinceDay, windowInput.untilDay),
    [windowInput.sinceDay, windowInput.untilDay]
  );
  const hours = useMemo(
    () =>
      windowInput.sinceTime && windowInput.untilTime
        ? enumerateHourStarts(windowInput.sinceTime, windowInput.untilTime)
        : [],
    [windowInput.sinceTime, windowInput.untilTime]
  );

  const windowLabel = useMemo(() => {
    if (windowInput.resolution === 'hour' && windowInput.sinceTime && windowInput.untilTime) {
      return `${formatDateTimeShort(windowInput.sinceTime, windowInput.timeZone)} to ${formatDateTimeShort(windowInput.untilTime, windowInput.timeZone)}`;
    }
    return `${formatDayShort(windowInput.sinceDay)} to ${formatDayShort(windowInput.untilDay)}`;
  }, [windowInput]);

  const visibleProviderCount = allProviderKeys.filter((key) => !hiddenProviders.has(key)).length;
  const providerFilterLabel =
    hiddenProviders.size === 0 || visibleProviderCount === allProviderKeys.length
      ? 'All providers'
      : visibleProviderCount === 0
        ? 'No providers'
        : visibleProviderCount === 1
          ? getProviderPresentation(
              allProviderKeys.find((key) => !hiddenProviders.has(key)) ?? ''
            ).label
          : `${visibleProviderCount} providers`;

  const isRefreshing = showingLimits ? limitsLoading : summaryLoading;

  const activeProviders = useMemo(
    () => (filteredSummary?.providers ?? []).map((p) => p.provider),
    [filteredSummary]
  );

  const rankedProviders = useMemo(() => {
    const list = filteredSummary?.providers ?? [];
    const field = metric === 'tokens' ? 'totalTokens' : 'costUsd';
    return [...list].sort((a, b) => b[field] - a[field]);
  }, [filteredSummary, metric]);

  const breakdownModels = useMemo(() => {
    const list = filteredSummary?.models ?? [];
    if (metric === 'tokens') {
      return [...list].sort((a, b) => b.totalTokens - a.totalTokens || b.costUsd - a.costUsd);
    }
    return list;
  }, [filteredSummary, metric]);

  const breakdownPeak = useMemo(
    () =>
      breakdownModels.reduce(
        (peak, m) => Math.max(peak, metric === 'tokens' ? m.totalTokens : m.costUsd),
        0
      ),
    [breakdownModels, metric]
  );

  const breakdownPeriods: Array<UsageDailyTotals | UsageHourlyTotals> = useMemo(() => {
    if (!filteredSummary) return [];
    const list =
      windowInput.resolution === 'hour' ? filteredSummary.hourly : filteredSummary.daily;
    return [...list].reverse();
  }, [filteredSummary, windowInput.resolution]);

  const selectedModel = useMemo(
    () =>
      selectedModelKey && filteredSummary
        ? filteredSummary.models.find((m) => `${m.provider}:${m.model}` === selectedModelKey) ??
          null
        : null,
    [filteredSummary, selectedModelKey]
  );

  const tokenSegments: ShareSegment[] = useMemo(() => {
    if (!filteredSummary) return [];
    return [
      { label: 'Input', value: filteredSummary.uncachedInputTokens, color: TYPE_COLORS.input },
      { label: 'Cache read', value: filteredSummary.cachedInputTokens, color: TYPE_COLORS.cacheRead },
      { label: 'Cache write', value: filteredSummary.cacheWriteTokens, color: TYPE_COLORS.cacheWrite },
      { label: 'Output', value: filteredSummary.outputTokens, color: TYPE_COLORS.output },
    ];
  }, [filteredSummary]);

  const costSegments: ShareSegment[] = useMemo(() => {
    if (!filteredSummary) return [];
    const { categoryCost } = filteredSummary;
    return [
      { label: 'Input', value: categoryCost.input, color: TYPE_COLORS.input },
      { label: 'Cache read', value: categoryCost.cacheRead, color: TYPE_COLORS.cacheRead },
      { label: 'Cache write', value: categoryCost.cacheWrite, color: TYPE_COLORS.cacheWrite },
      { label: 'Output', value: categoryCost.output, color: TYPE_COLORS.output },
      {
        label: 'Other',
        value: categoryCost.unsplit >= 0.005 ? categoryCost.unsplit : 0,
        color: TYPE_COLORS.other,
      },
    ];
  }, [filteredSummary]);

  return (
    <div
      data-testid="usage-view"
      className="flex h-full min-h-0 w-full flex-col bg-background-primary text-text-primary"
    >
      {/* T3-style Usage Header */}
      <header className="flex min-h-12 flex-none flex-wrap items-center gap-x-3 gap-y-2 border-b border-border-secondary px-5 py-2">
        <div className="flex min-w-0 items-center gap-1.5 text-sm">
          <span className="font-medium text-text-primary">Usage</span>
          <span aria-hidden="true" className="text-text-tertiary">
            /
          </span>

          <DropdownMenu.Root>
            <DropdownMenu.Trigger asChild>
              <button
                type="button"
                data-testid="usage-provider-filter"
                className="inline-flex items-center gap-1 rounded-md px-1.5 py-1 text-sm text-text-primary transition-colors hover:bg-background-secondary"
              >
                <span className="truncate">{providerFilterLabel}</span>
                <ChevronDown className="h-3.5 w-3.5 text-text-tertiary" />
              </button>
            </DropdownMenu.Trigger>
            <DropdownMenu.Portal>
              <DropdownMenu.Content
                align="start"
                sideOffset={6}
                className="z-50 min-w-44 rounded-xl border border-border-primary bg-background-primary p-1 shadow-lg"
              >
                <DropdownMenu.CheckboxItem
                  checked={hiddenProviders.size === 0}
                  onSelect={(e) => e.preventDefault()}
                  onCheckedChange={(checked) =>
                    updatePreferences({
                      hiddenProviders: checked ? [] : allProviderKeys,
                    })
                  }
                  className="relative flex cursor-pointer items-center gap-2 rounded-lg py-1.5 pl-7 pr-2.5 text-xs text-text-primary outline-none hover:bg-background-secondary"
                >
                  <DropdownMenu.ItemIndicator className="absolute left-2 inline-flex items-center">
                    <Check className="h-3.5 w-3.5" />
                  </DropdownMenu.ItemIndicator>
                  All providers
                </DropdownMenu.CheckboxItem>

                {allProviderKeys.length > 0 ? (
                  <DropdownMenu.Separator className="my-1 h-px bg-border-secondary" />
                ) : null}

                {allProviderKeys.map((providerKey) => {
                  const presentation = getProviderPresentation(providerKey);
                  const checked = !hiddenProviders.has(providerKey);
                  return (
                    <DropdownMenu.CheckboxItem
                      key={providerKey}
                      checked={checked}
                      onSelect={(e) => e.preventDefault()}
                      onCheckedChange={(nextChecked) => {
                        const nextHidden = allProviderKeys.filter((key) =>
                          key === providerKey ? !nextChecked : hiddenProviders.has(key)
                        );
                        updatePreferences({ hiddenProviders: nextHidden });
                      }}
                      className="relative flex cursor-pointer items-center gap-2 rounded-lg py-1.5 pl-7 pr-2.5 text-xs text-text-primary outline-none hover:bg-background-secondary"
                    >
                      <DropdownMenu.ItemIndicator className="absolute left-2 inline-flex items-center">
                        <Check className="h-3.5 w-3.5" />
                      </DropdownMenu.ItemIndicator>
                      <ProviderMark provider={providerKey} className="h-3.5 w-3.5" />
                      <span className="truncate">{presentation.label}</span>
                    </DropdownMenu.CheckboxItem>
                  );
                })}
              </DropdownMenu.Content>
            </DropdownMenu.Portal>
          </DropdownMenu.Root>

          {!showingLimits ? (
            <span className="ml-2 hidden truncate text-xs text-text-tertiary xl:inline">
              {windowLabel}
            </span>
          ) : null}
        </div>

        <div className="ml-auto flex shrink-0 items-center gap-2">
          {showingLimits ? (
            <div
              role="group"
              aria-label="Limit display mode"
              className="inline-flex items-center rounded-lg border border-border-secondary bg-background-secondary/70 p-0.5 text-xs"
            >
              <button
                type="button"
                onClick={() => updatePreferences({ showUsed: false })}
                aria-pressed={!preferences.showUsed}
                className={cn(
                  'rounded-md px-2 py-1 font-medium transition-colors',
                  !preferences.showUsed
                    ? 'bg-background-tertiary text-text-primary'
                    : 'text-text-tertiary hover:text-text-primary'
                )}
              >
                Left
              </button>
              <button
                type="button"
                onClick={() => updatePreferences({ showUsed: true })}
                aria-pressed={preferences.showUsed}
                className={cn(
                  'rounded-md px-2 py-1 font-medium transition-colors',
                  preferences.showUsed
                    ? 'bg-background-tertiary text-text-primary'
                    : 'text-text-tertiary hover:text-text-primary'
                )}
              >
                Used
              </button>
            </div>
          ) : (
            <div
              role="group"
              aria-label="Usage period"
              className="inline-flex items-center rounded-lg border border-border-secondary bg-background-secondary/70 p-0.5 text-xs"
            >
              {WINDOW_OPTIONS.map((option) => (
                <button
                  key={option.days}
                  type="button"
                  onClick={() => selectWindow(option.days)}
                  aria-pressed={windowDays === option.days}
                  className={cn(
                    'rounded-md px-2.5 py-1 font-medium transition-colors',
                    windowDays === option.days
                      ? 'bg-background-tertiary text-text-primary'
                      : 'text-text-tertiary hover:text-text-primary'
                  )}
                >
                  {option.label}
                </button>
              ))}
            </div>
          )}

          <div
            role="group"
            aria-label="Usage metric"
            className="inline-flex items-center rounded-lg border border-border-secondary bg-background-secondary/70 p-0.5 text-xs"
          >
            {METRIC_OPTIONS.map((option) => (
              <button
                key={option.value}
                type="button"
                data-testid={`usage-tab-${option.value}`}
                onClick={() => selectMetric(option.value)}
                aria-pressed={metric === option.value}
                className={cn(
                  'rounded-md px-2.5 py-1 font-medium transition-colors',
                  metric === option.value
                    ? 'bg-background-tertiary text-text-primary'
                    : 'text-text-tertiary hover:text-text-primary'
                )}
              >
                {option.label}
              </button>
            ))}
          </div>

          <button
            type="button"
            onClick={handleRefresh}
            disabled={isRefreshing}
            aria-label={showingLimits ? 'Refresh limits' : 'Refresh usage'}
            title={showingLimits ? 'Refresh limits' : 'Refresh usage'}
            className="flex h-7 w-7 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-background-secondary hover:text-text-primary disabled:opacity-50"
          >
            <RefreshCw className={cn('h-3.5 w-3.5', isRefreshing && 'animate-spin')} />
          </button>

          {onClose ? (
            <button
              type="button"
              onClick={onClose}
              aria-label="Close usage"
              title="Close usage"
              className="flex h-7 w-7 items-center justify-center rounded-md text-text-tertiary transition-colors hover:bg-background-secondary hover:text-text-primary"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          ) : null}
        </div>
      </header>

      {/* Scrollable Body */}
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex w-full max-w-5xl flex-col gap-6 px-6 py-6">
          {showingLimits ? (
            <UsageLimitsSection
              snapshot={limits}
              loading={limitsLoading}
              hiddenProviders={hiddenProviders}
              now={limitsNow}
              showUsed={preferences.showUsed}
            />
          ) : summaryError ? (
            <div className="rounded-lg border border-border-secondary p-6 text-center text-sm text-text-secondary">
              {summaryError}
            </div>
          ) : !filteredSummary ? (
            <UsageOverviewSkeleton />
          ) : (
            <div
              className={cn(
                'flex flex-col gap-6 transition-opacity',
                summaryLoading && 'opacity-60'
              )}
            >
              {/* Hero + Chart */}
              <section className="grid gap-6 lg:grid-cols-[minmax(0,18rem)_minmax(0,1fr)]">
                <div className="flex min-w-0 flex-col gap-5">
                  <div className="flex flex-col gap-1">
                    <p
                      data-testid="usage-hero-value"
                      className="text-4xl font-semibold tabular-nums text-text-primary"
                    >
                      {metric === 'cost'
                        ? formatUsd(filteredSummary.costUsd)
                        : formatTokens(filteredSummary.totalTokens)}
                    </p>
                    <p className="text-xs text-text-tertiary">
                      {formatCount(filteredSummary.sessions)}{' '}
                      {filteredSummary.sessions === 1 ? 'session' : 'sessions'}
                      {metric === 'cost' ? ' · API estimate' : ''}
                    </p>
                  </div>

                  {rankedProviders.map((providerTotals) => {
                    const presentation = getProviderPresentation(providerTotals.provider);
                    const share =
                      metric === 'cost' ? providerTotals.costShare : providerTotals.tokenShare;
                    const sessionLabel = `${formatCount(providerTotals.sessions)} ${
                      providerTotals.sessions === 1 ? 'session' : 'sessions'
                    }`;
                    return (
                      <div key={providerTotals.provider} className="flex flex-col gap-1">
                        <dl className="flex items-baseline justify-between gap-4">
                          <dt className="flex min-w-0 items-center gap-2 text-sm text-text-primary">
                            <span
                              aria-hidden="true"
                              className="h-2 w-2 shrink-0 rounded-full"
                              style={{ backgroundColor: presentation.color }}
                            />
                            <ProviderMark provider={providerTotals.provider} className="h-4 w-4" />
                            <span className="flex min-w-0 items-baseline gap-1.5">
                              <span className="truncate">{presentation.label}</span>
                              <span className="shrink-0 whitespace-nowrap text-[11px] tabular-nums text-text-tertiary">
                                {sessionLabel}
                              </span>
                            </span>
                          </dt>
                          <dd className="shrink-0 text-sm font-medium tabular-nums text-text-primary">
                            {metric === 'cost'
                              ? formatUsd(providerTotals.costUsd)
                              : formatTokens(providerTotals.totalTokens)}
                          </dd>
                        </dl>
                        <p className="text-xs text-text-tertiary">
                          {metric === 'cost'
                            ? `${formatPercent(share)} of cost · ${formatTokens(providerTotals.totalTokens)} tokens`
                            : `${formatPercent(share)} of tokens · ${formatUsd(providerTotals.costUsd)}`}
                        </p>
                      </div>
                    );
                  })}
                </div>

                <div className="flex min-w-0 flex-col gap-3">
                  <h2 className="text-sm font-medium text-text-primary">
                    {windowInput.resolution === 'hour'
                      ? metric === 'tokens'
                        ? 'Hourly processed tokens'
                        : 'Hourly cost'
                      : metric === 'tokens'
                        ? 'Daily processed tokens'
                        : 'Daily cost'}
                  </h2>
                  <UsageProviderChart
                    providers={activeProviders}
                    days={days}
                    daily={filteredSummary.daily}
                    hours={hours}
                    hourly={filteredSummary.hourly}
                    metric={metric === 'tokens' ? 'tokens' : 'cost'}
                    resolution={windowInput.resolution}
                    timeZone={windowInput.timeZone}
                  />
                </div>
              </section>

              {/* Totals strip */}
              <section className="flex flex-col gap-2">
                <h2 className="text-sm font-medium text-text-primary">Totals</h2>
                <dl className="grid grid-cols-2 gap-x-6 gap-y-4 py-1 md:grid-cols-5">
                  <MetricKpi
                    label="Processed tokens"
                    value={formatTokens(filteredSummary.totalTokens)}
                  />
                  <MetricKpi
                    label="Cached input"
                    value={formatTokens(filteredSummary.cachedInputTokens)}
                  />
                  <MetricKpi
                    label="Uncached input"
                    value={formatTokens(filteredSummary.uncachedInputTokens)}
                  />
                  <MetricKpi label="Output" value={formatTokens(filteredSummary.outputTokens)} />
                  <MetricKpi
                    label="Cache savings"
                    value={
                      filteredSummary.estimatedCacheSavingsUsd !== null
                        ? formatUsd(filteredSummary.estimatedCacheSavingsUsd)
                        : '—'
                    }
                  />
                </dl>
              </section>

              {/* Share bar */}
              {filteredSummary.totalTokens > 0 ? (
                <section className="grid gap-x-12 gap-y-8 lg:grid-cols-2">
                  {metric === 'tokens' ? (
                    <UsageShareBar
                      label="Tokens by type"
                      segments={tokenSegments}
                      format={formatTokens}
                    />
                  ) : (
                    <UsageShareBar
                      label="Cost by type"
                      segments={costSegments}
                      format={formatUsd}
                    />
                  )}
                </section>
              ) : null}

              {/* Breakdown table */}
              <section className="flex flex-col gap-3">
                <div className="flex items-center justify-between gap-3">
                  <h2 className="text-sm font-medium text-text-primary">Breakdown</h2>
                  <div
                    role="group"
                    aria-label="Usage breakdown"
                    className="inline-flex items-center rounded-lg border border-border-secondary bg-background-secondary/70 p-0.5 text-xs"
                  >
                    <button
                      type="button"
                      onClick={() => setBreakdown('model')}
                      aria-pressed={breakdown === 'model'}
                      className={cn(
                        'rounded-md px-2.5 py-1 font-medium transition-colors',
                        breakdown === 'model'
                          ? 'bg-background-tertiary text-text-primary'
                          : 'text-text-tertiary hover:text-text-primary'
                      )}
                    >
                      Model
                    </button>
                    <button
                      type="button"
                      onClick={() => setBreakdown('time')}
                      aria-pressed={breakdown === 'time'}
                      className={cn(
                        'rounded-md px-2.5 py-1 font-medium transition-colors',
                        breakdown === 'time'
                          ? 'bg-background-tertiary text-text-primary'
                          : 'text-text-tertiary hover:text-text-primary'
                      )}
                    >
                      {windowInput.resolution === 'hour' ? 'Hour' : 'Day'}
                    </button>
                  </div>
                </div>

                {breakdown === 'model' ? (
                  <table className="w-full text-sm">
                    <thead>
                      <tr className="border-b border-border-secondary text-right text-xs text-text-tertiary">
                        <th className="py-2 pl-2 pr-3 text-left font-normal">#</th>
                        <th className="w-full py-2 text-left font-normal">Model</th>
                        <th className="py-2 pl-6 font-normal">Cost</th>
                        <th className="hidden py-2 pl-6 font-normal sm:table-cell">Share</th>
                        <th className="py-2 pl-6 pr-2 font-normal">Tokens</th>
                      </tr>
                    </thead>
                    <tbody>
                      {breakdownModels.length === 0 ? (
                        <tr>
                          <td colSpan={5} className="py-8 text-center text-text-tertiary">
                            No activity in this window.
                          </td>
                        </tr>
                      ) : (
                        breakdownModels.map((model, index) => {
                          const key = `${model.provider}:${model.model}`;
                          const value = metric === 'tokens' ? model.totalTokens : model.costUsd;
                          const hasBar = value > 0 && breakdownPeak > 0;
                          const costUnknown =
                            model.costUsd === 0 &&
                            model.unpricedTokens === model.totalTokens &&
                            model.totalTokens > 0;
                          const share =
                            metric === 'tokens'
                              ? model.tokenShare
                              : costUnknown
                                ? null
                                : model.costShare;
                          const presentation = getProviderPresentation(model.provider);
                          return (
                            <tr
                              key={key}
                              className="relative border-b border-border-secondary/50 whitespace-nowrap text-right tabular-nums text-text-secondary transition-colors hover:bg-background-secondary/60"
                            >
                              <td className="py-2.5 pl-2 pr-3 text-left text-xs text-text-tertiary">
                                {index + 1}
                              </td>
                              <td className="py-2.5 text-left whitespace-normal">
                                <button
                                  type="button"
                                  onClick={() => setSelectedModelKey(key)}
                                  className={cn(
                                    'flex items-center gap-2 text-left text-text-primary outline-none after:absolute after:inset-0',
                                    !hasBar && 'py-1'
                                  )}
                                >
                                  <ProviderMark provider={model.provider} className="h-3.5 w-3.5" />
                                  <span>{model.model}</span>
                                </button>
                                {hasBar ? (
                                  <div aria-hidden="true" className="mt-1.5 h-0.5 max-w-48">
                                    <div
                                      className="h-full rounded-full"
                                      style={{
                                        width: `max(0.5rem, ${(value / breakdownPeak) * 100}%)`,
                                        backgroundColor: presentation.color,
                                      }}
                                    />
                                  </div>
                                ) : null}
                              </td>
                              <td className="py-2.5 pl-6 text-text-primary">
                                {costUnknown ? (
                                  <span className="text-text-tertiary">Unpriced</span>
                                ) : (
                                  formatUsd(model.costUsd)
                                )}
                              </td>
                              <td className="hidden py-2.5 pl-6 sm:table-cell">
                                {share === null ? '' : formatPercent(share)}
                              </td>
                              <td className="py-2.5 pl-6 pr-2">
                                {formatTokens(model.totalTokens)}
                              </td>
                            </tr>
                          );
                        })
                      )}
                    </tbody>
                  </table>
                ) : (
                  <div className="overflow-x-auto">
                    <table className="w-full whitespace-nowrap text-sm">
                      <thead>
                        <tr className="border-b border-border-secondary text-left text-xs text-text-tertiary">
                          <th className="py-2 pl-2 font-normal">
                            {windowInput.resolution === 'hour' ? 'Hour' : 'Day'}
                          </th>
                          {activeProviders.map((providerKey) => (
                            <th key={providerKey} className="py-2 pl-4 text-right font-normal">
                              {getProviderPresentation(providerKey).label}
                            </th>
                          ))}
                          <th className="py-2 pl-4 text-right font-normal">Total</th>
                          <th className="py-2 pl-4 pr-2 text-right font-normal">Tokens</th>
                        </tr>
                      </thead>
                      <tbody>
                        {breakdownPeriods.length === 0 ? (
                          <tr>
                            <td
                              colSpan={activeProviders.length + 3}
                              className="py-8 text-center text-text-tertiary"
                            >
                              No activity in this window.
                            </td>
                          </tr>
                        ) : (
                          breakdownPeriods.map((period) => {
                            const key = 'hourStart' in period ? period.hourStart : period.day;
                            const label =
                              'hourStart' in period
                                ? formatHourShort(period.hourStart, windowInput.timeZone)
                                : formatDayShort(period.day);
                            return (
                              <tr
                                key={key}
                                className="border-b border-border-secondary/50 transition-colors hover:bg-background-secondary/60"
                              >
                                <td className="py-2 pl-2 text-text-primary">{label}</td>
                                {activeProviders.map((providerKey) => (
                                  <td
                                    key={providerKey}
                                    className="py-2 pl-4 text-right tabular-nums text-text-secondary"
                                  >
                                    {formatUsd(period.byProvider[providerKey]?.costUsd ?? 0)}
                                  </td>
                                ))}
                                <td className="py-2 pl-4 text-right tabular-nums text-text-primary">
                                  {formatUsd(period.costUsd)}
                                </td>
                                <td className="py-2 pl-4 pr-2 text-right tabular-nums text-text-secondary">
                                  {formatTokens(period.totalTokens)}
                                </td>
                              </tr>
                            );
                          })
                        )}
                      </tbody>
                    </table>
                  </div>
                )}
              </section>
            </div>
          )}
        </div>
      </div>

      {selectedModel && !showingLimits ? (
        <UsageModelDialog
          model={selectedModel}
          metric={metric === 'tokens' ? 'tokens' : 'cost'}
          chartWindow={{
            days,
            hours,
            resolution: windowInput.resolution,
            timeZone: windowInput.timeZone,
          }}
          onClose={() => setSelectedModelKey(null)}
        />
      ) : null}
    </div>
  );
};

export default UsageView;
