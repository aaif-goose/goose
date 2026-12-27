import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import {
  enumerateDays,
  enumerateHourStarts,
  formatUsageDay,
  isIgnoredUsageProvider,
  makeDayFormatter,
  normalizeProviderKey,
} from './format';
import type {
  UsageCategoryCost,
  UsageDailyTotals,
  UsageHourlyTotals,
  UsageModelTotals,
  UsageProviderTotals,
  UsageSummary,
  UsageSummaryInput,
} from './types';

const HOUR_MS = 60 * 60 * 1000;
const MILLISECOND_TIMESTAMP_THRESHOLD = 10_000_000_000;

export function resolveSessionsDbPath(
  env: Record<string, string | undefined> = process.env,
  platform: string = process.platform,
  homeDir: string = os.homedir()
): string | null {
  const pathRoot = env.GOOSE_PATH_ROOT?.trim();
  if (pathRoot && path.isAbsolute(pathRoot)) {
    const candidate = path.join(pathRoot, 'data', 'sessions', 'sessions.db');
    return fs.existsSync(candidate) ? candidate : null;
  }

  const candidates: string[] = [];
  if (platform === 'win32') {
    const appData = env.APPDATA || path.join(homeDir, 'AppData', 'Roaming');
    const localAppData = env.LOCALAPPDATA || path.join(homeDir, 'AppData', 'Local');
    candidates.push(
      path.join(appData, 'Block', 'goose', 'data', 'sessions', 'sessions.db'),
      path.join(localAppData, 'Block', 'goose', 'data', 'sessions', 'sessions.db')
    );
  } else {
    const xdgDataHome = env.XDG_DATA_HOME || path.join(homeDir, '.local', 'share');
    candidates.push(
      path.join(xdgDataHome, 'goose', 'sessions', 'sessions.db'),
      path.join(homeDir, 'Library', 'Application Support', 'Block', 'goose', 'sessions', 'sessions.db')
    );
  }

  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      return candidate;
    }
  }
  return null;
}

interface RawUsageRecord {
  sessionId: string;
  provider: string;
  model: string;
  timestampMs: number;
  uncachedInputTokens: number;
  cachedInputTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  totalTokens: number;
  costUsd: number | null;
}

function normalizeTimestampMs(raw: unknown): number | null {
  if (typeof raw === 'number' && Number.isFinite(raw) && raw > 0) {
    return raw > MILLISECOND_TIMESTAMP_THRESHOLD ? raw : raw * 1000;
  }
  if (typeof raw === 'string' && raw.trim()) {
    const trimmed = raw.trim();
    const asNumber = Number(trimmed);
    if (Number.isFinite(asNumber) && asNumber > 0) {
      return asNumber > MILLISECOND_TIMESTAMP_THRESHOLD ? asNumber : asNumber * 1000;
    }
    const isoCandidate =
      /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}/.test(trimmed) && !trimmed.includes('T')
        ? `${trimmed.replace(' ', 'T')}Z`
        : trimmed;
    const parsed = Date.parse(isoCandidate);
    if (Number.isFinite(parsed) && parsed > 0) {
      return parsed;
    }
  }
  return null;
}

function safeNonNegative(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}

function safeCost(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
}

function parseModelFromConfigJson(raw: unknown): string {
  if (typeof raw !== 'string' || !raw.trim()) return 'unknown';
  try {
    const parsed = JSON.parse(raw) as { model_name?: unknown };
    if (typeof parsed.model_name === 'string' && parsed.model_name.trim()) {
      return parsed.model_name.trim();
    }
  } catch {
    // ignore malformed model config
  }
  return 'unknown';
}

