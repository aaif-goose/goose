import { spawn } from 'node:child_process';
import os from 'node:os';
import readline from 'node:readline';
import {
  getCliProcessEnvironment,
  killProcessGroup,
  resolveExecutableOnPath,
  runCommand,
} from '../cliProviders/drivers';
import type { ProcessEnvMap } from '../cliProviders/urlPolicy';
import { clampPercent, sortUsageWindows } from './format';
import type {
  ProviderUsageLimits,
  ProviderUsageWindow,
  UsageLimitsSnapshot,
  UsageWindowKind,
} from './types';

const SESSION_MINS = 5 * 60;
const WEEK_MINS = 7 * 24 * 60;
const MONTH_MINS = 30 * 24 * 60;

const CLAUDE_PROBE_TIMEOUT_MS = 12_000;
const ANTIGRAVITY_PROBE_TIMEOUT_MS = 20_000;
const CODEX_PROBE_TIMEOUT_MS = 10_000;
const LIMITS_CACHE_TTL_MS = 30_000;

function isoFromString(value: unknown): string | undefined {
  if (typeof value !== 'string' || !value.trim()) return undefined;
  const ms = Date.parse(value);
  return Number.isFinite(ms) && ms > 0 ? new Date(ms).toISOString() : undefined;
}

function isoFromEpochSeconds(value: unknown): string | undefined {
  if (typeof value !== 'number' || !Number.isFinite(value) || value <= 0) return undefined;
  return new Date(value * 1000).toISOString();
}

function scopeId(displayName: string): string {
  return `seven_day_${displayName.toLowerCase().replace(/[^a-z0-9]+/g, '_')}`;
}

function formatPlanLabel(raw: unknown): string | undefined {
  if (typeof raw !== 'string' || !raw.trim()) return undefined;
  const normalized = raw.trim();
  const lower = normalized.toLowerCase();
  if (lower === 'pro') return 'Pro';
  if (lower === 'max') return 'Max';
  if (lower === 'ultra') return 'Ultra';
  if (lower === 'plus') return 'ChatGPT Plus';
  if (lower === 'team') return 'Team';
  if (lower === 'enterprise') return 'Enterprise';
  if (lower === 'free') return 'Free';
  return normalized;
}

function percentFromAmounts(used: unknown, limit: unknown): number | undefined {
  if (
    typeof used !== 'number' ||
    typeof limit !== 'number' ||
    !Number.isFinite(used) ||
    !Number.isFinite(limit) ||
    used < 0 ||
    limit <= 0
  ) {
    return undefined;
  }
  return clampPercent((used / limit) * 100);
}

interface ClaudeRateLimitBucket {
  utilization?: unknown;
  resets_at?: unknown;
}

interface ClaudeModelScopedBucket {
  display_name?: unknown;
  utilization?: unknown;
  resets_at?: unknown;
}

interface ClaudeUsageResponsePayload {
  rate_limits_available?: unknown;
  subscription_type?: unknown;
  rate_limits?: {
    five_hour?: ClaudeRateLimitBucket | null;
    seven_day?: ClaudeRateLimitBucket | null;
    model_scoped?: ClaudeModelScopedBucket[] | null;
    spend?: {
      enabled?: unknown;
      used?: { amount_minor?: unknown; currency?: unknown; exponent?: unknown } | null;
      limit?: { amount_minor?: unknown; currency?: unknown; exponent?: unknown } | null;
    } | null;
    extra_usage?: {
      is_enabled?: unknown;
      used_credits?: unknown;
      monthly_limit?: unknown;
      utilization?: unknown;
    } | null;
  } | null;
}

