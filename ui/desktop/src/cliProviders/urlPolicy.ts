import path from 'node:path';
import type { CliInstallSource, ManagedCliProviderId } from './types';

const MAX_SIGN_IN_URL_LENGTH = 16_384;
const SEMVER_PATTERN = /(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?/;

const SIGN_IN_HOST_PATTERNS: Record<ManagedCliProviderId, RegExp> = {
  'claude-acp': /(?:^|\.)(?:claude\.ai|claude\.com|anthropic\.com)$/i,
  'antigravity-acp': /(?:^|\.)(?:accounts\.google\.com|google\.com)$/i,
  'vibe-acp': /(?:^|\.)mistral\.ai$/i,
};

export function validateSignInUrl(
  providerId: ManagedCliProviderId,
  rawUrl: string
): string | null {
  const trimmed = rawUrl.trim();
  if (!trimmed || trimmed.length > MAX_SIGN_IN_URL_LENGTH || /\s/.test(trimmed)) {
    return null;
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (parsed.protocol !== 'https:' || parsed.username !== '' || parsed.password !== '') {
    return null;
  }
  const allowlist = SIGN_IN_HOST_PATTERNS[providerId];
  if (!allowlist.test(parsed.hostname)) {
    return null;
  }
  return trimmed;
}

export function extractSemver(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const match = SEMVER_PATTERN.exec(raw);
  if (!match) return null;
  return match[4] ? `${match[1]}.${match[2]}.${match[3]}-${match[4]}` : `${match[1]}.${match[2]}.${match[3]}`;
}

interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  prerelease: string | null;
}

function parseSemver(version: string): ParsedSemver | null {
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/.exec(version.trim());
  if (!match) return null;
  return {
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
    prerelease: match[4] ?? null,
  };
}

export function compareSemver(a: string, b: string): number {
  const left = parseSemver(a);
  const right = parseSemver(b);
  if (!left || !right) return 0;
  if (left.major !== right.major) return left.major - right.major;
  if (left.minor !== right.minor) return left.minor - right.minor;
  if (left.patch !== right.patch) return left.patch - right.patch;
  if (left.prerelease === right.prerelease) return 0;
  if (left.prerelease === null) return 1;
  if (right.prerelease === null) return -1;
  return left.prerelease.localeCompare(right.prerelease);
}

export function isNewerVersion(current: string | null, latest: string | null): boolean {
  if (!current || !latest) return false;
  return compareSemver(latest, current) > 0;
}

export function normalizeCommandPath(commandPath: string): string {
  return commandPath.replace(/\\/g, '/').toLowerCase();
}

export function detectClaudeInstallSource(realBinaryPath: string | null): CliInstallSource {
  if (!realBinaryPath) return 'unknown';
  const normalized = normalizeCommandPath(realBinaryPath);
  if (
    normalized.endsWith('/.local/bin/claude.exe') ||
    normalized.includes('/.local/share/claude/') ||
    normalized.includes('/claude/versions/')
  ) {
    return 'native';
  }
  if (
    normalized.includes('/node_modules/') ||
    normalized.includes('/homebrew/') ||
    normalized.includes('/cellar/') ||
    normalized.includes('/mise/')
  ) {
    return 'package_manager';
  }
  return 'unknown';
}

export function detectAntigravityInstallSource(realBinaryPath: string | null): CliInstallSource {
  if (!realBinaryPath) return 'unknown';
  const normalized = normalizeCommandPath(realBinaryPath);
  if (
    normalized.includes('/.local/bin/agy') ||
    normalized.includes('/antigravity') ||
    normalized.includes('/agy/bin/')
  ) {
    return 'native';
  }
  return 'package_manager';
}

export function detectVibeInstallSource(realBinaryPath: string | null): CliInstallSource {
  if (!realBinaryPath) return 'unknown';
  const normalized = normalizeCommandPath(realBinaryPath);
  if (
    normalized.includes('/.local/bin/') ||
    normalized.includes('/uv/tools/mistral-vibe') ||
    normalized.includes('/.local/share/uv/')
  ) {
    return 'native';
  }
  return 'package_manager';
}

export interface ParsedClaudeAuthStatus {
  loggedIn: boolean;
  accountLabel: string | null;
}

export function parseClaudeAuthStatusJson(stdout: string): ParsedClaudeAuthStatus | null {
  try {
    const data = JSON.parse(stdout) as Record<string, unknown>;
    if (typeof data.loggedIn !== 'boolean') return null;
    const email = typeof data.email === 'string' && data.email.trim() ? data.email.trim() : null;
    const plan =
      typeof data.subscriptionType === 'string' && data.subscriptionType.trim()
        ? data.subscriptionType.trim()
        : null;
    const accountLabel =
      email && plan ? `${email} (${plan})` : (email ?? (plan ? `Claude ${plan}` : null));
    return { loggedIn: data.loggedIn, accountLabel };
  } catch {
    return null;
  }
}

export function antigravityManifestTarget(
  platform: NodeJS.Platform,
  arch: string
): string | null {
  if (!['darwin', 'linux', 'win32'].includes(platform) || !['x64', 'arm64'].includes(arch)) {
    return null;
  }
  const os = platform === 'win32' ? 'windows' : platform;
  const cpu = arch === 'x64' ? 'amd64' : 'arm64';
  return `${os}_${cpu}`;
}

export function parsePypiSimpleLatestVersion(payload: unknown): string | null {
  if (!payload || typeof payload !== 'object') return null;
  const record = payload as {
    versions?: unknown;
    files?: unknown;
  };
  const files = Array.isArray(record.files) ? record.files : [];
  const nonYanked = new Set<string>();
  for (const file of files) {
    if (!file || typeof file !== 'object') continue;
    const entry = file as { filename?: unknown; yanked?: unknown };
    if (entry.yanked === true || typeof entry.filename !== 'string') continue;
    const match = /^[^-]+-(\d+\.\d+\.\d+)(?:[-.]|$)/.exec(entry.filename);
    if (match) nonYanked.add(match[1]);
  }
  const rawVersions = Array.isArray(record.versions) ? record.versions : [];
  const candidates: string[] = [];
  for (const item of rawVersions) {
    if (typeof item !== 'string') continue;
    const parsed = parseSemver(item);
    if (!parsed || parsed.prerelease !== null) continue;
    if (nonYanked.size === 0 || nonYanked.has(item.trim())) {
      candidates.push(item.trim());
    }
  }
  candidates.sort((a, b) => compareSemver(b, a));
  return candidates[0] ?? null;
}

export function buildCliSearchDirs(
  platform: NodeJS.Platform,
  homeDir: string,
  env: NodeJS.ProcessEnv,
  extraDirs: string[] = []
): string[] {
  const dirs: string[] = [...extraDirs];
  if (platform === 'win32') {
    const profile = env.USERPROFILE || homeDir;
    const localAppData = env.LOCALAPPDATA || path.win32.join(profile, 'AppData', 'Local');
    const appData = env.APPDATA || path.win32.join(profile, 'AppData', 'Roaming');
    dirs.push(
      path.win32.join(profile, '.local', 'bin'),
      path.win32.join(localAppData, 'agy', 'bin'),
      path.win32.join(appData, 'npm')
    );
  } else {
    dirs.push(
      path.posix.join(homeDir, '.local', 'bin'),
      path.posix.join(homeDir, '.npm-global', 'bin'),
      '/opt/homebrew/bin',
      '/usr/local/bin'
    );
  }
  return [...new Set(dirs.filter((d) => d.trim().length > 0))];
}

export function buildCliEnvironment(
  baseEnv: NodeJS.ProcessEnv,
  platform: NodeJS.Platform,
  homeDir: string,
  extraDirs: string[] = []
): NodeJS.ProcessEnv {
  const delimiter = platform === 'win32' ? ';' : ':';
  const pathKey =
    platform === 'win32'
      ? (Object.keys(baseEnv).find((key) => key.toLowerCase() === 'path') ?? 'Path')
      : 'PATH';
  const existing = (baseEnv[pathKey] ?? '').split(delimiter).filter(Boolean);
  const additions = buildCliSearchDirs(platform, homeDir, baseEnv, extraDirs);
  const merged = [...new Set([...additions, ...existing])];
  return {
    ...baseEnv,
    [pathKey]: merged.join(delimiter),
  };
}