function splitTokens(
  rawInput: number,
  rawOutput: number,
  rawCacheRead: number,
  rawCacheWrite: number,
  rawTotal: number
): {
  uncachedInputTokens: number;
  cachedInputTokens: number;
  cacheWriteTokens: number;
  outputTokens: number;
  totalTokens: number;
} {
  const cachedInputTokens = safeNonNegative(rawCacheRead);
  const cacheWriteTokens = safeNonNegative(rawCacheWrite);
  const outputTokens = safeNonNegative(rawOutput);
  const input = safeNonNegative(rawInput);
  const uncachedInputTokens =
    input >= cachedInputTokens + cacheWriteTokens
      ? input - cachedInputTokens - cacheWriteTokens
      : input;
  const computedTotal = uncachedInputTokens + cachedInputTokens + cacheWriteTokens + outputTokens;
  const totalTokens = Math.max(safeNonNegative(rawTotal), computedTotal);
  return {
    uncachedInputTokens,
    cachedInputTokens,
    cacheWriteTokens,
    outputTokens,
    totalTokens,
  };
}

function tableExists(db: DatabaseSync, name: string): boolean {
  const row = db
    .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?")
    .get(name) as { name?: string } | undefined;
  return Boolean(row?.name);
}

function readRecordsFromDatabase(dbPath: string): RawUsageRecord[] {
  const db = new DatabaseSync(dbPath, { readOnly: true });
  try {
    if (!tableExists(db, 'sessions')) {
      return [];
    }

    const records: RawUsageRecord[] = [];
    const hasLedger = tableExists(db, 'usage_ledger');

    if (hasLedger) {
      const ledgerRows = db
        .prepare(
          `
          SELECT
            u.session_id AS session_id,
            s.provider_name AS provider_name,
            COALESCE(NULLIF(TRIM(u.model), ''), '') AS model,
            s.model_config_json AS model_config_json,
            u.created_timestamp AS created_timestamp,
            u.input_tokens AS input_tokens,
            u.output_tokens AS output_tokens,
            u.cache_read_tokens AS cache_read_tokens,
            u.cache_write_tokens AS cache_write_tokens,
            u.total_tokens AS total_tokens,
            u.cost AS cost
          FROM usage_ledger u
          JOIN sessions s ON s.id = u.session_id
          `
        )
        .all() as Array<Record<string, unknown>>;

      for (const row of ledgerRows) {
        const rawProvider = typeof row.provider_name === 'string' ? row.provider_name : null;
        if (isIgnoredUsageProvider(rawProvider)) continue;
        const timestampMs = normalizeTimestampMs(row.created_timestamp);
        if (timestampMs === null) continue;
        const model =
          typeof row.model === 'string' && row.model.trim()
            ? row.model.trim()
            : parseModelFromConfigJson(row.model_config_json);
        const tokens = splitTokens(
          safeNonNegative(row.input_tokens),
          safeNonNegative(row.output_tokens),
          safeNonNegative(row.cache_read_tokens),
          safeNonNegative(row.cache_write_tokens),
          safeNonNegative(row.total_tokens)
        );
        const costUsd = safeCost(row.cost);
        if (tokens.totalTokens === 0 && (costUsd === null || costUsd === 0)) continue;
        records.push({
          sessionId: String(row.session_id),
          provider: normalizeProviderKey(rawProvider),
          model,
          timestampMs,
          ...tokens,
          costUsd,
        });
      }
    }

    // Include legacy sessions that recorded accumulated totals before usage_ledger existed.
    const fallbackSql = hasLedger
      ? `
        SELECT
          s.id AS session_id,
          s.provider_name AS provider_name,
          s.model_config_json AS model_config_json,
          COALESCE(s.updated_at, s.created_at) AS ts,
          COALESCE(s.accumulated_input_tokens, s.input_tokens, 0) AS input_tokens,
          COALESCE(s.accumulated_output_tokens, s.output_tokens, 0) AS output_tokens,
          COALESCE(s.accumulated_cache_read_tokens, s.cache_read_tokens, 0) AS cache_read_tokens,
          COALESCE(s.accumulated_cache_write_tokens, s.cache_write_tokens, 0) AS cache_write_tokens,
          COALESCE(s.accumulated_total_tokens, s.total_tokens, 0) AS total_tokens,
          s.accumulated_cost AS cost
        FROM sessions s
        WHERE NOT EXISTS (SELECT 1 FROM usage_ledger u WHERE u.session_id = s.id)
          AND (
            COALESCE(s.accumulated_total_tokens, s.total_tokens, 0) > 0
            OR COALESCE(s.accumulated_cost, 0) > 0
          )
      `
      : `
        SELECT
          s.id AS session_id,
          s.provider_name AS provider_name,
          s.model_config_json AS model_config_json,
          COALESCE(s.updated_at, s.created_at) AS ts,
          COALESCE(s.accumulated_input_tokens, s.input_tokens, 0) AS input_tokens,
          COALESCE(s.accumulated_output_tokens, s.output_tokens, 0) AS output_tokens,
          COALESCE(s.accumulated_cache_read_tokens, s.cache_read_tokens, 0) AS cache_read_tokens,
          COALESCE(s.accumulated_cache_write_tokens, s.cache_write_tokens, 0) AS cache_write_tokens,
          COALESCE(s.accumulated_total_tokens, s.total_tokens, 0) AS total_tokens,
          s.accumulated_cost AS cost
        FROM sessions s
        WHERE COALESCE(s.accumulated_total_tokens, s.total_tokens, 0) > 0
           OR COALESCE(s.accumulated_cost, 0) > 0
      `;

    const fallbackRows = db.prepare(fallbackSql).all() as Array<Record<string, unknown>>;
    for (const row of fallbackRows) {
      const rawProvider = typeof row.provider_name === 'string' ? row.provider_name : null;
      if (isIgnoredUsageProvider(rawProvider)) continue;
      const timestampMs = normalizeTimestampMs(row.ts);
      if (timestampMs === null) continue;
      const tokens = splitTokens(
        safeNonNegative(row.input_tokens),
        safeNonNegative(row.output_tokens),
        safeNonNegative(row.cache_read_tokens),
        safeNonNegative(row.cache_write_tokens),
        safeNonNegative(row.total_tokens)
      );
      const costUsd = safeCost(row.cost);
      if (tokens.totalTokens === 0 && (costUsd === null || costUsd === 0)) continue;
      records.push({
        sessionId: String(row.session_id),
        provider: normalizeProviderKey(rawProvider),
        model: parseModelFromConfigJson(row.model_config_json),
        timestampMs,
        ...tokens,
        costUsd,
      });
    }

    return records;
  } finally {
    db.close();
  }
}

