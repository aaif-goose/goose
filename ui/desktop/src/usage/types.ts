export type UsageResolution = 'day' | 'hour';
export type UsageMetric = 'cost' | 'tokens' | 'limits';
export type UsageWindowDays = 1 | 7 | 30 | 90;

export interface UsageSummaryInput {
  sinceDay: string;
  untilDay: string;
  timeZone: string;
  resolution: UsageResolution;
  sinceTime?: string;
  untilTime?: string;
}

export interface UsageTokenTotals {
  uncachedInputTokens: number;
  cachedInputTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  totalTokens: number;
}

export interface UsageProviderBucket {
  provider: string;
  costUsd: number;
  totalTokens: number;
}

export interface UsageDailyTotals {
  day: string;
  costUsd: number;
  totalTokens: number;
  byProvider: Record<string, UsageProviderBucket>;
}

export interface UsageHourlyTotals {
  hourStart: string;
  costUsd: number;
  totalTokens: number;
  byProvider: Record<string, UsageProviderBucket>;
}

export interface UsageProviderTotals {
  provider: string;
  sessions: number;
  costUsd: number;
  totalTokens: number;
  costShare: number;
  tokenShare: number;
}

export interface UsageModelTotals {
  provider: string;
  model: string;
  costUsd: number;
  totalTokens: number;
  unpricedTokens: number;
  costShare: number;
  tokenShare: number;
  tokens: UsageTokenTotals;
  daily: Record<string, { costUsd: number; totalTokens: number }>;
  hourly: Record<string, { costUsd: number; totalTokens: number }>;
}

export interface UsageCategoryCost {
  input: number;
  cacheRead: number;
  cacheWrite: number;
  output: number;
  unsplit: number;
}

export interface UsageSummary {
  window: UsageSummaryInput;
  generatedAt: string;
  sessions: number;
  costUsd: number;
  totalTokens: number;
  uncachedInputTokens: number;
  cachedInputTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  unpricedTokens: number;
  unpricedShare: number;
  estimatedCacheSavingsUsd: number | null;
  categoryCost: UsageCategoryCost;
  providers: UsageProviderTotals[];
  models: UsageModelTotals[];
  daily: UsageDailyTotals[];
  hourly: UsageHourlyTotals[];
}

export type UsageWindowKind = 'session' | 'weekly' | 'monthly' | 'other';

export interface ProviderUsageWindow {
  id: string;
  kind: UsageWindowKind;
  label: string;
  usedPercent: number;
  resetsAt?: string;
  windowDurationMins?: number;
}

export interface ProviderUsageLimits {
  provider: 'claude' | 'antigravity' | 'codex';
  displayName: string;
  checkedAt: string;
  installed: boolean;
  email?: string;
  plan?: string;
  windows: ProviderUsageWindow[];
  unavailable?: {
    reason: 'notInstalled' | 'unauthenticated' | 'unsupported' | 'probeFailed';
    message?: string;
  };
}

export interface UsageLimitsSnapshot {
  checkedAt: string;
  providers: ProviderUsageLimits[];
}

export interface UsageElectronAPI {
  getSummary: (input: UsageSummaryInput) => Promise<UsageSummary>;
  getLimits: (options?: { fresh?: boolean }) => Promise<UsageLimitsSnapshot>;
}
