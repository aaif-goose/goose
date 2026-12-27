import type {
  ProviderUsageWindow,
  UsageResolution,
  UsageSummaryInput,
  UsageWindowKind,
} from './types';

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const TOKEN_SUFFIXES = ['K', 'M', 'B', 'T'] as const;

const currencyFormatter = new Intl.NumberFormat('en-US', {
  style: 'currency',
  currency: 'USD',
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});

const integerFormatter = new Intl.NumberFormat('en-US');

const dateTimeFormatters = new Map<string, Intl.DateTimeFormat>();

function getDateTimeFormatter(options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  const key = JSON.stringify(options);
  let formatter = dateTimeFormatters.get(key);
  if (!formatter) {
    formatter = new Intl.DateTimeFormat('en-US', options);
    if (dateTimeFormatters.size >= 24) dateTimeFormatters.clear();
    dateTimeFormatters.set(key, formatter);
  }
  return formatter;
}

export function formatUsd(value: number): string {
  if (!Number.isFinite(value)) return '$0.00';
  return currencyFormatter.format(value);
}

export function formatCount(value: number): string {
  if (!Number.isFinite(value)) return '0';
  return integerFormatter.format(Math.round(value));
}

export function formatTokens(value: number): string {
  if (!Number.isFinite(value)) return '0';
  if (Math.abs(Math.round(value)) < 1e3) {
    return integerFormatter.format(Math.round(value));
  }
  let unit = 0;
  while (Math.abs(value) / 1e3 ** (unit + 1) >= 999.5 && unit < TOKEN_SUFFIXES.length - 1) {
    unit += 1;
  }
  const abs = Math.abs(value) / 1e3 ** (unit + 1);
  const digits = abs >= 100 ? 0 : abs >= 10 ? 1 : 2;
  const rounded =
    (Math.sign(value) * Math.round(Math.abs(value) / 10 ** (3 * (unit + 1) - digits))) /
    10 ** digits;
  const fixed = rounded.toFixed(digits).replace(/(\.\d*?[1-9])0+$|\.0+$/, '$1');
  return `${fixed}${TOKEN_SUFFIXES[unit]}`;
}

export function formatPercent(share: number, digits = 1): string {
  if (!Number.isFinite(share) || share <= 0) return '0%';
  const percent = share * 100;
  const smallest = 10 ** -digits;
  if (percent > 0 && percent < smallest) return `<${smallest.toFixed(digits)}%`;
  const largest = 100 - smallest;
  if (percent < 100 && percent > largest) return `>${largest.toFixed(digits)}%`;
  const text = percent.toFixed(digits).replace(/\.0+$/, '');
  return `${text}%`;
}

export function formatUsageDay(formatter: Intl.DateTimeFormat, at: Date | number): string {
  const parts = formatter.formatToParts(at);
  const year = parts.find((part) => part.type === 'year')?.value ?? '1970';
  const month = parts.find((part) => part.type === 'month')?.value ?? '01';
  const day = parts.find((part) => part.type === 'day')?.value ?? '01';
  return `${year}-${month}-${day}`;
}

export function makeDayFormatter(timeZone: string): Intl.DateTimeFormat {
  try {
    return new Intl.DateTimeFormat('en-CA', {
      timeZone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    });
  } catch {
    return new Intl.DateTimeFormat('en-CA', {
      timeZone: 'UTC',
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    });
  }
}

