import { spawn, type ChildProcess } from 'node:child_process';
import os from 'node:os';
import {
  MANAGED_CLI_PROVIDER_IDS,
  type CliProviderSnapshot,
  type ManagedCliProviderId,
} from './types';
import {
  CLI_PROVIDER_DRIVERS,
  getCliProcessEnvironment,
  killProcessGroup,
  probeBinaryVersion,
  resolveExecutableOnPath,
  safeRealpath,
  type ActiveLoginHandle,
} from './drivers';
import { isNewerVersion } from './urlPolicy';

const UPDATE_CACHE_TTL_MS = 60 * 60 * 1000;
const INSTALL_TIMEOUT_MS = 15 * 60 * 1000;
const UPDATE_TIMEOUT_MS = 10 * 60 * 1000;

interface CachedLatestVersion {
  version: string | null;
  checkedAt: number;
}

export class CliProviderManager {
  private readonly snapshots = new Map<ManagedCliProviderId, CliProviderSnapshot>();
  private readonly latestCache = new Map<ManagedCliProviderId, CachedLatestVersion>();
  private readonly activeInstalls = new Map<ManagedCliProviderId, ChildProcess>();
  private readonly activeLogins = new Map<ManagedCliProviderId, ActiveLoginHandle>();
  private readonly activeUpdates = new Map<ManagedCliProviderId, ChildProcess>();
  private readonly listeners = new Set<(snapshot: CliProviderSnapshot) => void>();
  private readonly onOpenExternal: (url: string) => Promise<void>;
  private readonly extraBinDirs: string[];

  constructor(options: {
    onOpenExternal: (url: string) => Promise<void>;
    extraBinDirs?: string[];
  }) {
    this.onOpenExternal = options.onOpenExternal;
    this.extraBinDirs = options.extraBinDirs ?? [];
    for (const id of MANAGED_CLI_PROVIDER_IDS) {
      this.snapshots.set(id, this.createInitialSnapshot(id));
    }
  }

