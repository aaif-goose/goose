import { spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import type { CliAuthMethod, CliAuthStatus, CliInstallSource, ManagedCliProviderId } from './types';
import {
  antigravityManifestTarget,
  buildCliEnvironment,
  buildCliSearchDirs,
  detectAntigravityInstallSource,
  detectClaudeInstallSource,
  detectVibeInstallSource,
  extractSemver,
  parseClaudeAuthStatusJson,
  parsePypiSimpleLatestVersion,
  validateSignInUrl,
} from './urlPolicy';

const CLAUDE_RELEASES_BASE = 'https://downloads.claude.ai/claude-code-releases';
const ANTIGRAVITY_MANIFEST_BASE =
  'https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests';
const VIBE_PYPI_SIMPLE_URL = 'https://pypi.org/simple/mistral-vibe/';
const VERSION_TIMEOUT_MS = 20_000;
const STATUS_TIMEOUT_MS = 20_000;
const LATEST_VERSION_TIMEOUT_MS = 5_000;
const MAX_CODE_LENGTH = 4_096;

export interface SpawnSpec {
  command: string;
  args: string[];
}

export interface CommandResult {
  exitCode: number | null;
  stdout: string;
  stderr: string;
  timedOut: boolean;
}

export interface AuthProbeResult {
  status: CliAuthStatus;
  accountLabel: string | null;
}

export interface ActiveLoginHandle {
  submitCode?: (code: string) => Promise<void>;
  cancel: () => void;
  done: Promise<void>;
}

export interface LoginCallbacks {
  onUrl: (url: string, acceptsCode: boolean) => void;
  onVerifying: () => void;
}

export interface CliProviderDriver {
  readonly id: ManagedCliProviderId;
  readonly displayName: string;
  readonly binaryName: string;
  readonly adapterBinaryName: string;
  readonly docsUrl: string;
  readonly authMethods: CliAuthMethod[];
  readonly canLogout: boolean;
  installCommandDisplay: (platform: NodeJS.Platform) => string;
  installSpawnSpec: (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) => SpawnSpec;
  detectInstallSource: (realBinaryPath: string | null) => CliInstallSource;
  manualUpdateHint: (platform: NodeJS.Platform, source: CliInstallSource) => string | null;
  updateSpawnSpec: (
    platform: NodeJS.Platform,
    binaryPath: string,
    source: CliInstallSource,
    env: NodeJS.ProcessEnv
  ) => SpawnSpec | null;
  probeAuth: (binaryPath: string, env: NodeJS.ProcessEnv) => Promise<AuthProbeResult>;
  startLogin: (
    binaryPath: string,
    env: NodeJS.ProcessEnv,
    methodId: string | undefined,
    callbacks: LoginCallbacks
  ) => Promise<ActiveLoginHandle>;
  logout: (binaryPath: string, env: NodeJS.ProcessEnv) => Promise<void>;
  fetchLatestVersion: (env: NodeJS.ProcessEnv) => Promise<string | null>;
}

export function killProcessGroup(child: ChildProcess): void {
  if (child.exitCode !== null || child.killed) return;
  if (process.platform !== 'win32' && child.pid) {
    try {
      process.kill(-child.pid, 'SIGTERM');
      setTimeout(() => {
        if (child.exitCode === null && child.pid) {
          try {
            process.kill(-child.pid, 'SIGKILL');
          } catch {
            // already exited
          }
        }
      }, 2500).unref();
      return;
    } catch {
      // fall through to direct kill
    }
  }
  try {
    child.kill('SIGTERM');
  } catch {
    // ignore
  }
}

export function resolveExecutableOnPath(
  binaryName: string,
  env: NodeJS.ProcessEnv,
  platform: NodeJS.Platform = process.platform,
  extraDirs: string[] = []
): string | null {
  const delimiter = platform === 'win32' ? ';' : ':';
  const pathKey =
    platform === 'win32'
      ? (Object.keys(env).find((key) => key.toLowerCase() === 'path') ?? 'Path')
      : 'PATH';
  const pathDirs = (env[pathKey] ?? '').split(delimiter).filter(Boolean);
  const searchDirs = [
    ...new Set([...buildCliSearchDirs(platform, os.homedir(), env, extraDirs), ...pathDirs]),
  ];
  const extensions =
    platform === 'win32'
      ? (env.PATHEXT ?? '.EXE;.CMD;.BAT;.COM').split(';').filter(Boolean)
      : [''];

  for (const dir of searchDirs) {
    for (const ext of extensions) {
      const candidate =
        platform === 'win32' && ext && !binaryName.toLowerCase().endsWith(ext.toLowerCase())
          ? path.join(dir, `${binaryName}${ext}`)
          : path.join(dir, binaryName);
      try {
        const stat = fs.statSync(candidate);
        if (!stat.isFile()) continue;
        if (platform !== 'win32') {
          fs.accessSync(candidate, fs.constants.X_OK);
        }
        return candidate;
      } catch {
        // continue searching
      }
    }
  }
  return null;
}

export function safeRealpath(filePath: string | null): string | null {
  if (!filePath) return null;
  try {
    return fs.realpathSync(filePath);
  } catch {
    return filePath;
  }
}

export function runCommand(
  command: string,
  args: string[],
  options: {
    env: NodeJS.ProcessEnv;
    cwd?: string;
    timeoutMs: number;
    maxBytes?: number;
  }
): Promise<CommandResult> {
  return new Promise((resolve) => {
    const maxBytes = options.maxBytes ?? 64 * 1024;
    let stdout = '';
    let stderr = '';
    let timedOut = false;
    let settled = false;

    const finish = (exitCode: number | null) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve({ exitCode, stdout, stderr, timedOut });
    };

    const child = spawn(command, args, {
      env: options.env,
      cwd: options.cwd ?? os.homedir(),
      stdio: ['ignore', 'pipe', 'pipe'],
      detached: process.platform !== 'win32',
    });

    const timer = setTimeout(() => {
      timedOut = true;
      killProcessGroup(child);
      finish(null);
    }, options.timeoutMs);
    timer.unref();

    child.stdout?.on('data', (chunk: Buffer) => {
      if (stdout.length < maxBytes) {
        stdout += chunk.toString('utf8').slice(0, maxBytes - stdout.length);
      }
    });
    child.stderr?.on('data', (chunk: Buffer) => {
      if (stderr.length < maxBytes) {
        stderr += chunk.toString('utf8').slice(0, maxBytes - stderr.length);
      }
    });
    child.on('error', () => finish(null));
    child.on('close', (code) => finish(code));
  });
}

