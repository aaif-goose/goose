import * as fs from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

type InstallResult = { success: boolean; needsPermission: boolean; error?: string };

const mocks = vi.hoisted(() => {
  const handlers = new Map<string, (event: unknown) => Promise<unknown>>();
  const notifications: Array<{ title: string; closed: boolean; emit: (event: string) => void }> =
    [];

  class FakeNotification {
    readonly title: string;
    closed = false;
    private readonly listeners = new Map<string, () => void>();

    constructor(options: { title: string }) {
      this.title = options.title;
      notifications.push(this);
    }

    on(event: string, listener: () => void) {
      this.listeners.set(event, listener);
      return this;
    }

    show() {}

    close() {
      this.closed = true;
    }

    emit(event: string) {
      this.listeners.get(event)?.();
    }
  }

  return {
    handlers,
    notifications,
    FakeNotification,
    downloadPath: { value: '' },
    installUpdate: vi.fn(),
    quit: vi.fn(),
  };
});

vi.mock('electron', () => ({
  app: {
    getVersion: () => '1.0.0',
    getPath: () => '/Applications/Goose.app/Contents/MacOS/Goose',
    quit: mocks.quit,
    isPackaged: false,
  },
  ipcMain: {
    handle: (channel: string, handler: (event: unknown) => Promise<unknown>) =>
      mocks.handlers.set(channel, handler),
  },
  BrowserWindow: { getAllWindows: () => [] },
  Notification: mocks.FakeNotification,
  nativeImage: {},
  Tray: class {},
  Menu: {},
}));

vi.mock('electron-updater', () => ({
  autoUpdater: {
    currentVersion: { version: '1.0.0' },
    getFeedURL: () => 'https://example.invalid/feed',
    checkForUpdates: async () => {
      throw new Error('HttpError: 404');
    },
  },
}));

vi.mock('./githubUpdater', () => ({
  isInstallerManaged: () => false,
  takeInstallFailure: async () => null,
  githubUpdater: {
    checkForUpdates: async () => ({
      updateAvailable: true,
      latestVersion: '2.0.0',
      downloadUrl: 'https://example.invalid/Goose.zip',
      releaseUrl: 'https://example.invalid/releases/2.0.0',
    }),
    downloadUpdate: async () => ({ success: true, downloadPath: mocks.downloadPath.value }),
    installUpdate: mocks.installUpdate,
  },
}));

vi.mock('./analytics', () => ({
  trackUpdateCheckStarted: vi.fn(),
  trackUpdateCheckCompleted: vi.fn(),
  trackUpdateDownloadStarted: vi.fn(),
  trackUpdateDownloadProgress: vi.fn(),
  trackUpdateDownloadCompleted: vi.fn(),
  trackUpdateInstallInitiated: vi.fn(),
}));

vi.mock('./logger', () => ({
  default: { info: vi.fn(), warn: vi.fn(), error: vi.fn() },
}));

vi.mock('./recentDirs', () => ({ loadRecentDirs: () => [] }));

let workspace = '';

// The updater keeps its state in module variables, so each test loads a fresh copy.
beforeEach(async () => {
  vi.resetModules();
  mocks.notifications.length = 0;
  mocks.installUpdate.mockReset();
  mocks.quit.mockReset();
  workspace = await fs.mkdtemp(path.join(await fs.realpath(os.tmpdir()), 'goose-autoupdater-'));
  mocks.downloadPath.value = path.join(workspace, 'Goose-2.0.0.zip');
  await fs.writeFile(mocks.downloadPath.value, 'zip');
});

afterEach(async () => {
  await fs.rm(workspace, { recursive: true, force: true });
});

function handler(channel: string) {
  const registered = mocks.handlers.get(channel);
  if (!registered) {
    throw new Error(`No IPC handler registered for ${channel}`);
  }
  return registered;
}

describe('GitHub fallback install', () => {
  it('gives every caller the outcome of the install already under way', async () => {
    const { registerUpdateIpcHandlers } = await import('./autoUpdater');
    registerUpdateIpcHandlers();
    await handler('check-for-updates')({});
    const restartNotification = mocks.notifications.find(({ title }) => title === 'Update Ready');
    expect(restartNotification).toBeDefined();

    let finishInstall!: (result: InstallResult) => void;
    mocks.installUpdate.mockReturnValueOnce(
      new Promise<InstallResult>((resolve) => {
        finishInstall = resolve;
      })
    );

    restartNotification!.emit('click');
    const settingsInstall = handler('install-update')({});
    finishInstall({
      success: false,
      needsPermission: false,
      error: 'Update payload is missing its executable',
    });

    await expect(settingsInstall).resolves.toEqual({
      success: false,
      error: 'Update payload is missing its executable',
    });
    expect(mocks.installUpdate).toHaveBeenCalledTimes(1);
    await vi.waitFor(() =>
      expect(mocks.notifications.map(({ title }) => title)).toContain('Update failed')
    );

    mocks.installUpdate.mockResolvedValueOnce({ success: true, needsPermission: false });
    await expect(handler('install-update')({})).resolves.toEqual({ success: true, error: null });
    expect(mocks.installUpdate).toHaveBeenCalledTimes(2);
    await vi.waitFor(() => expect(mocks.quit).toHaveBeenCalledTimes(1));
  });

  it('installs the archive a Restart notification announced after a later check', async () => {
    const { registerUpdateIpcHandlers, setAutoDownloadDisabled } = await import('./autoUpdater');
    setAutoDownloadDisabled(true);
    registerUpdateIpcHandlers();
    await handler('check-for-updates')({});
    await expect(handler('download-update')({})).resolves.toEqual({ success: true, error: null });
    const restartNotification = mocks.notifications.find(({ title }) => title === 'Update Ready');
    expect(restartNotification).toBeDefined();

    await handler('check-for-updates')({});
    mocks.installUpdate.mockResolvedValueOnce({ success: true, needsPermission: false });
    restartNotification!.emit('click');

    await vi.waitFor(() => expect(mocks.quit).toHaveBeenCalledTimes(1));
    expect(mocks.installUpdate).toHaveBeenCalledWith(mocks.downloadPath.value);
    expect(mocks.notifications.map(({ title }) => title)).not.toContain('Update failed');
  });

  it('closes an older Restart notification when a newer download is ready', async () => {
    const { registerUpdateIpcHandlers, setAutoDownloadDisabled } = await import('./autoUpdater');
    setAutoDownloadDisabled(true);
    registerUpdateIpcHandlers();
    await handler('check-for-updates')({});
    await handler('download-update')({});
    await handler('download-update')({});

    const [older, newer] = mocks.notifications.filter(({ title }) => title === 'Update Ready');
    expect(older.closed).toBe(true);
    expect(newer.closed).toBe(false);
  });
});
