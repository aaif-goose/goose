import React from 'react';
import * as Dialog from '@radix-ui/react-dialog';
import { X } from 'lucide-react';
import { formatPercent, formatTokens, formatUsd } from '../../usage/format';
import type {
  UsageDailyTotals,
  UsageHourlyTotals,
  UsageModelTotals,
  UsageResolution,
} from '../../usage/types';
import { getProviderPresentation, ProviderMark } from './ProviderIcons';
import { UsageProviderChart, type UsageChartMetric } from './UsageProviderChart';
import { UsageShareBar, type ShareSegment } from './UsageShareBar';

const TYPE_COLORS = {
  input: 'color-mix(in oklab, var(--color-text-primary) 60%, var(--color-background-primary))',
  cacheRead: 'color-mix(in oklab, var(--color-text-primary) 30%, var(--color-background-primary))',
  cacheWrite: 'color-mix(in oklab, var(--color-text-primary) 75%, var(--color-background-primary))',
  output: 'var(--color-text-primary)',
};

export interface UsageModelDialogWindow {
  days: readonly string[];
  hours: readonly string[];
  resolution: UsageResolution;
  timeZone: string;
}

export const UsageModelDialog: React.FC<{
  model: UsageModelTotals;
  metric: UsageChartMetric;
  chartWindow: UsageModelDialogWindow;
  onClose: () => void;
}> = ({ model, metric, chartWindow, onClose }) => {
  const presentation = getProviderPresentation(model.provider);
  const costUnknown = model.costUsd === 0 && model.unpricedTokens === model.totalTokens && model.totalTokens > 0;
  const pricedTokens = model.totalTokens - model.unpricedTokens;
  const perMillion =
    pricedTokens > 0 && !costUnknown ? (model.costUsd / pricedTokens) * 1_000_000 : null;
  const totalInput =
    model.tokens.uncachedInputTokens +
    model.tokens.cachedInputTokens +
    model.tokens.cacheWriteTokens;
  const hitRate = totalInput > 0 ? model.tokens.cachedInputTokens / totalInput : null;

  const daily: UsageDailyTotals[] = chartWindow.days.map((day) => {
    const entry = model.daily[day] ?? { costUsd: 0, totalTokens: 0 };
    return {
      day,
      costUsd: entry.costUsd,
      totalTokens: entry.totalTokens,
      byProvider: {
        [model.provider]: {
          provider: model.provider,
          costUsd: entry.costUsd,
          totalTokens: entry.totalTokens,
        },
      },
    };
  });

  const hourly: UsageHourlyTotals[] = chartWindow.hours.map((hourStart) => {
    const entry = model.hourly[hourStart] ?? { costUsd: 0, totalTokens: 0 };
    return {
      hourStart,
      costUsd: entry.costUsd,
      totalTokens: entry.totalTokens,
      byProvider: {
        [model.provider]: {
          provider: model.provider,
          costUsd: entry.costUsd,
          totalTokens: entry.totalTokens,
        },
      },
    };
  });

  const tokenSegments: ShareSegment[] = [
    { label: 'Input', value: model.tokens.uncachedInputTokens, color: TYPE_COLORS.input },
    { label: 'Cache read', value: model.tokens.cachedInputTokens, color: TYPE_COLORS.cacheRead },
    { label: 'Cache write', value: model.tokens.cacheWriteTokens, color: TYPE_COLORS.cacheWrite },
    { label: 'Output', value: model.tokens.outputTokens, color: TYPE_COLORS.output },
  ];

  const stats = [
    { label: 'Cost', value: costUnknown ? 'Unpriced' : formatUsd(model.costUsd) },
    { label: 'Tokens', value: formatTokens(model.totalTokens) },
    perMillion !== null ? { label: 'Per 1M tokens', value: formatUsd(perMillion) } : null,
    hitRate !== null ? { label: 'Cache hit', value: formatPercent(hitRate) } : null,
  ].filter((item): item is { label: string; value: string } => item !== null);

  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 backdrop-blur-[1px]" />
        <Dialog.Content className="fixed left-1/2 top-1/2 z-50 w-[min(46rem,calc(100vw-2rem))] max-h-[85vh] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded-xl border border-border-primary bg-background-primary p-6 shadow-xl outline-none">
          <div className="flex items-start justify-between gap-4">
            <div className="flex flex-col gap-1">
              <div className="flex items-center gap-2">
                <ProviderMark provider={model.provider} className="h-5 w-5" />
                <Dialog.Title className="text-base font-semibold text-text-primary">
                  {model.model}
                </Dialog.Title>
              </div>
              <Dialog.Description className="text-xs text-text-tertiary">
                {presentation.label}
                {!costUnknown ? ` · ${formatPercent(model.costShare)} of cost` : ''}
              </Dialog.Description>
            </div>

            <Dialog.Close asChild>
              <button
                type="button"
                aria-label="Close model details"
                className="flex h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-secondary hover:text-text-primary"
              >
                <X className="h-4 w-4" />
              </button>
            </Dialog.Close>
          </div>

          <div className="mt-6 flex flex-col gap-7">
            <dl className="grid grid-cols-2 gap-x-6 gap-y-4 sm:grid-cols-4">
              {stats.map((stat) => (
                <div key={stat.label} className="flex min-w-0 flex-col gap-0.5">
                  <dt className="text-xs text-text-tertiary">{stat.label}</dt>
                  <dd className="text-2xl font-semibold tabular-nums text-text-primary">
                    {stat.value}
                  </dd>
                </div>
              ))}
            </dl>

            <UsageProviderChart
              providers={[model.provider]}
              days={chartWindow.days}
              daily={daily}
              hours={chartWindow.hours}
              hourly={hourly}
              metric={costUnknown ? 'tokens' : metric}
              resolution={chartWindow.resolution}
              timeZone={chartWindow.timeZone}
            />

            <UsageShareBar
              label="Tokens by type"
              segments={tokenSegments}
              format={formatTokens}
            />
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
};