export function makeWindow(
  days: number,
  now = new Date(),
  resolution: UsageResolution = 'day'
): UsageSummaryInput {
  let timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  let formatter: Intl.DateTimeFormat;
  try {
    formatter = makeDayFormatter(timeZone);
    formatter.format(now);
  } catch {
    timeZone = 'UTC';
    formatter = makeDayFormatter('UTC');
  }

  const untilDay = formatUsageDay(formatter, now);
  if (resolution === 'hour') {
    const untilTimeMs = Math.floor(now.getTime() / MINUTE) * MINUTE;
    const sinceTimeMs = untilTimeMs - 24 * HOUR;
    const sinceTime = new Date(sinceTimeMs);
    const untilTime = new Date(untilTimeMs);
    return {
      sinceDay: formatUsageDay(formatter, sinceTime),
      untilDay: formatUsageDay(formatter, untilTime),
      timeZone,
      resolution,
      sinceTime: sinceTime.toISOString(),
      untilTime: untilTime.toISOString(),
    };
  }

  const [year = 1970, month = 1, dayOfMonth = 1] = untilDay
    .split('-')
    .map((part) => Number.parseInt(part, 10));
  const start = new Date(Date.UTC(year, month - 1, dayOfMonth - (days - 1)));
  return {
    sinceDay: start.toISOString().slice(0, 10),
    untilDay,
    timeZone,
    resolution,
  };
}

export function enumerateDays(sinceDay: string, untilDay: string): string[] {
  const days: string[] = [];
  const start = Date.parse(`${sinceDay}T00:00:00Z`);
  const end = Date.parse(`${untilDay}T00:00:00Z`);
  if (Number.isNaN(start) || Number.isNaN(end) || end < start) return days;
  for (let cursor = start; cursor <= end; cursor += DAY) {
    days.push(new Date(cursor).toISOString().slice(0, 10));
  }
  return days;
}

export function enumerateHourStarts(sinceTime: string, untilTime: string): string[] {
  const starts: string[] = [];
  const start = Date.parse(sinceTime);
  const end = Date.parse(untilTime);
  if (Number.isNaN(start) || Number.isNaN(end) || end <= start) return starts;
  for (let cursor = start; cursor < end; cursor += HOUR) {
    starts.push(new Date(cursor).toISOString());
  }
  return starts;
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

export function formatDayShort(day: string): string {
  const [year, month, dayOfMonth] = day.split('-').map((part) => Number(part));
  if (!year || !month || !dayOfMonth) return day;
  return `${MONTHS[month - 1] ?? ''} ${dayOfMonth}`;
}

export function formatHourShort(hourStart: string, timeZone?: string): string {
  const date = new Date(hourStart);
  if (Number.isNaN(date.getTime())) return hourStart;
  return getDateTimeFormatter({
    ...(timeZone ? { timeZone } : {}),
    hour: 'numeric',
    hour12: true,
  }).format(date);
}

export function formatDateTimeShort(instant: string, timeZone?: string): string {
  const date = new Date(instant);
  if (Number.isNaN(date.getTime())) return instant;
  return getDateTimeFormatter({
    ...(timeZone ? { timeZone } : {}),
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    hour12: true,
  }).format(date);
}

export function formatUpcomingTimestamp(iso: string, now = Date.now()): string {
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return iso;
  const target = new Date(ms);
  const today = new Date(now);
  const sameDay =
    target.getFullYear() === today.getFullYear() &&
    target.getMonth() === today.getMonth() &&
    target.getDate() === today.getDate();
  if (sameDay) {
    return getDateTimeFormatter({ hour: 'numeric', minute: '2-digit', hour12: true }).format(
      target
    );
  }
  return getDateTimeFormatter({
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
    hour12: true,
  }).format(target);
}

export function clampPercent(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(100, value));
}

export function remainingPercent(window: Pick<ProviderUsageWindow, 'usedPercent'>): number {
  return Math.round(100 - clampPercent(window.usedPercent));
}

export function usageLimitDisplayPercent(remaining: number, showUsed: boolean): number {
  return showUsed ? 100 - remaining : remaining;
}

function resetMillis(window: Pick<ProviderUsageWindow, 'resetsAt'>): number | null {
  if (!window.resetsAt) return null;
  const at = Date.parse(window.resetsAt);
  return Number.isFinite(at) ? at : null;
}

export function elapsedShare(
  window: Pick<ProviderUsageWindow, 'resetsAt' | 'windowDurationMins'>,
  now: number
): number | null {
  const resetsAt = resetMillis(window);
  if (resetsAt === null || !window.windowDurationMins) return null;
  const length = window.windowDurationMins * MINUTE;
  if (length <= 0) return null;
  return Math.max(0, Math.min(1, (length - (resetsAt - now)) / length));
}