function quoteSh(value: string): string {
  return `'${value.replace(/'/g, `'"'"'`)}'`;
}

function createBrowserCaptureLogin(
  providerId: ManagedCliProviderId,
  binaryPath: string,
  args: string[],
  env: NodeJS.ProcessEnv,
  callbacks: LoginCallbacks
): Promise<ActiveLoginHandle> {
  return new Promise((resolve) => {
    const isUnix = process.platform !== 'win32';
    const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), `patbeam-${providerId}-login-`));
    const urlFile = path.join(tempDir, 'url');
    const partialFile = path.join(tempDir, 'url.partial');
    const childEnv: NodeJS.ProcessEnv = { ...env };
    let watcher: fs.FSWatcher | null = null;
    let pollTimer: NodeJS.Timeout | null = null;
    let urlEmitted = false;
    let codeSubmitted = false;

    const cleanupTemp = () => {
      if (watcher) {
        try {
          watcher.close();
        } catch {
          // ignore
        }
        watcher = null;
      }
      if (pollTimer) {
        clearInterval(pollTimer);
        pollTimer = null;
      }
      try {
        fs.rmSync(tempDir, { recursive: true, force: true });
      } catch {
        // ignore
      }
    };

    const emitUrl = (candidate: string, acceptsCode: boolean) => {
      if (urlEmitted) return;
      const valid = validateSignInUrl(providerId, candidate);
      if (!valid) return;
      urlEmitted = true;
      callbacks.onUrl(valid, acceptsCode);
    };

    if (isUnix) {
      const helperPath = path.join(tempDir, 'browser');
      const script = `#!/bin/sh\nprintf '%s\\n' "$1" > ${quoteSh(partialFile)} && mv ${quoteSh(partialFile)} ${quoteSh(urlFile)}\n`;
      fs.writeFileSync(helperPath, script, { mode: 0o700 });
      childEnv.BROWSER = helperPath;

      const checkCapturedFile = () => {
        if (urlEmitted) return;
        try {
          const text = fs.readFileSync(urlFile, 'utf8');
          emitUrl(text, false);
        } catch {
          // not written yet
        }
      };

      try {
        watcher = fs.watch(tempDir, checkCapturedFile);
      } catch {
        // polling fallback below
      }
      pollTimer = setInterval(checkCapturedFile, 150);
      pollTimer.unref();
    } else {
      childEnv.BROWSER = 'true';
    }

    const child = spawn(binaryPath, args, {
      env: childEnv,
      cwd: tempDir,
      stdio: ['pipe', 'pipe', 'pipe'],
      detached: isUnix,
    });

    const scanOutput = (chunk: Buffer) => {
      if (urlEmitted) return;
      const text = chunk.toString('utf8');
      for (const token of text.split(/\s+/)) {
        if (token.startsWith('https://')) {
          emitUrl(token, !isUnix);
          if (urlEmitted) return;
        }
      }
    };

    child.stdout?.on('data', scanOutput);
    child.stderr?.on('data', scanOutput);

    let cancelled = false;
    const done = new Promise<void>((resolveDone, rejectDone) => {
      const timeout = setTimeout(() => {
        killProcessGroup(child);
        cleanupTemp();
        rejectDone(new Error('Sign-in timed out. Start sign-in again.'));
      }, 5 * 60_000);
      timeout.unref();

      child.on('error', (err) => {
        clearTimeout(timeout);
        cleanupTemp();
        rejectDone(err);
      });

      child.on('close', (code) => {
        clearTimeout(timeout);
        cleanupTemp();
        if (cancelled) {
          resolveDone();
          return;
        }
        if (code !== 0) {
          rejectDone(new Error('Sign-in did not complete. Start sign-in again.'));
          return;
        }
        callbacks.onVerifying();
        resolveDone();
      });
    });

    const handle: ActiveLoginHandle = {
      submitCode: isUnix
        ? undefined
        : async (rawCode: string) => {
            const code = rawCode.trim();
            if (codeSubmitted) {
              throw new Error('A code was already submitted. Start sign-in again to retry.');
            }
            if (!code || code.length > MAX_CODE_LENGTH || /\s/.test(code)) {
              throw new Error('Paste the sign-in code shown in your browser, then try again.');
            }
            codeSubmitted = true;
            child.stdin?.write(`${code}\n`);
            callbacks.onVerifying();
          },
      cancel: () => {
        cancelled = true;
        killProcessGroup(child);
        cleanupTemp();
      },
      done,
    };

    resolve(handle);
  });
}

