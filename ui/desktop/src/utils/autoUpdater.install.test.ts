import * as fs from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => {
  const handlers = new Map<string, (event: unknown) => Promise<unknown>>();
  const notifications: FakeNotification[] = [];

  class FakeNotification {
    private readonly listeners = new Map<string, () => void>();

    constructor(readonly options: { title: string; body: string }) {}

    on(event: string, listener: () => void) {
      this.listeners.set(event, listener);
      return this;
    }

    show() {
      notifications.push(this);
    }

    close() {}

    emit(event: string) {
      this.listeners.get(event)?.();
    }
  }

  return {
    handlers,
    notifications,
    FakeNotification,
    availableVersion: '2.0.0',
    downloadUpdate: vi.fn(),
    installUpdate: vi.fn(),
    quit: vi.fn(),
    send: vi.fn(),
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
  BrowserWindow: { getAllWindows: () => [{ webContents: { send: mocks.send } }] },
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
      latestVersion: mocks.availableVersion,
      downloadUrl: `https://example.invalid/${mocks.availableVersion}/Goose.zip`,
    }),
    downloadUpdate: mocks.downloadUpdate,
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
let firstArchive = '';

beforeEach(async () => {
  vi.resetModules();
  mocks.handlers.clear();
  mocks.notifications.length = 0;
  mocks.availableVersion = '2.0.0';
  mocks.downloadUpdate.mockReset();
  mocks.installUpdate.mockReset();
  mocks.quit.mockReset();
  mocks.send.mockReset();
  workspace = await fs.mkdtemp(path.join(await fs.realpath(os.tmpdir()), 'goose-autoupdater-'));
  firstArchive = path.join(workspace, 'Goose-2.0.0.zip');
  await fs.writeFile(firstArchive, 'zip');
  mocks.downloadUpdate.mockResolvedValue({ success: true, downloadPath: firstArchive });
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
  it('shares a permission failure between Restart now and Settings and keeps Goose open', async () => {
    const { registerUpdateIpcHandlers } = await import('./autoUpdater');
    registerUpdateIpcHandlers();
    await handler('check-for-updates')({});
    const [restartNotification] = mocks.notifications;
    expect(restartNotification).toBeDefined();

    let finishInstall!: (result: {
      success: boolean;
      needsPermission: boolean;
      error: string;
    }) => void;
    mocks.installUpdate.mockReturnValueOnce(
      new Promise((resolve) => {
        finishInstall = resolve;
      })
    );

    restartNotification.emit('click');
    const settingsInstall = handler('install-update')({});
    finishInstall({
      success: false,
      needsPermission: true,
      error: 'The install folder is not writable',
    });

    await expect(settingsInstall).resolves.toEqual({
      success: false,
      error: 'The install folder is not writable',
    });
    expect(mocks.installUpdate).toHaveBeenCalledTimes(1);
    expect(mocks.notifications.slice(1).map(({ options }) => options.title)).toEqual([
      'Update needs permission',
    ]);
    expect(mocks.quit).not.toHaveBeenCalled();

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
    const [restartNotification] = mocks.notifications;
    expect(restartNotification).toBeDefined();

    mocks.availableVersion = '3.0.0';
    await handler('check-for-updates')({});
    mocks.installUpdate.mockResolvedValueOnce({ success: true, needsPermission: false });
    restartNotification.emit('click');

    await vi.waitFor(() => expect(mocks.quit).toHaveBeenCalledTimes(1));
    expect(mocks.installUpdate).toHaveBeenCalledWith(firstArchive);
  });

  it('does not replace a newer download when an older manual download finishes late', async () => {
    const { registerUpdateIpcHandlers, setAutoDownloadDisabled } = await import('./autoUpdater');
    setAutoDownloadDisabled(true);
    registerUpdateIpcHandlers();
    await handler('check-for-updates')({});
    let finishFirst!: (result: { success: boolean; downloadPath: string }) => void;
    mocks.downloadUpdate.mockReturnValueOnce(
      new Promise((resolve) => {
        finishFirst = resolve;
      })
    );
    const firstDownload = handler('download-update')({});
    expect(mocks.downloadUpdate).toHaveBeenCalledWith(
      'https://example.invalid/2.0.0/Goose.zip',
      '2.0.0',
      expect.any(Function)
    );

    mocks.availableVersion = '3.0.0';
    await handler('check-for-updates')({});
    const nextArchive = path.join(workspace, 'Goose-3.0.0.zip');
    await fs.writeFile(nextArchive, 'zip');
    mocks.downloadUpdate.mockResolvedValueOnce({ success: true, downloadPath: nextArchive });
    await expect(handler('download-update')({})).resolves.toEqual({ success: true, error: null });
    finishFirst({ success: true, downloadPath: firstArchive });
    await firstDownload;

    expect(mocks.notifications.map(({ options }) => options.body)).toEqual([
      expect.stringContaining('Version 3.0.0'),
    ]);
    expect(
      mocks.send.mock.calls.filter(([, update]) => update.event === 'update-downloaded')
    ).toEqual([['updater-event', { event: 'update-downloaded', data: { version: '3.0.0' } }]]);

    mocks.installUpdate.mockResolvedValueOnce({ success: true, needsPermission: false });
    await expect(handler('install-update')({})).resolves.toEqual({ success: true, error: null });
    expect(mocks.installUpdate).toHaveBeenCalledWith(nextArchive);
    await vi.waitFor(() => expect(mocks.quit).toHaveBeenCalledTimes(1));
  });
});
