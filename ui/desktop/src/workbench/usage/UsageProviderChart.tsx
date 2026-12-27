import React, { useLayoutEffect, useRef, useState } from 'react';
import {
  formatDayShort,
  formatHourShort,
  formatTokens,
  formatUsd,
} from '../../usage/format';
import type { UsageDailyTotals, UsageHourlyTotals, UsageResolution } from '../../usage/types';
import { cn } from '../../utils';
import { getProviderPresentation, ProviderMark } from './ProviderIcons';

const VIEW_WIDTH = 960;
const VIEW_HEIGHT = 260;
const TICK_COUNT = 4;
const PLOT_TOP = 8;

export type UsageChartMetric = 'tokens' | 'cost';

interface UsageProviderChartProps {
  providers: readonly string[];
  days: readonly string[];
  daily: readonly UsageDailyTotals[];
  hours: readonly string[];
  hourly: readonly UsageHourlyTotals[];
  metric: UsageChartMetric;
  resolution: UsageResolution;
  timeZone: string;
}

interface DayColumn {
  bands: Array<{ provider: string; value: number }>;
  total: number;
}

interface Point {
  x: number;
  y: number;
}

interface CurveSegment {
  from: Point;
  c1: Point;
  c2: Point;
  to: Point;
}

function monotoneTangents(points: readonly Point[]): number[] {
  const count = points.length;
  if (count < 2) return [0];

  const slopes: number[] = [];
  for (let i = 0; i < count - 1; i += 1) {
    const dx = points[i + 1].x - points[i].x;
    const dy = points[i + 1].y - points[i].y;
    slopes.push(dx === 0 ? 0 : dy / dx);
  }

  const tangents: number[] = Array.from({ length: count }, () => 0);
  tangents[0] = slopes[0] ?? 0;
  tangents[count - 1] = slopes[count - 2] ?? 0;
  for (let i = 1; i < count - 1; i += 1) {
    const prev = slopes[i - 1] ?? 0;
    const next = slopes[i] ?? 0;
    tangents[i] = prev * next <= 0 ? 0 : (prev + next) / 2;
  }

  for (let i = 0; i < count - 1; i += 1) {
    const slope = slopes[i] ?? 0;
    if (slope === 0) {
      tangents[i] = 0;
      tangents[i + 1] = 0;
      continue;
    }
    const a = tangents[i] / slope;
    const b = tangents[i + 1] / slope;
    const mag = a * a + b * b;
    if (mag > 9) {
      const scale = 3 / Math.sqrt(mag);
      tangents[i] = scale * a * slope;
      tangents[i + 1] = scale * b * slope;
    }
  }

  return tangents;
}

function smoothCurve(points: readonly Point[]): CurveSegment[] {
  if (points.length < 2) return [];
  const tangents = monotoneTangents(points);
  const segments: CurveSegment[] = [];
  for (let i = 0; i < points.length - 1; i += 1) {
    const from = points[i];
    const to = points[i + 1];
    const dx = to.x - from.x;
    segments.push({
      from,
      c1: { x: from.x + dx / 3, y: from.y + (tangents[i] * dx) / 3 },
      c2: { x: to.x - dx / 3, y: to.y - (tangents[i + 1] * dx) / 3 },
      to,
    });
  }
  return segments;
}

function curvePath(segments: readonly CurveSegment[]): string {
  const first = segments[0];
  if (!first) return '';
  let d = `M${first.from.x.toFixed(2)},${first.from.y.toFixed(2)}`;
  for (const s of segments) {
    d += ` C${s.c1.x.toFixed(2)},${s.c1.y.toFixed(2)} ${s.c2.x.toFixed(2)},${s.c2.y.toFixed(2)} ${s.to.x.toFixed(2)},${s.to.y.toFixed(2)}`;
  }
  return d;
}

function areaPath(line: string): string {
  return line ? `${line} L${VIEW_WIDTH},${VIEW_HEIGHT} L0,${VIEW_HEIGHT} Z` : '';
}

function niceScale(peak: number, count: number, minStep: number): { max: number; ticks: number[] } {
  if (peak <= 0) return { max: 0, ticks: [0] };
  const rawStep = peak / count;
  const magnitude = 10 ** Math.floor(Math.log10(rawStep));
  const normalized = rawStep / magnitude;
  const step = Math.max(
    (normalized > 5 ? 10 : normalized > 2 ? 5 : normalized > 1 ? 2 : 1) * magnitude,
    minStep
  );
  const max = Math.ceil(peak / step) * step;
  const ticks: number[] = [];
  for (let v = 0; v <= max + step * 1e-6; v += step) {
    ticks.push(v);
  }
  return { max, ticks };
}