export function parseClaudeUsageResponse(
  response: ClaudeUsageResponsePayload | null | undefined,
  options: { checkedAt: string; email?: string; plan?: string }
): ProviderUsageLimits {
  const { checkedAt, email, plan } = options;
  const resolvedPlan = plan ?? formatPlanLabel(response?.subscription_type);

  if (!response?.rate_limits_available || !response.rate_limits) {
    return {
      provider: 'claude',
      displayName: 'Claude',
      checkedAt,
      installed: true,
      email,
      plan: resolvedPlan,
      windows: [],
      unavailable: {
        reason: response?.rate_limits_available ? 'probeFailed' : 'unsupported',
        message: response?.rate_limits_available
          ? 'Could not read Claude usage limits.'
          : 'This Claude account does not report subscription limits.',
      },
    };
  }

  const limits = response.rate_limits;
  const windows: ProviderUsageWindow[] = [];

  if (limits.five_hour && typeof limits.five_hour.utilization === 'number') {
    windows.push({
      id: 'five_hour',
      kind: 'session',
      label: 'Session',
      usedPercent: clampPercent(limits.five_hour.utilization),
      windowDurationMins: SESSION_MINS,
      resetsAt: isoFromString(limits.five_hour.resets_at),
    });
  }

  if (limits.seven_day && typeof limits.seven_day.utilization === 'number') {
    windows.push({
      id: 'seven_day',
      kind: 'weekly',
      label: 'Weekly',
      usedPercent: clampPercent(limits.seven_day.utilization),
      windowDurationMins: WEEK_MINS,
      resetsAt: isoFromString(limits.seven_day.resets_at),
    });
  }

  if (Array.isArray(limits.model_scoped)) {
    for (const entry of limits.model_scoped) {
      if (typeof entry?.display_name !== 'string' || typeof entry.utilization !== 'number') {
        continue;
      }
      windows.push({
        id: scopeId(entry.display_name),
        kind: 'weekly',
        label: entry.display_name,
        usedPercent: clampPercent(entry.utilization),
        windowDurationMins: WEEK_MINS,
        resetsAt: isoFromString(entry.resets_at),
      });
    }
  }

  let spendPercent: number | undefined;
  const spend = limits.spend;
  if (
    spend?.enabled === true &&
    spend.used &&
    spend.limit &&
    typeof spend.used.currency === 'string' &&
    spend.used.currency.trim() &&
    spend.used.currency === spend.limit.currency &&
    spend.used.exponent === spend.limit.exponent
  ) {
    spendPercent = percentFromAmounts(spend.used.amount_minor, spend.limit.amount_minor);
  }
  if (spendPercent === undefined && limits.extra_usage?.is_enabled === true) {
    spendPercent =
      percentFromAmounts(limits.extra_usage.used_credits, limits.extra_usage.monthly_limit) ??
      (typeof limits.extra_usage.utilization === 'number'
        ? clampPercent(limits.extra_usage.utilization)
        : undefined);
  }
  if (spendPercent !== undefined) {
    windows.push({
      id: 'monthly_spend',
      kind: 'monthly',
      label: 'Monthly spend',
      usedPercent: spendPercent,
    });
  }

  return {
    provider: 'claude',
    displayName: 'Claude',
    checkedAt,
    installed: true,
    email,
    plan: resolvedPlan,
    windows: sortUsageWindows('claude', windows),
  };
}

interface AntigravityUsageBucket {
  id?: unknown;
  name?: unknown;
  window?: unknown;
  remaining_fraction?: unknown;
  reset_time?: unknown;
}

interface AntigravityUsageGroup {
  name?: unknown;
  description?: unknown;
  buckets?: AntigravityUsageBucket[];
}

