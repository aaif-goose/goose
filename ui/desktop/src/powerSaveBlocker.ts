import type { BrowserWindow } from 'electron';

/**
 * Tracks which windows want the computer kept awake, and whether they currently
 * hold a power save blocker.
 *
 * `wanted` and `held` are tracked separately because a window can want a
 * blocker while the "Prevent Sleep" setting is off. Keeping that intent lets a
 * blocker be created as soon as the setting is enabled, mid-run included.
 */

export interface PowerSaveBlockerApi {
  start(type: 'prevent-app-suspension'): number;
  stop(id: number): void;
}

export interface PowerSaveBlockerManagerOptions {
  api: PowerSaveBlockerApi;
  isEnabled: () => boolean;
  logError?: (message: string, error: unknown) => void;
}

export interface PowerSaveBlockerManager {
  request(windowId: number): boolean;
  release(windowId: number, reason: string): boolean;
  releaseAll(reason: string): void;
  setEnabled(enabled: boolean): void;
  isHeld(windowId: number): boolean;
}

export function createPowerSaveBlockerManager({
  api,
  isEnabled,
  logError = console.error,
}: PowerSaveBlockerManagerOptions): PowerSaveBlockerManager {
  const held = new Map<number, number>(); // windowId -> blockerId
  const wanted = new Set<number>();

  const start = (windowId: number): boolean => {
    if (held.has(windowId) || !isEnabled()) {
      return false;
    }

    try {
      held.set(windowId, api.start('prevent-app-suspension'));
      return true;
    } catch (error) {
      logError(`[Main] Failed to start power save blocker for window ${windowId}:`, error);
      return false;
    }
  };

  const stop = (windowId: number, reason: string): boolean => {
    const blockerId = held.get(windowId);
    if (blockerId === undefined) {
      return false;
    }

    held.delete(windowId);
    try {
      api.stop(blockerId);
    } catch (error) {
      logError(
        `[Main] Failed to stop power save blocker ${blockerId} for window ${windowId} (${reason}):`,
        error
      );
    }
    return true;
  };

  return {
    request(windowId) {
      wanted.add(windowId);
      return start(windowId);
    },

    release(windowId, reason) {
      wanted.delete(windowId);
      return stop(windowId, reason);
    },

    releaseAll(reason) {
      for (const windowId of [...held.keys()]) {
        stop(windowId, reason);
      }
      wanted.clear();
    },

    setEnabled(enabled) {
      if (!enabled) {
        // Keep `wanted` so blockers come back if the setting is re-enabled
        // while the same runs are still going.
        for (const windowId of [...held.keys()]) {
          stop(windowId, 'due to wakelock setting disabled');
        }
        return;
      }

      for (const windowId of wanted) {
        start(windowId);
      }
    },

    isHeld(windowId) {
      return held.has(windowId);
    },
  };
}

/**
 * Release a window's blocker when the window goes away. Any window that can run
 * a prompt needs this, not just chat windows, so it is registered per window
 * rather than inside the chat window factory.
 */
export function registerWindowPowerSaveBlockerCleanup(
  window: BrowserWindow,
  manager: PowerSaveBlockerManager
): void {
  const { id } = window;
  window.on('closed', () => manager.release(id, 'for closing window'));
  window.webContents.on('render-process-gone', () =>
    manager.release(id, 'after renderer process gone')
  );
  window.webContents.on('did-navigate', () => manager.release(id, 'because the window navigated'));
}