function emptyUsageSummary(window: UsageSummaryInput): UsageSummary {
  const days = enumerateDays(window.sinceDay, window.untilDay);
  const hours =
    window.sinceTime && window.untilTime
      ? enumerateHourStarts(window.sinceTime, window.untilTime)
      : [];
  return {
    window,
    generatedAt: new Date().toISOString(),
    sessions: 0,
    costUsd: 0,
    totalTokens: 0,
    uncachedInputTokens: 0,
    cachedInputTokens: 0,
    cacheWriteTokens: 0,
    outputTokens: 0,
    unpricedTokens: 0,
    unpricedShare: 0,
    estimatedCacheSavingsUsd: null,
    categoryCost: { input: 0, cacheRead: 0, cacheWrite: 0, output: 0, unsplit: 0 },
    providers: [],
    models: [],
    daily: days.map((day) => ({ day, costUsd: 0, totalTokens: 0, byProvider: {} })),
    hourly: hours.map((hourStart) => ({ hourStart, costUsd: 0, totalTokens: 0, byProvider: {} })),
  };
}

/**
 * Attribute a turn's total cost across token types using standard relative pricing ratios
 * (input=1, cacheRead=0.1, cacheWrite=1.25, output=4) so Cost-by-type share bars remain informative
 * even when the ledger stores only a single turn cost.
 */