export function parseAntigravityUsageOutput(
  stdout: string,
  options: { checkedAt: string; email?: string }
): ProviderUsageLimits {
  const { checkedAt, email } = options;
  let parsed: {
    status?: unknown;
    command?: { name?: unknown; data?: { groups?: AntigravityUsageGroup[] } };
  };
  try {
    parsed = JSON.parse(stdout.trim()) as typeof parsed;
  } catch {
    return {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt,
      installed: true,
      email,
      windows: [],
      unavailable: {
        reason: 'probeFailed',
        message: 'Could not read Antigravity limits.',
      },
    };
  }

  if (parsed.status !== 'SUCCESS' || parsed.command?.name !== 'usage') {
    return {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt,
      installed: true,
      email,
      windows: [],
      unavailable: {
        reason: 'probeFailed',
        message: 'Could not read Antigravity limits.',
      },
    };
  }

  const groups = Array.isArray(parsed.command.data?.groups) ? parsed.command.data.groups : [];
  if (
    groups.every((g) => !g.buckets?.length) &&
    groups.some(
      (g) =>
        typeof g.description === 'string' &&
        /contact your administrator for usage details/i.test(g.description)
    )
  ) {
    return {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt,
      installed: true,
      email,
      windows: [],
      unavailable: {
        reason: 'unsupported',
        message: 'Google does not report remaining quota for this managed account.',
      },
    };
  }

  const windowMap: Record<string, { kind: UsageWindowKind; label: string; mins: number }> = {
    '5h': { kind: 'session', label: 'Session', mins: SESSION_MINS },
    weekly: { kind: 'weekly', label: 'Weekly', mins: WEEK_MINS },
  };

  const windows: ProviderUsageWindow[] = [];
  for (const group of groups) {
    const rawName = typeof group.name === 'string' ? group.name.trim() : '';
    const normalizedFamily = rawName.replace(/^(gemini|claude and gpt)\s+models$/i, '$1');
    for (const bucket of group.buckets ?? []) {
      if (typeof bucket.id !== 'string') continue;
      if (
        typeof bucket.remaining_fraction !== 'number' ||
        !Number.isFinite(bucket.remaining_fraction)
      ) {
        continue;
      }
      const winKey = typeof bucket.window === 'string' ? bucket.window : '';
      const meta = windowMap[winKey];
      const family =
        normalizedFamily ||
        (bucket.id.startsWith('gemini-')
          ? 'Gemini'
          : bucket.id.startsWith('3p-')
            ? 'Claude and GPT'
            : 'Antigravity');
      const fallbackName = typeof bucket.name === 'string' && bucket.name.trim() ? bucket.name.trim() : 'quota';
      const label =
        meta && family.toLowerCase() === 'gemini'
          ? meta.label
          : `${family} ${meta?.kind ?? fallbackName}`;
      windows.push({
        id: bucket.id,
        kind: meta?.kind ?? 'other',
        label,
        usedPercent: clampPercent((1 - bucket.remaining_fraction) * 100),
        resetsAt: isoFromString(bucket.reset_time),
        ...(meta ? { windowDurationMins: meta.mins } : {}),
      });
    }
  }

  if (windows.length === 0) {
    return {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt,
      installed: true,
      email,
      windows: [],
      unavailable: {
        reason: 'probeFailed',
        message: 'Antigravity did not return usable quota information.',
      },
    };
  }

  return {
    provider: 'antigravity',
    displayName: 'Antigravity',
    checkedAt,
    installed: true,
    email,
    windows: sortUsageWindows('antigravity', windows),
  };
}

interface CodexRateLimitWindowPayload {
  usedPercent?: unknown;
  resetsAt?: unknown;
  windowDurationMins?: unknown;
}

interface CodexRateLimitSnapshotPayload {
  limitId?: unknown;
  planType?: unknown;
  primary?: CodexRateLimitWindowPayload | null;
  secondary?: CodexRateLimitWindowPayload | null;
  individualLimit?: {
    remainingPercent?: unknown;
    resetsAt?: unknown;
  } | null;
}