function valueToY(value: number, max: number): number {
  return max === 0 ? VIEW_HEIGHT : VIEW_HEIGHT - (value / max) * (VIEW_HEIGHT - PLOT_TOP);
}

export const UsageProviderChart: React.FC<UsageProviderChartProps> = ({
  providers,
  days,
  daily,
  hours,
  hourly,
  metric,
  resolution,
  timeZone,
}) => {
  const periods = resolution === 'hour' ? hours : days;
  const totals: readonly (UsageDailyTotals | UsageHourlyTotals)[] =
    resolution === 'hour' ? hourly : daily;

  const byPeriod = new Map<string, UsageDailyTotals | UsageHourlyTotals>(
    totals.map((entry) => ['hourStart' in entry ? entry.hourStart : entry.day, entry])
  );

  const columns: DayColumn[] = periods.map((period) => {
    const entry = byPeriod.get(period);
    const bands = providers.map((provider) => {
      const bucket = entry?.byProvider[provider];
      const value = bucket ? (metric === 'tokens' ? bucket.totalTokens : bucket.costUsd) : 0;
      return { provider, value };
    });
    return { bands, total: bands.reduce((sum, b) => sum + b.value, 0) };
  });

  const peak = columns.reduce(
    (max, col) => col.bands.reduce((inner, band) => Math.max(inner, band.value), max),
    0
  );
  const scale = niceScale(peak, TICK_COUNT, metric === 'tokens' ? 1 : 0.01);
  const stepX = periods.length < 2 ? 0 : VIEW_WIDTH / (periods.length - 1);

  const paths = providers
    .map((provider, providerIndex) => {
      const points = columns.map((col, periodIndex) => ({
        x: periodIndex * stepX,
        y: valueToY(col.bands[providerIndex]?.value ?? 0, scale.max),
      }));
      const line = curvePath(smoothCurve(points));
      const total = columns.reduce((sum, col) => sum + (col.bands[providerIndex]?.value ?? 0), 0);
      return { provider, total, line, area: areaPath(line) };
    })
    .sort((a, b) => b.total - a.total);

  const [hoverFraction, setHoverFraction] = useState<number | null>(null);
  const plotRef = useRef<HTMLDivElement | null>(null);
  const tooltipRef = useRef<HTMLDivElement | null>(null);
  const hoverPositionRef = useRef<{ x: number; y: number } | null>(null);

  const hoverIndex =
    hoverFraction === null || periods.length === 0
      ? null
      : Math.min(periods.length - 1, Math.round(hoverFraction * (periods.length - 1)));

  const positionTooltip = () => {
    const plot = plotRef.current;
    const tooltip = tooltipRef.current;
    const pos = hoverPositionRef.current;
    if (!plot || !tooltip || !pos) return;
    const gap = 12;
    const tw = tooltip.offsetWidth;
    const th = tooltip.offsetHeight;
    const pw = plot.clientWidth;
    const ph = plot.clientHeight;
    const left = Math.min(
      Math.max(0, pos.x + gap + tw <= pw ? pos.x + gap : pos.x - gap - tw),
      Math.max(0, pw - tw)
    );
    const top = Math.min(
      Math.max(0, pos.y + gap + th <= ph ? pos.y + gap : pos.y - gap - th),
      Math.max(0, ph - th)
    );
    plot.style.setProperty('--usage-tooltip-left', `${left}px`);
    plot.style.setProperty('--usage-tooltip-top', `${top}px`);
  };

  useLayoutEffect(() => {
    if (hoverIndex !== null) {
      positionTooltip();
    }
  }, [hoverIndex]);

  const handleMouseMove = (event: React.MouseEvent<HTMLDivElement>) => {
    const plot = plotRef.current;
    if (!plot || periods.length === 0) return;
    const bounds = plot.getBoundingClientRect();
    if (bounds.width === 0) return;
    const localX = Math.min(bounds.width, Math.max(0, event.clientX - bounds.left));
    const localY = Math.min(bounds.height, Math.max(0, event.clientY - bounds.top));
    hoverPositionRef.current = { x: localX, y: localY };
    positionTooltip();
    setHoverFraction(localX / bounds.width);
  };

  const formatValue = (value: number) =>
    metric === 'tokens' ? formatTokens(value) : formatUsd(value);

  const formatPeriod = (period: string) =>
    resolution === 'hour' ? formatHourShort(period, timeZone) : formatDayShort(period);

  const hoveredPeriod = hoverIndex === null ? undefined : periods[hoverIndex];
  const hoveredColumn = hoverIndex === null ? undefined : columns[hoverIndex];

  return (
    <div className="flex flex-col gap-1">
      <div className="flex gap-2">
        <div aria-hidden="true" className="relative h-56 w-14 shrink-0">
          {scale.ticks.map((tick) => (
            <span
              key={tick}
              className="absolute right-0 -translate-y-1/2 text-[10px] text-text-tertiary tabular-nums"
              style={{ top: `${(valueToY(tick, scale.max) / VIEW_HEIGHT) * 100}%` }}
            >
              {tick === 0 ? '0' : formatValue(tick)}
            </span>
          ))}
        </div>

        <div
          ref={plotRef}
          className="relative h-56 flex-1"
          onMouseMove={handleMouseMove}
          onMouseLeave={() => {
            hoverPositionRef.current = null;
            setHoverFraction(null);
          }}
        >
          <svg
            className="h-full w-full"
            viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`}
            preserveAspectRatio="none"
            aria-hidden="true"
          >
            {scale.ticks.map((tick) => {
              const y = valueToY(tick, scale.max);
              return (
                <line
                  key={tick}
                  x1={0}
                  x2={VIEW_WIDTH}
                  y1={y}
                  y2={y}
                  stroke="currentColor"
                  strokeWidth={1}
                  className="text-border-secondary"
                  vectorEffect="non-scaling-stroke"
                />
              );
            })}

            {paths.map(({ provider, area }) => (
              <path
                key={`${provider}-area`}
                d={area}
                fill={getProviderPresentation(provider).color}
                fillOpacity={0.12}
              />
            ))}

            {paths.map(({ provider, line }) => (
              <path
                key={`${provider}-line`}
                d={line}
                fill="none"
                stroke={getProviderPresentation(provider).color}
                strokeWidth={2}
                vectorEffect="non-scaling-stroke"
              />
            ))}

            {hoverIndex !== null && (
              <line
                x1={hoverIndex * stepX}
                x2={hoverIndex * stepX}
                y1={PLOT_TOP}
                y2={VIEW_HEIGHT}
                stroke="currentColor"
                strokeWidth={1}
                className="text-text-tertiary"
                vectorEffect="non-scaling-stroke"
              />
            )}
          </svg>

          {hoverIndex !== null && hoveredPeriod && (
            <div
              ref={tooltipRef}
              className={cn(
                'pointer-events-none absolute z-10 min-w-40 max-w-full rounded-xl border border-border-primary bg-background-primary/95 px-2.5 py-2 text-xs shadow-lg backdrop-blur-md'
              )}
              style={{
                left: 'var(--usage-tooltip-left, 0px)',
                top: 'var(--usage-tooltip-top, 0px)',
              }}
            >
              <div className="mb-1 text-text-tertiary">{formatPeriod(hoveredPeriod)}</div>
              {providers.map((provider) => {
                const { label } = getProviderPresentation(provider);
                const val =
                  hoveredColumn?.bands.find((b) => b.provider === provider)?.value ?? 0;
                return (
                  <div key={provider} className="flex items-center justify-between gap-3 py-0.5">
                    <span className="flex items-center gap-1.5 text-text-secondary">
                      <ProviderMark provider={provider} className="h-3 w-3" />
                      {label}
                    </span>
                    <span className="tabular-nums text-text-primary">{formatValue(val)}</span>
                  </div>
                );
              })}
              {providers.length > 1 && (
                <div className="mt-1 flex items-center justify-between gap-3 border-t border-border-secondary pt-1">
                  <span className="text-text-tertiary">Total</span>
                  <span className="font-medium tabular-nums text-text-primary">
                    {formatValue(hoveredColumn?.total ?? 0)}
                  </span>
                </div>
              )}
            </div>
          )}
        </div>
      </div>

      <div
        aria-hidden="true"
        className="flex justify-between pl-16 text-[10px] uppercase text-text-tertiary"
      >
        <span>{periods[0] ? formatPeriod(periods[0]) : ''}</span>
        <span>
          {periods[Math.floor(periods.length / 2)]
            ? formatPeriod(periods[Math.floor(periods.length / 2)])
            : ''}
        </span>
        <span>
          {periods[periods.length - 1] ? formatPeriod(periods[periods.length - 1]) : ''}
        </span>
      </div>
    </div>
  );
};
