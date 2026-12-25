import { app, BrowserWindow, ipcMain, shell } from 'electron';
import { CliProviderManager } from './manager';
import { isManagedCliProvider, type ManagedCliProviderId } from './types';

function assertProviderId(value: unknown): ManagedCliProviderId {
  if (typeof value !== 'string' || !isManagedCliProvider(value)) {
    throw new Error(`Unsupported managed CLI provider: ${String(value)}`);
  }
  return value;
}

let registered = false;

export function registerCliProviderIpcHandlers(): void {
  if (registered) return;
  registered = true;

  const manager = new CliProviderManager({
    onOpenExternal: async (url) => {
      await shell.openExternal(url);
    },
  });

  manager.subscribe((snapshot) => {
    for (const win of BrowserWindow.getAllWindows()) {
      if (!win.isDestroyed() && !win.webContents.isDestroyed()) {
        win.webContents.send('cli-providers:state', snapshot);
      }
    }
  });

  app.on('before-quit', () => {
    manager.dispose();
  });

  ipcMain.handle(
    'cli-providers:probe',
    async (_event, providerId: unknown, options?: { checkUpdates?: boolean }) =>
      manager.probe(assertProviderId(providerId), options)
  );

  ipcMain.handle(
    'cli-providers:probe-all',
    async (_event, options?: { checkUpdates?: boolean }) => manager.probeAll(options)
  );

  ipcMain.handle('cli-providers:install', async (_event, providerId: unknown) =>
    manager.install(assertProviderId(providerId))
  );

  ipcMain.handle('cli-providers:cancel-install', async (_event, providerId: unknown) =>
    manager.cancelInstall(assertProviderId(providerId))
  );

  ipcMain.handle(
    'cli-providers:start-login',
    async (_event, providerId: unknown, methodId?: unknown) =>
      manager.startLogin(
        assertProviderId(providerId),
        typeof methodId === 'string' && methodId.trim() ? methodId.trim() : undefined
      )
  );

  ipcMain.handle(
    'cli-providers:submit-login-code',
    async (_event, providerId: unknown, code: unknown) => {
      if (typeof code !== 'string') {
        throw new Error('Sign-in code must be a string.');
      }
      return manager.submitLoginCode(assertProviderId(providerId), code);
    }
  );

  ipcMain.handle('cli-providers:cancel-login', async (_event, providerId: unknown) =>
    manager.cancelLogin(assertProviderId(providerId))
  );

  ipcMain.handle('cli-providers:logout', async (_event, providerId: unknown) =>
    manager.logout(assertProviderId(providerId))
  );

  ipcMain.handle(
    'cli-providers:check-update',
    async (_event, providerId: unknown, options?: { force?: boolean }) =>
      manager.checkUpdate(assertProviderId(providerId), options)
  );

  ipcMain.handle('cli-providers:run-update', async (_event, providerId: unknown) =>
    manager.runUpdate(assertProviderId(providerId))
  );
}