export function parseCodexRateLimitsResult(
  result: {
    rateLimits?: CodexRateLimitSnapshotPayload | null;
    rateLimitsByLimitId?: Record<string, CodexRateLimitSnapshotPayload> | null;
  } | null,
  options: { checkedAt: string }
): ProviderUsageLimits {
  const { checkedAt } = options;
  const snapshot = result?.rateLimitsByLimitId?.codex ?? result?.rateLimits;
  if (!snapshot) {
    return {
      provider: 'codex',
      displayName: 'Codex',
      checkedAt,
      installed: true,
      windows: [],
      unavailable: {
        reason: 'probeFailed',
        message: 'Codex did not return rate-limit information.',
      },
    };
  }

  const plan = formatPlanLabel(snapshot.planType);
  const isMonthlyPlan = snapshot.planType === 'free' || snapshot.planType === 'go';
  const windows: ProviderUsageWindow[] = [];

  const positions = [
    ['primary', snapshot.primary, isMonthlyPlan ? MONTH_MINS : SESSION_MINS],
    ['secondary', snapshot.secondary, WEEK_MINS],
  ] as const;

  for (const [id, win, fallbackMins] of positions) {
    if (!win || typeof win.usedPercent !== 'number' || !Number.isFinite(win.usedPercent)) continue;
    const mins =
      typeof win.windowDurationMins === 'number' && Number.isFinite(win.windowDurationMins)
        ? win.windowDurationMins
        : fallbackMins;
    const kind: UsageWindowKind =
      mins >= MONTH_MINS ? 'monthly' : mins >= WEEK_MINS ? 'weekly' : 'session';
    const label = kind === 'session' ? 'Session' : kind === 'weekly' ? 'Weekly' : 'Monthly';
    windows.push({
      id,
      kind,
      label,
      usedPercent: clampPercent(win.usedPercent),
      windowDurationMins: mins,
      resetsAt: isoFromEpochSeconds(win.resetsAt),
    });
  }

  const individual = snapshot.individualLimit;
  if (
    individual &&
    typeof individual.remainingPercent === 'number' &&
    Number.isFinite(individual.remainingPercent)
  ) {
    windows.push({
      id: 'individual',
      kind: 'monthly',
      label: 'Monthly credit limit',
      usedPercent: clampPercent(100 - individual.remainingPercent),
      resetsAt: isoFromEpochSeconds(individual.resetsAt),
    });
  }

  // Seat-based Codex plans spend credits only after their plan windows.
  const filteredWindows = windows.some((w) => w.id === 'primary' || w.id === 'secondary')
    ? windows.filter((w) => w.id !== 'individual')
    : windows;

  return {
    provider: 'codex',
    displayName: 'Codex',
    checkedAt,
    installed: true,
    plan,
    windows: sortUsageWindows('codex', filteredWindows),
    ...(filteredWindows.length === 0
      ? {
          unavailable: {
            reason: 'unsupported' as const,
            message: 'No active Codex rate-limit windows reported.',
          },
        }
      : {}),
  };
}

async function probeClaudeLimits(env: ProcessEnvMap): Promise<ProviderUsageLimits> {
  const checkedAt = new Date().toISOString();
  const binaryPath = resolveExecutableOnPath('claude', env);
  if (!binaryPath) {
    return {
      provider: 'claude',
      displayName: 'Claude',
      checkedAt,
      installed: false,
      windows: [],
      unavailable: { reason: 'notInstalled' },
    };
  }

  return new Promise((resolve) => {
    const isUnix = process.platform !== 'win32';
    const child = spawn(
      binaryPath,
      [
        '--output-format',
        'stream-json',
        '--input-format',
        'stream-json',
        '--verbose',
        '--no-session-persistence',
      ],
      {
        env,
        cwd: os.homedir(),
        stdio: ['pipe', 'pipe', 'pipe'],
        detached: isUnix,
      }
    );

    let settled = false;
    let email: string | undefined;
    let plan: string | undefined;
    const rl = readline.createInterface({ input: child.stdout! });

    const finish = (result: ProviderUsageLimits) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      rl.close();
      killProcessGroup(child);
      resolve(result);
    };

    const timer = setTimeout(() => {
      finish({
        provider: 'claude',
        displayName: 'Claude',
        checkedAt,
        installed: true,
        email,
        plan,
        windows: [],
        unavailable: {
          reason: 'probeFailed',
          message: 'Timed out while reading Claude limits.',
        },
      });
    }, CLAUDE_PROBE_TIMEOUT_MS);
    timer.unref();

    rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed.startsWith('{')) return;
      try {
        const msg = JSON.parse(trimmed) as {
          type?: string;
          response?: {
            subtype?: string;
            request_id?: string;
            response?: Record<string, unknown>;
          };
        };
        if (msg.type !== 'control_response') return;
        const reqId = msg.response?.request_id;
        if (reqId === 'init-1') {
          if (msg.response?.subtype !== 'success') {
            finish({
              provider: 'claude',
              displayName: 'Claude',
              checkedAt,
              installed: true,
              windows: [],
              unavailable: {
                reason: 'unauthenticated',
                message: 'Sign in to Claude Code to see limits.',
              },
            });
            return;
          }
          const account = msg.response.response?.account as
            | { email?: unknown; subscriptionType?: unknown }
            | undefined;
          if (typeof account?.email === 'string' && account.email.trim()) {
            email = account.email.trim();
          }
          plan = formatPlanLabel(account?.subscriptionType);
          child.stdin?.write(
            `${JSON.stringify({
              type: 'control_request',
              request_id: 'usage-1',
              request: { subtype: 'get_usage', skip_behaviors: true },
            })}\n`
          );
          return;
        }
        if (reqId === 'usage-1') {
          if (msg.response?.subtype !== 'success') {
            finish({
              provider: 'claude',
              displayName: 'Claude',
              checkedAt,
              installed: true,
              email,
              plan,
              windows: [],
              unavailable: {
                reason: 'probeFailed',
                message: 'Could not read Claude limits.',
              },
            });
            return;
          }
          finish(
            parseClaudeUsageResponse(msg.response.response as ClaudeUsageResponsePayload, {
              checkedAt,
              email,
              plan,
            })
          );
        }
      } catch {
        // ignore non-JSON output
      }
    });

    child.on('error', () => {
      finish({
        provider: 'claude',
        displayName: 'Claude',
        checkedAt,
        installed: true,
        windows: [],
        unavailable: {
          reason: 'probeFailed',
          message: 'Could not start Claude CLI to read limits.',
        },
      });
    });

    child.on('close', () => {
      finish({
        provider: 'claude',
        displayName: 'Claude',
        checkedAt,
        installed: true,
        email,
        plan,
        windows: [],
        unavailable: {
          reason: 'probeFailed',
          message: 'Claude exited before reporting limits.',
        },
      });
    });

    child.stdin?.write(
      `${JSON.stringify({
        type: 'control_request',
        request_id: 'init-1',
        request: { subtype: 'initialize' },
      })}\n`
    );
  });
}