function readClaudeUpdateChannel(): 'latest' | 'stable' {
  const settingsPath = path.join(os.homedir(), '.claude', 'settings.json');
  try {
    const raw = fs.readFileSync(settingsPath, 'utf8');
    const parsed = JSON.parse(raw) as { autoUpdatesChannel?: unknown };
    if (parsed.autoUpdatesChannel === 'stable') return 'stable';
  } catch {
    // default to latest
  }
  return 'latest';
}

function hasVibeEnvKey(env: NodeJS.ProcessEnv): boolean {
  if (typeof env.MISTRAL_API_KEY === 'string' && env.MISTRAL_API_KEY.trim().length > 0) {
    return true;
  }
  const vibeHome = env.VIBE_HOME?.trim() || path.join(os.homedir(), '.vibe');
  const envFile = path.join(vibeHome, '.env');
  try {
    const contents = fs.readFileSync(envFile, 'utf8');
    return /^MISTRAL_API_KEY\s*=\s*\S+/m.test(contents);
  } catch {
    return false;
  }
}

function removeVibeEnvKey(env: NodeJS.ProcessEnv): boolean {
  const vibeHome = env.VIBE_HOME?.trim() || path.join(os.homedir(), '.vibe');
  const envFile = path.join(vibeHome, '.env');
  try {
    const contents = fs.readFileSync(envFile, 'utf8');
    const filtered = contents
      .split(/\r?\n/)
      .filter((line) => !/^MISTRAL_API_KEY\s*=/.test(line))
      .join('\n');
    fs.writeFileSync(envFile, filtered, { mode: 0o600 });
    return true;
  } catch {
    return false;
  }
}

