import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { describe, expect, it } from 'vitest';
import {
  formatDuration,
  formatResetsIn,
  formatTokens,
  formatUsd,
  makeWindow,
  normalizeProviderKey,
  paceOf,
  paceRemainingPercent,
  remainingPercent,
} from './format';
import {
  parseAntigravityUsageOutput,
  parseClaudeUsageResponse,
  parseCodexRateLimitsResult,
} from './limitsProbe';
import { readPatbeamUsageSummary } from './sessionUsageReader';

describe('usage format helpers', () => {
  it('formats tokens, currency, and durations cleanly', () => {
    expect(formatTokens(420)).toBe('420');
    expect(formatTokens(1_500)).toBe('1.5K');
    expect(formatTokens(1_250_000)).toBe('1.25M');
    expect(formatUsd(1.5215)).toBe('$1.52');
    expect(formatDuration(4 * 24 * 60 * 60_000 + 4 * 60 * 60_000)).toBe('4d 4h');
    expect(formatDuration(2 * 60 * 60_000 + 15 * 60_000)).toBe('2h 15m');
    expect(formatDuration(2 * 60_000)).toBe('2m');
  });

  it('computes remaining percent, pace, and reset countdown', () => {
    const now = Date.parse('2026-12-27T10:00:00Z');
    const win = {
      usedPercent: 97,
      windowDurationMins: 7 * 24 * 60,
      resetsAt: '2026-12-31T14:00:00Z',
    };
    expect(remainingPercent(win)).toBe(3);
    expect(paceOf(win, now)).toBe('ahead');
    expect(paceRemainingPercent(win, now)).toBe(60);
    expect(formatResetsIn(win, now, 'refill')).toBe('↻ 4d 4h');
  });

  it('normalizes patbeam provider IDs', () => {
    expect(normalizeProviderKey('claude-acp')).toBe('claude');
    expect(normalizeProviderKey('antigravity-acp')).toBe('antigravity');
    expect(normalizeProviderKey('chatgpt_codex')).toBe('codex');
    expect(normalizeProviderKey('vibe-acp')).toBe('vibe');
  });
});

describe('CLI rate limit parsers', () => {
  it('parses Claude get_usage payload including model-scoped windows', () => {
    const result = parseClaudeUsageResponse(
      {
        rate_limits_available: true,
        subscription_type: 'max',
        rate_limits: {
          five_hour: null,
          seven_day: { utilization: 97, resets_at: '2026-12-31T15:00:00+00:00' },
          model_scoped: [
            { display_name: 'Fable', utilization: 14, resets_at: '2026-12-31T15:00:00+00:00' },
          ],
        },
      },
      { checkedAt: '2026-12-27T10:00:00Z', email: 'user@example.com' }
    );

    expect(result.provider).toBe('claude');
    expect(result.plan).toBe('Max');
    expect(result.email).toBe('user@example.com');
    expect(result.windows).toHaveLength(2);
    expect(result.windows[0]).toMatchObject({
      id: 'seven_day',
      label: 'Weekly',
      usedPercent: 97,
    });
    expect(result.windows[1]).toMatchObject({
      id: 'seven_day_fable',
      label: 'Fable',
      usedPercent: 14,
    });
  });

  it('parses Antigravity agy usage --json output in T3 order', () => {
    const stdout = JSON.stringify({
      status: 'SUCCESS',
      command: {
        name: 'usage',
        data: {
          groups: [
            {
              name: 'Gemini Models',
              buckets: [
                {
                  id: 'gemini-weekly',
                  window: 'weekly',
                  remaining_fraction: 0.76,
                  reset_time: '2026-12-30T08:52:32Z',
                },
                {
                  id: 'gemini-5h',
                  window: '5h',
                  remaining_fraction: 0.77,
                  reset_time: '2026-12-27T15:14:20Z',
                },
              ],
            },
            {
              name: 'Claude and GPT models',
              buckets: [
                { id: '3p-weekly', window: 'weekly', remaining_fraction: 1 },
                { id: '3p-5h', window: '5h', remaining_fraction: 1 },
              ],
            },
          ],
        },
      },
    });

    const result = parseAntigravityUsageOutput(stdout, { checkedAt: '2026-12-27T10:00:00Z' });
    expect(result.windows.map((w) => w.label)).toEqual([
      'Session',
      'Weekly',
      'Claude and GPT session',
      'Claude and GPT weekly',
    ]);
    expect(remainingPercent(result.windows[0])).toBe(77);
    expect(remainingPercent(result.windows[1])).toBe(76);
    expect(remainingPercent(result.windows[2])).toBe(100);
  });

  it('parses Codex account/rateLimits/read payload', () => {
    const result = parseCodexRateLimitsResult(
      {
        rateLimitsByLimitId: {
          codex: {
            limitId: 'codex',
            planType: 'plus',
            primary: { usedPercent: 18, windowDurationMins: 300, resetsAt: 1798384650 },
            secondary: { usedPercent: 42, windowDurationMins: 10080, resetsAt: 1798971450 },
          },
        },
      },
      { checkedAt: '2026-12-27T10:00:00Z' }
    );

    expect(result.plan).toBe('ChatGPT Plus');
    expect(result.windows).toHaveLength(2);
    expect(result.windows[0]).toMatchObject({ label: 'Session', usedPercent: 18 });
    expect(result.windows[1]).toMatchObject({ label: 'Weekly', usedPercent: 42 });
  });
});