function addWeightedCategoryCost(
  categoryCost: UsageCategoryCost,
  record: RawUsageRecord,
  cost: number
): number {
  const wInput = record.uncachedInputTokens * 1.0;
  const wCacheRead = record.cachedInputTokens * 0.1;
  const wCacheWrite = record.cacheWriteTokens * 1.25;
  const wOutput = record.outputTokens * 4.0;
  const weightSum = wInput + wCacheRead + wCacheWrite + wOutput;
  if (weightSum <= 0) {
    categoryCost.unsplit += cost;
    return 0;
  }
  categoryCost.input += cost * (wInput / weightSum);
  categoryCost.cacheRead += cost * (wCacheRead / weightSum);
  categoryCost.cacheWrite += cost * (wCacheWrite / weightSum);
  categoryCost.output += cost * (wOutput / weightSum);

  // Saved cost vs paying full input price for cached reads (0.9x of uncached input rate).
  if (record.cachedInputTokens > 0) {
    const unitInputPrice = cost / weightSum;
    return record.cachedInputTokens * unitInputPrice * 0.9;
  }
  return 0;
}

export function aggregateUsageRecords(
  records: readonly RawUsageRecord[],
  window: UsageSummaryInput
): UsageSummary {
  const summary = emptyUsageSummary(window);
  const dayFormatter = makeDayFormatter(window.timeZone);
  const hourly = window.resolution === 'hour' && Boolean(window.sinceTime && window.untilTime);
  const sinceMs = window.sinceTime ? Date.parse(window.sinceTime) : null;
  const untilMs = window.untilTime ? Date.parse(window.untilTime) : null;

  const dailyByKey = new Map<string, UsageDailyTotals>(
    summary.daily.map((entry) => [entry.day, entry])
  );
  const hourlyByKey = new Map<string, UsageHourlyTotals>(
    summary.hourly.map((entry) => [entry.hourStart, entry])
  );
  const hourKeys = summary.hourly.map((entry) => entry.hourStart);

  const sessionSet = new Set<string>();
  const providerAgg = new Map<
    string,
    { sessions: Set<string>; costUsd: number; totalTokens: number }
  >();
  const modelAgg = new Map<string, UsageModelTotals>();
  let totalSavings = 0;
  let hasCacheSavingsEstimate = false;

  for (const record of records) {
    const dayKey = formatUsageDay(dayFormatter, record.timestampMs);
    let hourKey: string | null = null;

    if (hourly && sinceMs !== null && untilMs !== null) {
      if (record.timestampMs < sinceMs || record.timestampMs >= untilMs) continue;
      const bucketIndex = Math.floor((record.timestampMs - sinceMs) / HOUR_MS);
      hourKey = hourKeys[bucketIndex] ?? null;
      if (!hourKey) continue;
    } else {
      if (dayKey < window.sinceDay || dayKey > window.untilDay) continue;
    }

    const cost = record.costUsd ?? 0;
    const isUnpriced = record.costUsd === null;

    sessionSet.add(record.sessionId);
    summary.costUsd += cost;
    summary.totalTokens += record.totalTokens;
    summary.uncachedInputTokens += record.uncachedInputTokens;
    summary.cachedInputTokens += record.cachedInputTokens;
    summary.cacheWriteTokens += record.cacheWriteTokens;
    summary.outputTokens += record.outputTokens;
    if (isUnpriced) {
      summary.unpricedTokens += record.totalTokens;
    } else if (cost > 0) {
      const saved = addWeightedCategoryCost(summary.categoryCost, record, cost);
      if (saved > 0) {
        totalSavings += saved;
        hasCacheSavingsEstimate = true;
      }
    }

    let pEntry = providerAgg.get(record.provider);
    if (!pEntry) {
      pEntry = { sessions: new Set(), costUsd: 0, totalTokens: 0 };
      providerAgg.set(record.provider, pEntry);
    }
    pEntry.sessions.add(record.sessionId);
    pEntry.costUsd += cost;
    pEntry.totalTokens += record.totalTokens;

    const modelKey = `${record.provider}:${record.model}`;
    let mEntry = modelAgg.get(modelKey);
    if (!mEntry) {
      mEntry = {
        provider: record.provider,
        model: record.model,
        costUsd: 0,
        totalTokens: 0,
        unpricedTokens: 0,
        costShare: 0,
        tokenShare: 0,
        tokens: {
          uncachedInputTokens: 0,
          cachedInputTokens: 0,
          cacheWriteTokens: 0,
          outputTokens: 0,
          totalTokens: 0,
        },
        daily: {},
        hourly: {},
      };
      modelAgg.set(modelKey, mEntry);
    }
    mEntry.costUsd += cost;
    mEntry.totalTokens += record.totalTokens;
    if (isUnpriced) mEntry.unpricedTokens += record.totalTokens;
    mEntry.tokens.uncachedInputTokens += record.uncachedInputTokens;
    mEntry.tokens.cachedInputTokens += record.cachedInputTokens;
    mEntry.tokens.cacheWriteTokens += record.cacheWriteTokens;
    mEntry.tokens.outputTokens += record.outputTokens;
    mEntry.tokens.totalTokens += record.totalTokens;

    const dayBucket = dailyByKey.get(dayKey);
    if (dayBucket) {
      dayBucket.costUsd += cost;
      dayBucket.totalTokens += record.totalTokens;
      const pDay = dayBucket.byProvider[record.provider] ?? {
        provider: record.provider,
        costUsd: 0,
        totalTokens: 0,
      };
      pDay.costUsd += cost;
      pDay.totalTokens += record.totalTokens;
      dayBucket.byProvider[record.provider] = pDay;
    }
    const mDay = mEntry.daily[dayKey] ?? { costUsd: 0, totalTokens: 0 };
    mDay.costUsd += cost;
    mDay.totalTokens += record.totalTokens;
    mEntry.daily[dayKey] = mDay;

    if (hourKey) {
      const hourBucket = hourlyByKey.get(hourKey);
      if (hourBucket) {
        hourBucket.costUsd += cost;
        hourBucket.totalTokens += record.totalTokens;
        const pHour = hourBucket.byProvider[record.provider] ?? {
          provider: record.provider,
          costUsd: 0,
          totalTokens: 0,
        };
        pHour.costUsd += cost;
        pHour.totalTokens += record.totalTokens;
        hourBucket.byProvider[record.provider] = pHour;
      }
      const mHour = mEntry.hourly[hourKey] ?? { costUsd: 0, totalTokens: 0 };
      mHour.costUsd += cost;
      mHour.totalTokens += record.totalTokens;
      mEntry.hourly[hourKey] = mHour;
    }
  }

  summary.sessions = sessionSet.size;
  summary.unpricedShare =
    summary.totalTokens > 0 ? summary.unpricedTokens / summary.totalTokens : 0;
  summary.estimatedCacheSavingsUsd = hasCacheSavingsEstimate ? totalSavings : null;

  const providers: UsageProviderTotals[] = [...providerAgg.entries()]
    .map(([provider, entry]) => ({
      provider,
      sessions: entry.sessions.size,
      costUsd: entry.costUsd,
      totalTokens: entry.totalTokens,
      costShare: summary.costUsd > 0 ? entry.costUsd / summary.costUsd : 0,
      tokenShare: summary.totalTokens > 0 ? entry.totalTokens / summary.totalTokens : 0,
    }))
    .sort((a, b) => b.costUsd - a.costUsd || b.totalTokens - a.totalTokens);

  const models: UsageModelTotals[] = [...modelAgg.values()]
    .map((entry) => ({
      ...entry,
      costShare: summary.costUsd > 0 ? entry.costUsd / summary.costUsd : 0,
      tokenShare: summary.totalTokens > 0 ? entry.totalTokens / summary.totalTokens : 0,
    }))
    .sort((a, b) => b.costUsd - a.costUsd || b.totalTokens - a.totalTokens);

  summary.providers = providers;
  summary.models = models;
  return summary;
}

export function readPatbeamUsageSummary(
  input: UsageSummaryInput,
  options?: { dbPath?: string | null }
): UsageSummary {
  const dbPath = options?.dbPath !== undefined ? options.dbPath : resolveSessionsDbPath();
  if (!dbPath || !fs.existsSync(dbPath)) {
    return emptyUsageSummary(input);
  }
  try {
    const records = readRecordsFromDatabase(dbPath);
    return aggregateUsageRecords(records, input);
  } catch {
    return emptyUsageSummary(input);
  }
}