async function probeAntigravityLimits(env: ProcessEnvMap): Promise<ProviderUsageLimits> {
  const checkedAt = new Date().toISOString();
  const binaryPath = resolveExecutableOnPath('agy', env);
  if (!binaryPath) {
    return {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt,
      installed: false,
      windows: [],
      unavailable: { reason: 'notInstalled' },
    };
  }

  const result = await runCommand(binaryPath, ['usage', '--json'], {
    env,
    timeoutMs: ANTIGRAVITY_PROBE_TIMEOUT_MS,
    maxBytes: 256 * 1024,
  });

  if (result.timedOut) {
    return {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt,
      installed: true,
      windows: [],
      unavailable: {
        reason: 'probeFailed',
        message: 'Timed out while reading Antigravity limits.',
      },
    };
  }

  if (result.exitCode !== 0) {
    if (/please sign in/i.test(result.stderr)) {
      return {
        provider: 'antigravity',
        displayName: 'Antigravity',
        checkedAt,
        installed: true,
        windows: [],
        unavailable: {
          reason: 'unauthenticated',
          message: 'Sign in with Google to see Antigravity limits.',
        },
      };
    }
    if (/unexpected argument "usage"/i.test(result.stderr)) {
      return {
        provider: 'antigravity',
        displayName: 'Antigravity',
        checkedAt,
        installed: true,
        windows: [],
        unavailable: {
          reason: 'unsupported',
          message: 'Update Antigravity CLI to see subscription limits.',
        },
      };
    }
    return {
      provider: 'antigravity',
      displayName: 'Antigravity',
      checkedAt,
      installed: true,
      windows: [],
      unavailable: {
        reason: 'probeFailed',
        message: 'Could not read Antigravity limits.',
      },
    };
  }

  return parseAntigravityUsageOutput(result.stdout, { checkedAt });
}