describe('sessionUsageReader', () => {
  it('aggregates usage_ledger and fallback sessions from SQLite while ignoring mock providers', () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'patbeam-usage-test-'));
    const dbPath = path.join(tmpDir, 'sessions.db');
    try {
      const db = new DatabaseSync(dbPath);
      db.exec(`
        CREATE TABLE sessions (
          id TEXT PRIMARY KEY,
          provider_name TEXT,
          model_config_json TEXT,
          created_at TIMESTAMP,
          updated_at TIMESTAMP,
          input_tokens INTEGER,
          output_tokens INTEGER,
          cache_read_tokens INTEGER,
          cache_write_tokens INTEGER,
          total_tokens INTEGER,
          accumulated_input_tokens INTEGER,
          accumulated_output_tokens INTEGER,
          accumulated_cache_read_tokens INTEGER,
          accumulated_cache_write_tokens INTEGER,
          accumulated_total_tokens INTEGER,
          accumulated_cost REAL
        );
        CREATE TABLE usage_ledger (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          session_id TEXT NOT NULL,
          created_timestamp INTEGER NOT NULL,
          model TEXT,
          input_tokens INTEGER,
          output_tokens INTEGER,
          total_tokens INTEGER,
          cache_read_tokens INTEGER,
          cache_write_tokens INTEGER,
          cost REAL,
          cost_source TEXT,
          is_compaction INTEGER DEFAULT 0
        );
      `);

      const now = new Date('2026-12-27T12:00:00Z');
      const ts1 = Math.floor(Date.parse('2026-12-27T10:00:00Z') / 1000);
      const ts2 = Math.floor(Date.parse('2026-12-26T10:00:00Z') / 1000);

      db.prepare(
        `INSERT INTO sessions (id, provider_name, model_config_json, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?)`
      ).run('s1', 'chatgpt_codex', '{"model_name":"gpt-5.4"}', '2026-12-27 10:00:00', '2026-12-27 10:00:00');

      db.prepare(
        `INSERT INTO sessions (id, provider_name, model_config_json, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?)`
      ).run('s2', 'antigravity-acp', '{"model_name":"gemini-4-neon"}', '2026-12-26 10:00:00', '2026-12-26 10:00:00');

      // Legacy fallback session without usage_ledger rows
      db.prepare(
        `INSERT INTO sessions (id, provider_name, model_config_json, created_at, updated_at, accumulated_input_tokens, accumulated_output_tokens, accumulated_total_tokens, accumulated_cost)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`
      ).run('s3', 'claude-acp', '{"model_name":"claude-sonnet-4"}', '2026-12-25 10:00:00', '2026-12-25 10:00:00', 10000, 2000, 12000, 0.25);

      // Mock session should be ignored
      db.prepare(
        `INSERT INTO sessions (id, provider_name, model_config_json, created_at, updated_at, accumulated_total_tokens, accumulated_cost)
         VALUES (?, ?, ?, ?, ?, ?, ?)`
      ).run('s-mock', 'assistant-only-mock', '{"model_name":"mock"}', '2026-12-27 10:00:00', '2026-12-27 10:00:00', 50000, 99.0);

      db.prepare(
        `INSERT INTO usage_ledger (session_id, created_timestamp, model, input_tokens, output_tokens, total_tokens, cache_read_tokens, cache_write_tokens, cost)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`
      ).run('s1', ts1, 'gpt-5.4', 50000, 1000, 51000, 40000, 0, 0.5);

      db.prepare(
        `INSERT INTO usage_ledger (session_id, created_timestamp, model, input_tokens, output_tokens, total_tokens, cache_read_tokens, cache_write_tokens, cost)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`
      ).run('s2', ts2, 'gemini-4-neon', 30000, 2000, 32000, 0, 0, 0.3);

      db.close();

      const window = makeWindow(7, now, 'day');
      const summary = readPatbeamUsageSummary({ ...window, timeZone: 'UTC' }, { dbPath });

      expect(summary.sessions).toBe(3);
      expect(summary.costUsd).toBeCloseTo(1.05, 4);
      expect(summary.totalTokens).toBe(95000);
      expect(summary.cachedInputTokens).toBe(40000);
      expect(summary.uncachedInputTokens).toBe(50000); // 10k from s1 + 30k from s2 + 10k from s3
      expect(summary.outputTokens).toBe(5000);
      expect(summary.providers.map((p) => p.provider)).toEqual(['codex', 'antigravity', 'claude']);
      expect(summary.models.map((m) => m.model)).toEqual([
        'gpt-5.4',
        'gemini-4-neon',
        'claude-sonnet-4',
      ]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});
