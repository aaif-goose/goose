import { beforeEach, describe, expect, it, vi } from 'vitest';

const build = vi.hoisted(() => ({ updatesEnabled: true }));

vi.mock('../updates', () => ({
  get UPDATES_ENABLED() {
    return build.updatesEnabled;
  },
}));

vi.mock('electron', () => ({
  ipcMain: { handle: vi.fn(), emit: vi.fn() },
  app: {
    getVersion: () => '1.0.0',
    getPath: () => '/tmp',
    getAppPath: () => '/tmp',
    isPackaged: true,
  },
}));

vi.mock('electron-updater', () => ({
  autoUpdater: {
    setFeedURL: vi.fn(),
    getFeedURL: vi.fn(),
    checkForUpdates: vi.fn(() => new Promise(() => {})),
    on: vi.fn(),
  },
}));

vi.mock('./logger', () => ({
  default: { info: vi.fn(), warn: vi.fn(), error: vi.fn() },
}));

vi.mock('./githubUpdater', () => ({
  githubUpdater: { checkForUpdates: vi.fn() },
  isInstallerManaged: () => false,
}));

async function loadUpdater() {
  vi.resetModules();
  const { ipcMain } = await import('electron');
  const { autoUpdater } = await import('electron-updater');
  const updater = await import('./autoUpdater');
  return { ipcMain, autoUpdater, ...updater };
}

describe('updates disabled at build time', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    build.updatesEnabled = false;
  });

  it('registers no update handlers, so the app cannot check or download by hand', async () => {
    const { ipcMain, registerUpdateIpcHandlers } = await loadUpdater();

    registerUpdateIpcHandlers();

    expect(ipcMain.handle).not.toHaveBeenCalled();
  });

  it('never checks for updates in the background', async () => {
    const { autoUpdater, setupAutoUpdater } = await loadUpdater();

    setupAutoUpdater();
    vi.runAllTimers();

    expect(autoUpdater.setFeedURL).not.toHaveBeenCalled();
    expect(autoUpdater.checkForUpdates).not.toHaveBeenCalled();
  });
});

describe('default build', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    build.updatesEnabled = true;
  });

  it('registers the manual check and download handlers', async () => {
    const { ipcMain, registerUpdateIpcHandlers } = await loadUpdater();

    registerUpdateIpcHandlers();

    expect(ipcMain.handle).toHaveBeenCalledWith('check-for-updates', expect.any(Function));
    expect(ipcMain.handle).toHaveBeenCalledWith('download-update', expect.any(Function));
  });

  it('checks for updates in the background', async () => {
    const { autoUpdater, setupAutoUpdater } = await loadUpdater();

    setupAutoUpdater();
    vi.runOnlyPendingTimers();

    expect(autoUpdater.checkForUpdates).toHaveBeenCalled();
  });
});