interface JsonRpcResponse {
  id?: number;
  result?: Record<string, unknown>;
  error?: { message?: string };
}

function startVibeDelegatedLogin(
  vibeAcpBinary: string,
  env: NodeJS.ProcessEnv,
  callbacks: LoginCallbacks
): Promise<ActiveLoginHandle> {
  return new Promise((resolve) => {
    const isUnix = process.platform !== 'win32';
    const child = spawn(vibeAcpBinary, [], {
      env,
      cwd: os.homedir(),
      stdio: ['pipe', 'pipe', 'pipe'],
      detached: isUnix,
    });

    let nextId = 1;
    let cancelled = false;
    const pending = new Map<
      number,
      { resolve: (value: Record<string, unknown>) => void; reject: (error: Error) => void }
    >();

    const rl = readline.createInterface({ input: child.stdout! });
    rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed.startsWith('{')) return;
      try {
        const msg = JSON.parse(trimmed) as JsonRpcResponse;
        if (typeof msg.id === 'number' && pending.has(msg.id)) {
          const entry = pending.get(msg.id)!;
          pending.delete(msg.id);
          if (msg.error) {
            entry.reject(new Error(msg.error.message || 'Mistral Vibe authentication failed.'));
          } else {
            entry.resolve(msg.result ?? {});
          }
        }
      } catch {
        // ignore non-JSON lines
      }
    });

    const rpcRequest = (
      method: string,
      params: Record<string, unknown>,
      timeoutMs = 180_000
    ): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = nextId++;
        const timer = setTimeout(() => {
          pending.delete(id);
          rej(new Error('Mistral Vibe sign-in timed out.'));
        }, timeoutMs);
        timer.unref();
        pending.set(id, {
          resolve: (val) => {
            clearTimeout(timer);
            res(val);
          },
          reject: (err) => {
            clearTimeout(timer);
            rej(err);
          },
        });
        const payload = JSON.stringify({ jsonrpc: '2.0', id, method, params });
        child.stdin?.write(`${payload}\n`);
      });

    const stopChild = () => {
      rl.close();
      killProcessGroup(child);
    };

    const done = (async () => {
      try {
        await rpcRequest(
          'initialize',
          {
            protocolVersion: 1,
            clientCapabilities: {
              _meta: { 'browser-auth-delegated': true },
            },
            clientInfo: { name: 'patbeam', version: '1.0.0' },
          },
          30_000
        );

        const startResult = await rpcRequest(
          'authenticate',
          {
            methodId: 'browser-auth-delegated',
            _meta: { action: 'start' },
          },
          30_000
        );

        const meta =
          (startResult._meta as Record<string, unknown> | undefined) ??
          (startResult.field_meta as Record<string, unknown> | undefined) ??
          {};
        const delegated = (meta['browser-auth-delegated'] as Record<string, unknown> | undefined) ?? {};
        const signInUrl = typeof delegated.signInUrl === 'string' ? delegated.signInUrl : null;
        const attemptId = typeof delegated.attemptId === 'string' ? delegated.attemptId : null;

        if (!signInUrl || !attemptId) {
          throw new Error(
            'Mistral Vibe did not offer browser sign-in. Run `vibe-acp --setup` to configure your API key.'
          );
        }

        const validUrl = validateSignInUrl('vibe-acp', signInUrl);
        if (!validUrl) {
          throw new Error('Mistral Vibe returned an untrusted sign-in URL.');
        }

        callbacks.onUrl(validUrl, false);

        await rpcRequest(
          'authenticate',
          {
            methodId: 'browser-auth-delegated',
            _meta: { action: 'complete', attemptId },
          },
          5 * 60_000
        );

        callbacks.onVerifying();
      } catch (err) {
        if (!cancelled) throw err;
      } finally {
        stopChild();
      }
    })();

    resolve({
      cancel: () => {
        cancelled = true;
        for (const entry of pending.values()) {
          entry.reject(new Error('Cancelled'));
        }
        pending.clear();
        stopChild();
      },
      done,
    });
  });
}