  subscribe(listener: (snapshot: CliProviderSnapshot) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private emit(snapshot: CliProviderSnapshot): void {
    this.snapshots.set(snapshot.providerId, snapshot);
    for (const listener of this.listeners) {
      try {
        listener(snapshot);
      } catch {
        // isolate subscriber errors
      }
    }
  }

  private patch(
    id: ManagedCliProviderId,
    updater: (prev: CliProviderSnapshot) => CliProviderSnapshot
  ): CliProviderSnapshot {
    const prev = this.snapshots.get(id) ?? this.createInitialSnapshot(id);
    const next = updater(prev);
    this.emit(next);
    return next;
  }

  private createInitialSnapshot(id: ManagedCliProviderId): CliProviderSnapshot {
    const driver = CLI_PROVIDER_DRIVERS[id];
    return {
      providerId: id,
      displayName: driver.displayName,
      installed: false,
      adapterInstalled: false,
      binaryPath: null,
      installSource: 'unknown',
      currentVersion: null,
      latestVersion: null,
      updateAvailable: false,
      canOneClickUpdate: false,
      manualUpdateHint: null,
      docsUrl: driver.docsUrl,
      installCommand: driver.installCommandDisplay(process.platform),
      authStatus: 'unknown',
      accountLabel: null,
      authMethods: driver.authMethods,
      canLogout: driver.canLogout,
      install: { phase: 'idle', message: null },
      auth: { phase: 'idle', authorizationUrl: null, acceptsCode: false, message: null },
      update: { phase: 'idle', message: null },
    };
  }

  async probe(
    id: ManagedCliProviderId,
    options?: { checkUpdates?: boolean }
  ): Promise<CliProviderSnapshot> {
    const driver = CLI_PROVIDER_DRIVERS[id];
    const env = getCliProcessEnvironment(this.extraBinDirs);
    const binaryPath = resolveExecutableOnPath(
      driver.binaryName,
      env,
      process.platform,
      this.extraBinDirs
    );
    const adapterPath =
      driver.adapterBinaryName === driver.binaryName
        ? binaryPath
        : resolveExecutableOnPath(
            driver.adapterBinaryName,
            env,
            process.platform,
            this.extraBinDirs
          );
    const realBinaryPath = safeRealpath(binaryPath);
    const installSource = driver.detectInstallSource(realBinaryPath);
    const currentVersion = binaryPath ? await probeBinaryVersion(binaryPath, env) : null;
    const authResult = binaryPath
      ? await driver.probeAuth(binaryPath, env)
      : { status: 'unauthenticated' as const, accountLabel: null };

    let latestVersion = this.latestCache.get(id)?.version ?? null;
    if (options?.checkUpdates && binaryPath) {
      latestVersion = await this.lookupLatestVersion(id, env, false);
    }

    const updateSpec = binaryPath
      ? driver.updateSpawnSpec(process.platform, binaryPath, installSource, env)
      : null;
    const updateAvailable = isNewerVersion(currentVersion, latestVersion);

    return this.patch(id, (prev) => ({
      ...prev,
      installed: Boolean(binaryPath),
      adapterInstalled: Boolean(adapterPath),
      binaryPath,
      installSource,
      currentVersion,
      latestVersion,
      updateAvailable,
      canOneClickUpdate: Boolean(updateSpec),
      manualUpdateHint: driver.manualUpdateHint(process.platform, installSource),
      authStatus: authResult.status,
      accountLabel: authResult.accountLabel,
      auth:
        authResult.status === 'authenticated' && prev.auth.phase === 'waiting'
          ? { phase: 'succeeded', authorizationUrl: null, acceptsCode: false, message: null }
          : prev.auth,
    }));
  }

  async probeAll(options?: { checkUpdates?: boolean }): Promise<CliProviderSnapshot[]> {
    return Promise.all(MANAGED_CLI_PROVIDER_IDS.map((id) => this.probe(id, options)));
  }

  private async lookupLatestVersion(
    id: ManagedCliProviderId,
    env: NodeJS.ProcessEnv,
    force: boolean
  ): Promise<string | null> {
    const cached = this.latestCache.get(id);
    if (!force && cached && Date.now() - cached.checkedAt < UPDATE_CACHE_TTL_MS) {
      return cached.version;
    }
    const version = await CLI_PROVIDER_DRIVERS[id].fetchLatestVersion(env);
    this.latestCache.set(id, { version, checkedAt: Date.now() });
    return version;
  }

  async checkUpdate(
    id: ManagedCliProviderId,
    options?: { force?: boolean }
  ): Promise<CliProviderSnapshot> {
    this.patch(id, (prev) => ({
      ...prev,
      update: { phase: 'checking', message: 'Checking for updates…' },
    }));
    const env = getCliProcessEnvironment(this.extraBinDirs);
    const latest = await this.lookupLatestVersion(id, env, options?.force ?? true);
    const probed = await this.probe(id);
    const updateAvailable = isNewerVersion(probed.currentVersion, latest);
    return this.patch(id, (prev) => ({
      ...prev,
      latestVersion: latest,
      updateAvailable,
      update: {
        phase: 'idle',
        message: updateAvailable
          ? `Update available (v${latest}).`
          : latest
            ? 'Up to date.'
            : 'Could not check latest version.',
      },
    }));
  }

  async install(id: ManagedCliProviderId): Promise<CliProviderSnapshot> {
    if (this.activeInstalls.has(id)) {
      return this.snapshots.get(id) ?? this.createInitialSnapshot(id);
    }

    const driver = CLI_PROVIDER_DRIVERS[id];
    const env = getCliProcessEnvironment(this.extraBinDirs);
    const spec = driver.installSpawnSpec(process.platform, env);

    this.patch(id, (prev) => ({
      ...prev,
      install: { phase: 'downloading', message: `Installing ${driver.displayName}…` },
    }));

    const child = spawn(spec.command, spec.args, {
      env,
      cwd: os.homedir(),
      stdio: ['ignore', 'ignore', 'ignore'],
      detached: process.platform !== 'win32',
    });
    this.activeInstalls.set(id, child);

    let timedOut = false;
    const exitCode = await new Promise<number | null>((resolve) => {
      const timer = setTimeout(() => {
        timedOut = true;
        killProcessGroup(child);
        resolve(null);
      }, INSTALL_TIMEOUT_MS);
      timer.unref();

      child.on('error', () => {
        clearTimeout(timer);
        resolve(null);
      });
      child.on('close', (code) => {
        clearTimeout(timer);
        resolve(code);
      });
    });

    const wasCancelled = !this.activeInstalls.has(id);
    this.activeInstalls.delete(id);

    if (wasCancelled) {
      return this.patch(id, (prev) => ({
        ...prev,
        install: { phase: 'cancelled', message: 'Installation cancelled.' },
      }));
    }

    if (timedOut) {
      return this.patch(id, (prev) => ({
        ...prev,
        install: { phase: 'failed', message: `${driver.displayName} installation timed out.` },
      }));
    }

    this.patch(id, (prev) => ({
      ...prev,
      install: { phase: 'verifying', message: `Verifying ${driver.displayName}…` },
    }));

    const probed = await this.probe(id);
    if (exitCode !== 0 || !probed.installed) {
      return this.patch(id, (prev) => ({
        ...prev,
        install: {
          phase: 'failed',
          message: `Could not install ${driver.displayName}. You can install it manually using the command below.`,
        },
      }));
    }

    return this.patch(id, (prev) => ({
      ...prev,
      install: { phase: 'succeeded', message: null },
    }));
  }

  async cancelInstall(id: ManagedCliProviderId): Promise<CliProviderSnapshot> {
    const child = this.activeInstalls.get(id);
    if (child) {
      this.activeInstalls.delete(id);
      killProcessGroup(child);
    }
    return this.patch(id, (prev) => ({
      ...prev,
      install: { phase: 'cancelled', message: 'Installation cancelled.' },
    }));
  }

  async startLogin(id: ManagedCliProviderId, methodId?: string): Promise<CliProviderSnapshot> {
    const existing = this.activeLogins.get(id);
    if (existing) {
      existing.cancel();
      this.activeLogins.delete(id);
    }

    const driver = CLI_PROVIDER_DRIVERS[id];
    const env = getCliProcessEnvironment(this.extraBinDirs);
    const binaryPath = resolveExecutableOnPath(
      driver.binaryName,
      env,
      process.platform,
      this.extraBinDirs
    );
    if (!binaryPath) {
      return this.patch(id, (prev) => ({
        ...prev,
        auth: {
          phase: 'failed',
          authorizationUrl: null,
          acceptsCode: false,
          message: `Install ${driver.displayName} before signing in.`,
        },
      }));
    }

    this.patch(id, (prev) => ({
      ...prev,
      auth: {
        phase: 'starting',
        authorizationUrl: null,
        acceptsCode: false,
        message: 'Starting sign-in…',
      },
    }));

    let handle: ActiveLoginHandle;
    try {
      handle = await driver.startLogin(binaryPath, env, methodId, {
        onUrl: (url, acceptsCode) => {
          this.patch(id, (prev) => ({
            ...prev,
            auth: {
              phase: 'waiting',
              authorizationUrl: url,
              acceptsCode,
              message: acceptsCode
                ? 'Finish signing in in your browser, then paste the code below.'
                : 'Finish signing in in your browser.',
            },
          }));
          void this.onOpenExternal(url).catch(() => {
            // user can still click Open browser or Copy link in UI
          });
        },
        onVerifying: () => {
          this.patch(id, (prev) => ({
            ...prev,
            auth: {
              ...prev.auth,
              phase: 'verifying',
              message: 'Checking your account…',
            },
          }));
        },
      });
    } catch (error) {
      const message = error instanceof Error ? error.message : 'Could not start sign-in.';
      return this.patch(id, (prev) => ({
        ...prev,
        auth: { phase: 'failed', authorizationUrl: null, acceptsCode: false, message },
      }));
    }

    this.activeLogins.set(id, handle);

    void handle.done
      .then(async () => {
        if (this.activeLogins.get(id) !== handle) return;
        this.activeLogins.delete(id);
        const probed = await this.probe(id);
        if (probed.authStatus === 'authenticated') {
          this.patch(id, (prev) => ({
            ...prev,
            auth: { phase: 'succeeded', authorizationUrl: null, acceptsCode: false, message: null },
          }));
        } else {
          this.patch(id, (prev) => ({
            ...prev,
            auth: {
              phase: 'failed',
              authorizationUrl: null,
              acceptsCode: false,
              message: `${driver.displayName} did not report a signed-in account. Try signing in again.`,
            },
          }));
        }
      })
      .catch(async (error) => {
        if (this.activeLogins.get(id) !== handle) return;
        this.activeLogins.delete(id);
        await this.probe(id);
        const message = error instanceof Error ? error.message : 'Sign-in failed.';
        this.patch(id, (prev) => ({
          ...prev,
          auth: { phase: 'failed', authorizationUrl: null, acceptsCode: false, message },
        }));
      });

    return this.snapshots.get(id) ?? this.createInitialSnapshot(id);
  }

  async submitLoginCode(id: ManagedCliProviderId, code: string): Promise<CliProviderSnapshot> {
    const handle = this.activeLogins.get(id);
    if (!handle?.submitCode) {
      return this.patch(id, (prev) => ({
        ...prev,
        auth: {
          ...prev.auth,
          phase: 'failed',
          message: 'No active code sign-in flow. Start sign-in again.',
        },
      }));
    }
    try {
      await handle.submitCode(code);
      return this.snapshots.get(id) ?? this.createInitialSnapshot(id);
    } catch (error) {
      const message = error instanceof Error ? error.message : 'Invalid sign-in code.';
      return this.patch(id, (prev) => ({
        ...prev,
        auth: { ...prev.auth, message },
      }));
    }
  }

  async cancelLogin(id: ManagedCliProviderId): Promise<CliProviderSnapshot> {
    const handle = this.activeLogins.get(id);
    if (handle) {
      this.activeLogins.delete(id);
      handle.cancel();
    }
    await this.probe(id);
    return this.patch(id, (prev) => ({
      ...prev,
      auth: { phase: 'cancelled', authorizationUrl: null, acceptsCode: false, message: null },
    }));
  }

  async logout(id: ManagedCliProviderId): Promise<CliProviderSnapshot> {
    const driver = CLI_PROVIDER_DRIVERS[id];
    const env = getCliProcessEnvironment(this.extraBinDirs);
    const binaryPath = resolveExecutableOnPath(
      driver.binaryName,
      env,
      process.platform,
      this.extraBinDirs
    );
    if (binaryPath) {
      await driver.logout(binaryPath, env);
    }
    const probed = await this.probe(id);
    return this.patch(id, () => ({
      ...probed,
      auth: { phase: 'idle', authorizationUrl: null, acceptsCode: false, message: null },
    }));
  }

  async runUpdate(id: ManagedCliProviderId): Promise<CliProviderSnapshot> {
    if (this.activeUpdates.has(id)) {
      return this.snapshots.get(id) ?? this.createInitialSnapshot(id);
    }
    const driver = CLI_PROVIDER_DRIVERS[id];
    const env = getCliProcessEnvironment(this.extraBinDirs);
    const binaryPath = resolveExecutableOnPath(
      driver.binaryName,
      env,
      process.platform,
      this.extraBinDirs
    );
    const installSource = driver.detectInstallSource(safeRealpath(binaryPath));
    const spec = binaryPath
      ? driver.updateSpawnSpec(process.platform, binaryPath, installSource, env)
      : null;

    if (!spec) {
      return this.patch(id, (prev) => ({
        ...prev,
        update: {
          phase: 'failed',
          message:
            driver.manualUpdateHint(process.platform, installSource) ??
            `One-click update is not available for this ${driver.displayName} installation.`,
        },
      }));
    }

    this.patch(id, (prev) => ({
      ...prev,
      update: { phase: 'updating', message: `Updating ${driver.displayName}…` },
    }));

    const child = spawn(spec.command, spec.args, {
      env,
      cwd: os.homedir(),
      stdio: ['ignore', 'ignore', 'ignore'],
      detached: process.platform !== 'win32',
    });
    this.activeUpdates.set(id, child);

    const exitCode = await new Promise<number | null>((resolve) => {
      const timer = setTimeout(() => {
        killProcessGroup(child);
        resolve(null);
      }, UPDATE_TIMEOUT_MS);
      timer.unref();
      child.on('error', () => {
        clearTimeout(timer);
        resolve(null);
      });
      child.on('close', (code) => {
        clearTimeout(timer);
        resolve(code);
      });
    });

    this.activeUpdates.delete(id);
    this.latestCache.delete(id);
    const probed = await this.probe(id, { checkUpdates: true });

    if (exitCode !== 0) {
      return this.patch(id, () => ({
        ...probed,
        update: {
          phase: 'failed',
          message: `Could not update ${driver.displayName}. Try again or update manually.`,
        },
      }));
    }

    return this.patch(id, () => ({
      ...probed,
      update: {
        phase: 'succeeded',
        message: probed.currentVersion
          ? `Updated to v${probed.currentVersion}.`
          : 'Update finished.',
      },
    }));
  }

  dispose(): void {
    for (const child of this.activeInstalls.values()) killProcessGroup(child);
    this.activeInstalls.clear();
    for (const handle of this.activeLogins.values()) handle.cancel();
    this.activeLogins.clear();
    for (const child of this.activeUpdates.values()) killProcessGroup(child);
    this.activeUpdates.clear();
  }
}