async function probeCodexLimits(env: ProcessEnvMap): Promise<ProviderUsageLimits> {
  const checkedAt = new Date().toISOString();
  const binaryPath = resolveExecutableOnPath('codex', env);
  if (!binaryPath) {
    return {
      provider: 'codex',
      displayName: 'Codex',
      checkedAt,
      installed: false,
      windows: [],
      unavailable: { reason: 'notInstalled' },
    };
  }

  return new Promise((resolve) => {
    const isUnix = process.platform !== 'win32';
    const child = spawn(binaryPath, ['app-server'], {
      env,
      cwd: os.homedir(),
      stdio: ['pipe', 'pipe', 'pipe'],
      detached: isUnix,
    });

    let settled = false;
    const rl = readline.createInterface({ input: child.stdout! });

    const finish = (result: ProviderUsageLimits) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      rl.close();
      killProcessGroup(child);
      resolve(result);
    };

    const timer = setTimeout(() => {
      finish({
        provider: 'codex',
        displayName: 'Codex',
        checkedAt,
        installed: true,
        windows: [],
        unavailable: {
          reason: 'probeFailed',
          message: 'Timed out while reading Codex limits.',
        },
      });
    }, CODEX_PROBE_TIMEOUT_MS);
    timer.unref();

    rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed.startsWith('{')) return;
      try {
        const msg = JSON.parse(trimmed) as {
          id?: number;
          result?: Record<string, unknown>;
          error?: { message?: string };
        };
        if (msg.id === 1) {
          if (msg.error) {
            finish({
              provider: 'codex',
              displayName: 'Codex',
              checkedAt,
              installed: true,
              windows: [],
              unavailable: {
                reason: 'probeFailed',
                message: 'Could not initialize Codex to read limits.',
              },
            });
            return;
          }
          child.stdin?.write(
            `${JSON.stringify({
              jsonrpc: '2.0',
              id: 2,
              method: 'account/rateLimits/read',
              params: null,
            })}\n`
          );
          return;
        }
        if (msg.id === 2) {
          if (msg.error) {
            finish({
              provider: 'codex',
              displayName: 'Codex',
              checkedAt,
              installed: true,
              windows: [],
              unavailable: {
                reason: /auth|sign|login/i.test(msg.error.message ?? '')
                  ? 'unauthenticated'
                  : 'probeFailed',
                message: msg.error.message || 'Could not read Codex limits.',
              },
            });
            return;
          }
          finish(
            parseCodexRateLimitsResult(
              msg.result as {
                rateLimits?: CodexRateLimitSnapshotPayload | null;
                rateLimitsByLimitId?: Record<string, CodexRateLimitSnapshotPayload> | null;
              },
              { checkedAt }
            )
          );
        }
      } catch {
        // ignore non-JSON lines
      }
    });

    child.on('error', () => {
      finish({
        provider: 'codex',
        displayName: 'Codex',
        checkedAt,
        installed: true,
        windows: [],
        unavailable: {
          reason: 'probeFailed',
          message: 'Could not start Codex CLI to read limits.',
        },
      });
    });

    child.on('close', () => {
      finish({
        provider: 'codex',
        displayName: 'Codex',
        checkedAt,
        installed: true,
        windows: [],
        unavailable: {
          reason: 'probeFailed',
          message: 'Codex exited before reporting limits.',
        },
      });
    });

    child.stdin?.write(
      `${JSON.stringify({
        jsonrpc: '2.0',
        id: 1,
        method: 'initialize',
        params: { clientInfo: { name: 'patbeam', version: '1.0.0' } },
      })}\n`
    );
  });
}

let cachedSnapshot: { snapshot: UsageLimitsSnapshot; fetchedAt: number } | null = null;
let inFlightPromise: Promise<UsageLimitsSnapshot> | null = null;

export async function probeAllUsageLimits(options?: {
  fresh?: boolean;
}): Promise<UsageLimitsSnapshot> {
  const fresh = options?.fresh === true;
  if (!fresh && cachedSnapshot && Date.now() - cachedSnapshot.fetchedAt < LIMITS_CACHE_TTL_MS) {
    return cachedSnapshot.snapshot;
  }
  if (inFlightPromise) {
    return inFlightPromise;
  }

  const env = getCliProcessEnvironment();
  inFlightPromise = Promise.all([
    probeClaudeLimits(env),
    probeAntigravityLimits(env),
    probeCodexLimits(env),
  ])
    .then((providers) => {
      const snapshot: UsageLimitsSnapshot = {
        checkedAt: new Date().toISOString(),
        providers,
      };
      cachedSnapshot = { snapshot, fetchedAt: Date.now() };
      return snapshot;
    })
    .finally(() => {
      inFlightPromise = null;
    });

  return inFlightPromise;
}