export async function fetchTextWithTimeout(
  url: string,
  headers: Record<string, string> = {}
): Promise<string | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), LATEST_VERSION_TIMEOUT_MS);
  timer.unref();
  try {
    const response = await fetch(url, { headers, signal: controller.signal });
    if (!response.ok) return null;
    return await response.text();
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

export const CLI_PROVIDER_DRIVERS: Record<ManagedCliProviderId, CliProviderDriver> = {
  'claude-acp': {
    id: 'claude-acp',
    displayName: 'Claude Code',
    binaryName: 'claude',
    adapterBinaryName: 'claude-agent-acp',
    docsUrl: 'https://docs.anthropic.com/en/docs/claude-code',
    authMethods: [
      {
        id: 'claudeai',
        name: 'Claude subscription',
        description: 'Use a Claude Pro, Max, Team, or Enterprise plan.',
      },
      {
        id: 'console',
        name: 'Anthropic Console',
        description: 'Use API usage billing from an Anthropic Console account.',
      },
      {
        id: 'sso',
        name: 'Single sign-on',
        description: 'Use your organization SSO.',
      },
    ],
    canLogout: true,
    installCommandDisplay: (platform) =>
      platform === 'win32'
        ? 'irm https://claude.ai/install.ps1 | iex'
        : 'curl -fsSL https://claude.ai/install.sh | bash',
    installSpawnSpec: (platform, env) => {
      if (platform === 'win32') {
        return {
          command: 'powershell.exe',
          args: [
            '-NoProfile',
            '-NonInteractive',
            '-ExecutionPolicy',
            'Bypass',
            '-Command',
            'irm https://claude.ai/install.ps1 | iex',
          ],
        };
      }
      const needsAdapter = !resolveExecutableOnPath('claude-agent-acp', env, platform);
      const hasNpm = Boolean(resolveExecutableOnPath('npm', env, platform));
      const baseInstall = 'curl -fsSL https://claude.ai/install.sh | bash';
      const script =
        needsAdapter && hasNpm
          ? `${baseInstall} && npm install -g @agentclientprotocol/claude-agent-acp`
          : baseInstall;
      return { command: '/bin/sh', args: ['-c', script] };
    },
    detectInstallSource: detectClaudeInstallSource,
    manualUpdateHint: (_platform, source) =>
      source === 'package_manager'
        ? 'Update via your package manager (e.g. brew upgrade claude-code or npm update -g @anthropic-ai/claude-code).'
        : null,
    updateSpawnSpec: (_platform, binaryPath, source) =>
      source === 'native' ? { command: binaryPath, args: ['update'] } : null,
    probeAuth: async (binaryPath, env) => {
      const result = await runCommand(binaryPath, ['auth', 'status', '--json'], {
        env,
        timeoutMs: STATUS_TIMEOUT_MS,
      });
      if (result.timedOut || result.exitCode === null) {
        return { status: 'unknown', accountLabel: null };
      }
      const parsed = parseClaudeAuthStatusJson(result.stdout);
      if (parsed) {
        return {
          status: parsed.loggedIn ? 'authenticated' : 'unauthenticated',
          accountLabel: parsed.loggedIn ? parsed.accountLabel : null,
        };
      }
      return {
        status: result.exitCode === 0 ? 'authenticated' : 'unauthenticated',
        accountLabel: null,
      };
    },
    startLogin: (binaryPath, env, methodId, callbacks) => {
      const safeMethod = ['claudeai', 'console', 'sso'].includes(methodId ?? '')
        ? methodId!
        : 'claudeai';
      return createBrowserCaptureLogin(
        'claude-acp',
        binaryPath,
        ['auth', 'login', `--${safeMethod}`],
        env,
        callbacks
      );
    },
    logout: async (binaryPath, env) => {
      const result = await runCommand(binaryPath, ['auth', 'logout'], {
        env,
        timeoutMs: STATUS_TIMEOUT_MS,
      });
      if (result.exitCode !== 0) {
        throw new Error('Could not sign out of Claude Code.');
      }
    },
    fetchLatestVersion: async () => {
      const channel = readClaudeUpdateChannel();
      const text = await fetchTextWithTimeout(`${CLAUDE_RELEASES_BASE}/${channel}`);
      return extractSemver(text);
    },
  },

  'antigravity-acp': {
    id: 'antigravity-acp',
    displayName: 'Antigravity CLI',
    binaryName: 'agy',
    adapterBinaryName: 'agy',
    docsUrl: 'https://antigravity.google/docs/cli',
    authMethods: [
      {
        id: 'google',
        name: 'Google account',
        description: 'Sign in with your Google account for Antigravity.',
      },
    ],
    canLogout: true,
    installCommandDisplay: (platform) =>
      platform === 'win32'
        ? 'irm https://antigravity.google/cli/install.ps1 | iex'
        : 'curl -fsSL https://antigravity.google/cli/install.sh | bash',
    installSpawnSpec: (platform) =>
      platform === 'win32'
        ? {
            command: 'powershell.exe',
            args: [
              '-NoProfile',
              '-NonInteractive',
              '-ExecutionPolicy',
              'Bypass',
              '-Command',
              'irm https://antigravity.google/cli/install.ps1 | iex',
            ],
          }
        : {
            command: '/bin/sh',
            args: ['-c', 'curl -fsSL https://antigravity.google/cli/install.sh | bash'],
          },
    detectInstallSource: detectAntigravityInstallSource,
    manualUpdateHint: () => null,
    updateSpawnSpec: (_platform, binaryPath) => ({ command: binaryPath, args: ['update'] }),
    probeAuth: async (binaryPath, env) => {
      const result = await runCommand(binaryPath, ['login', '--status'], {
        env,
        timeoutMs: STATUS_TIMEOUT_MS,
      });
      if (result.timedOut || result.exitCode === null) {
        return { status: 'unknown', accountLabel: null };
      }
      const label =
        result.exitCode === 0
          ? result.stdout
              .split(/\r?\n/)
              .map((l) => l.trim())
              .find((l) => l.includes('@')) ?? null
          : null;
      return {
        status: result.exitCode === 0 ? 'authenticated' : 'unauthenticated',
        accountLabel: label,
      };
    },
    startLogin: (binaryPath, env, _methodId, callbacks) => {
      const args = process.platform === 'win32' ? ['login', '--no-browser'] : ['login'];
      return createBrowserCaptureLogin('antigravity-acp', binaryPath, args, env, callbacks);
    },
    logout: async (binaryPath, env) => {
      const result = await runCommand(binaryPath, ['logout'], {
        env,
        timeoutMs: STATUS_TIMEOUT_MS,
      });
      if (result.exitCode !== 0) {
        throw new Error('Could not sign out of Antigravity CLI.');
      }
    },
    fetchLatestVersion: async () => {
      const target = antigravityManifestTarget(process.platform, process.arch);
      if (!target) return null;
      const text = await fetchTextWithTimeout(`${ANTIGRAVITY_MANIFEST_BASE}/${target}`);
      if (!text) return null;
      try {
        const parsed = JSON.parse(text) as { version?: unknown };
        return typeof parsed.version === 'string' ? extractSemver(parsed.version) : null;
      } catch {
        return extractSemver(text);
      }
    },
  },

  'vibe-acp': {
    id: 'vibe-acp',
    displayName: 'Mistral Vibe CLI',
    binaryName: 'vibe',
    adapterBinaryName: 'vibe-acp',
    docsUrl: 'https://github.com/mistralai/mistral-vibe',
    authMethods: [
      {
        id: 'mistral',
        name: 'Mistral AI Studio',
        description: 'Sign in through your Mistral AI Studio account.',
      },
    ],
    canLogout: true,
    installCommandDisplay: (platform) =>
      platform === 'win32'
        ? 'irm https://astral.sh/uv/install.ps1 | iex; uv tool install mistral-vibe'
        : 'curl -LsSf https://mistral.ai/vibe/install.sh | bash',
    installSpawnSpec: (platform) =>
      platform === 'win32'
        ? {
            command: 'powershell.exe',
            args: [
              '-NoProfile',
              '-NonInteractive',
              '-ExecutionPolicy',
              'Bypass',
              '-Command',
              'if (-not (Get-Command uv -ErrorAction SilentlyContinue)) { irm https://astral.sh/uv/install.ps1 | iex }; uv tool install mistral-vibe',
            ],
          }
        : {
            command: '/bin/sh',
            args: ['-c', 'curl -LsSf https://mistral.ai/vibe/install.sh | bash'],
          },
    detectInstallSource: detectVibeInstallSource,
    manualUpdateHint: (_platform, source) =>
      source === 'package_manager'
        ? 'Update via your Python package manager (e.g. pip install -U mistral-vibe).'
        : null,
    updateSpawnSpec: (platform, _binaryPath, source, env) => {
      if (source !== 'native') return null;
      const uv = resolveExecutableOnPath('uv', env, platform);
      if (uv) {
        return { command: uv, args: ['tool', 'upgrade', 'mistral-vibe'] };
      }
      if (platform !== 'win32') {
        return {
          command: '/bin/sh',
          args: ['-c', 'curl -LsSf https://mistral.ai/vibe/install.sh | bash'],
        };
      }
      return null;
    },
    probeAuth: async (_binaryPath, env) => {
      if (hasVibeEnvKey(env)) {
        return { status: 'authenticated', accountLabel: null };
      }
      return { status: 'unauthenticated', accountLabel: null };
    },
    startLogin: (_binaryPath, env, _methodId, callbacks) => {
      const adapterPath = resolveExecutableOnPath('vibe-acp', env);
      if (!adapterPath) {
        return Promise.reject(new Error('vibe-acp is not installed. Install Mistral Vibe first.'));
      }
      return startVibeDelegatedLogin(adapterPath, env, callbacks);
    },
    logout: async (_binaryPath, env) => {
      removeVibeEnvKey(env);
    },
    fetchLatestVersion: async () => {
      const text = await fetchTextWithTimeout(VIBE_PYPI_SIMPLE_URL, {
        Accept: 'application/vnd.pypi.simple.v1+json',
      });
      if (!text) return null;
      try {
        return parsePypiSimpleLatestVersion(JSON.parse(text));
      } catch {
        return null;
      }
    },
  },
};

export async function probeBinaryVersion(
  binaryPath: string,
  env: NodeJS.ProcessEnv
): Promise<string | null> {
  const result = await runCommand(binaryPath, ['--version'], {
    env,
    timeoutMs: VERSION_TIMEOUT_MS,
  });
  if (result.timedOut || result.exitCode !== 0) return null;
  return extractSemver(`${result.stdout}\n${result.stderr}`);
}

export function getCliProcessEnvironment(extraDirs: string[] = []): NodeJS.ProcessEnv {
  return buildCliEnvironment(process.env, process.platform, os.homedir(), extraDirs);
}