export function paceRemainingPercent(
  window: Pick<ProviderUsageWindow, 'resetsAt' | 'windowDurationMins'>,
  now: number
): number | null {
  const elapsed = elapsedShare(window, now);
  return elapsed === null ? null : Math.round((1 - elapsed) * 100);
}

export type LimitPace = 'ahead' | 'on' | 'under';

export function paceOf(
  window: Pick<ProviderUsageWindow, 'usedPercent' | 'resetsAt' | 'windowDurationMins'>,
  now: number
): LimitPace | null {
  const elapsed = elapsedShare(window, now);
  if (elapsed === null) return null;
  const gap = clampPercent(window.usedPercent) - elapsed * 100;
  if (gap > 5) return 'ahead';
  if (gap < -5) return 'under';
  return 'on';
}

export function formatDuration(ms: number): string {
  const remaining = Math.max(0, ms);
  const days = Math.floor(remaining / DAY);
  const hours = Math.floor((remaining % DAY) / HOUR);
  const minutes = Math.floor((remaining % HOUR) / MINUTE);
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${minutes}m`;
  return `${remaining > 0 ? Math.max(1, minutes) : 0}m`;
}

export function formatResetsIn(
  window: Pick<ProviderUsageWindow, 'resetsAt'>,
  now: number,
  style: 'full' | 'in' | 'refill' = 'full'
): string | null {
  const resetsAt = resetMillis(window);
  if (resetsAt === null) return null;
  if (resetsAt <= now) return style === 'refill' ? '↻ now' : 'resets now';
  if (resetsAt - now < MINUTE) {
    return style === 'refill' ? '↻ <1m' : 'Resets momentarily';
  }
  const duration = formatDuration(resetsAt - now);
  if (style === 'in') return `in ${duration}`;
  if (style === 'refill') return `↻ ${duration}`;
  return `resets in ${duration}`;
}

const WINDOW_KIND_ORDER: Record<UsageWindowKind, number> = {
  session: 0,
  weekly: 1,
  monthly: 2,
  other: 3,
};

function antigravityWindowRank(window: Pick<ProviderUsageWindow, 'id' | 'label'>): number {
  const id = window.id.toLowerCase();
  const label = window.label.trim().toLowerCase();
  if (
    id.startsWith('gemini-') ||
    label === 'session' ||
    label === 'weekly' ||
    label.startsWith('gemini ')
  ) {
    return 0;
  }
  if (id.startsWith('3p-') || label.startsWith('claude and gpt')) {
    return 1;
  }
  return 2;
}

export function sortUsageWindows<T extends Pick<ProviderUsageWindow, 'id' | 'kind' | 'label'>>(
  provider: 'claude' | 'antigravity' | 'codex',
  windows: readonly T[]
): T[] {
  return [...windows].sort((left, right) => {
    if (provider === 'antigravity') {
      const rankDiff = antigravityWindowRank(left) - antigravityWindowRank(right);
      if (rankDiff !== 0) return rankDiff;
    }
    const kindDiff = WINDOW_KIND_ORDER[left.kind] - WINDOW_KIND_ORDER[right.kind];
    if (kindDiff !== 0) return kindDiff;
    return left.id.localeCompare(right.id);
  });
}

export function normalizeProviderKey(raw: string | null | undefined): string {
  const value = (raw ?? '').trim().toLowerCase();
  if (!value) return 'unknown';
  if (value === 'claude-acp' || value === 'claude_code' || value === 'claude') return 'claude';
  if (value === 'antigravity-acp' || value === 'antigravity' || value === 'agy') {
    return 'antigravity';
  }
  if (value === 'chatgpt_codex' || value === 'codex-acp' || value === 'codex') return 'codex';
  if (value === 'vibe-acp' || value === 'mistral-vibe' || value === 'vibe') return 'vibe';
  return value;
}

export function isIgnoredUsageProvider(raw: string | null | undefined): boolean {
  const value = (raw ?? '').trim().toLowerCase();
  return value.includes('mock');
}
