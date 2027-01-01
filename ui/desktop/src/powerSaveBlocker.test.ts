import type { BrowserWindow } from 'electron';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  createPowerSaveBlockerManager,
  registerWindowPowerSaveBlockerCleanup,
  type PowerSaveBlockerApi,
} from './powerSaveBlocker';

function fakeWindow(id: number) {
  const windowHandlers = new Map<string, Array<() => void>>();
  const webContentsHandlers = new Map<string, Array<() => void>>();

  const window = {
    id,
    on: (event: string, handler: () => void) => {
      windowHandlers.set(event, [...(windowHandlers.get(event) ?? []), handler]);
    },
    webContents: {
      on: (event: string, handler: () => void) => {
        webContentsHandlers.set(event, [...(webContentsHandlers.get(event) ?? []), handler]);
      },
    },
  };

  const fire = (handlers: Map<string, Array<() => void>>, event: string) => {
    for (const handler of handlers.get(event) ?? []) {
      handler();
    }
  };

  return {
    window: window as unknown as BrowserWindow,
    close: () => fire(windowHandlers, 'closed'),
    crash: () => fire(webContentsHandlers, 'render-process-gone'),
    navigate: () => fire(webContentsHandlers, 'did-navigate'),
  };
}

function setup(initialEnabled = true) {
  let enabled = initialEnabled;
  let nextBlockerId = 100;
  const api: PowerSaveBlockerApi = {
    start: vi.fn(() => nextBlockerId++),
    stop: vi.fn(),
  };
  const logError = vi.fn();

  const manager = createPowerSaveBlockerManager({
    api,
    isEnabled: () => enabled,
    logError,
  });

  return {
    api,
    manager,
    logError,
    setEnabled: (value: boolean) => {
      enabled = value;
      manager.setEnabled(value);
    },
  };
}

describe('powerSaveBlocker manager', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('starts one blocker per window and ignores duplicate requests', () => {
    const { api, manager } = setup();

    expect(manager.request(1)).toBe(true);
    expect(manager.request(1)).toBe(false);

    expect(api.start).toHaveBeenCalledTimes(1);
    expect(api.start).toHaveBeenCalledWith('prevent-app-suspension');
    expect(manager.isHeld(1)).toBe(true);
  });

  it('does not start a blocker while the setting is disabled', () => {
    const { api, manager } = setup(false);

    expect(manager.request(1)).toBe(false);
    expect(api.start).not.toHaveBeenCalled();
  });

  it('starts a blocker for an in-flight run when the setting is enabled mid-run', () => {
    const { api, manager, setEnabled } = setup(false);

    manager.request(1);
    expect(api.start).not.toHaveBeenCalled();

    setEnabled(true);

    expect(api.start).toHaveBeenCalledTimes(1);
    expect(manager.isHeld(1)).toBe(true);
  });

  it('stops blockers when disabled and restores them when re-enabled during the same run', () => {
    const { api, manager, setEnabled } = setup();

    manager.request(1);
    expect(api.start).toHaveBeenCalledTimes(1);

    setEnabled(false);
    expect(api.stop).toHaveBeenCalledTimes(1);
    expect(manager.isHeld(1)).toBe(false);

    setEnabled(true);
    expect(api.start).toHaveBeenCalledTimes(2);
    expect(manager.isHeld(1)).toBe(true);
  });

  it('forgets the request when the run ends, so enabling later does not start a blocker', () => {
    const { api, manager, setEnabled } = setup(false);

    manager.request(1);
    expect(manager.release(1, 'because the agent run finished')).toBe(false);

    setEnabled(true);
    expect(api.start).not.toHaveBeenCalled();
  });

  it('releases a held blocker and reports whether one was active', () => {
    const { api, manager } = setup();

    manager.request(1);
    expect(manager.release(1, 'because the agent run finished')).toBe(true);
    expect(api.stop).toHaveBeenCalledTimes(1);
    expect(manager.isHeld(1)).toBe(false);
    expect(manager.release(1, 'because the agent run finished')).toBe(false);
  });

  it('releases every blocker and clears requests', () => {
    const { api, manager, setEnabled } = setup();

    manager.request(1);
    manager.request(2);
    manager.releaseAll('during app quit');

    expect(api.stop).toHaveBeenCalledTimes(2);
    expect(manager.isHeld(1)).toBe(false);
    expect(manager.isHeld(2)).toBe(false);

    setEnabled(true);
    expect(api.start).toHaveBeenCalledTimes(2);
  });

  it('logs and survives a failing start', () => {
    const { api, manager, logError } = setup();
    vi.mocked(api.start).mockImplementationOnce(() => {
      throw new Error('boom');
    });

    expect(manager.request(1)).toBe(false);
    expect(manager.isHeld(1)).toBe(false);
    expect(logError).toHaveBeenCalled();
  });

  it('logs and survives a failing stop', () => {
    const { api, manager, logError } = setup();
    vi.mocked(api.stop).mockImplementationOnce(() => {
      throw new Error('boom');
    });

    manager.request(1);

    expect(manager.release(1, 'because the agent run finished')).toBe(true);
    expect(manager.isHeld(1)).toBe(false);
    expect(logError).toHaveBeenCalled();
  });
});

describe('registerWindowPowerSaveBlockerCleanup', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('releases the blocker when the window closes', () => {
    const { api, manager } = setup();
    const fake = fakeWindow(7);
    registerWindowPowerSaveBlockerCleanup(fake.window, manager);
    manager.request(7);

    fake.close();

    expect(api.stop).toHaveBeenCalledTimes(1);
    expect(manager.isHeld(7)).toBe(false);
  });

  it('releases the blocker when the renderer crashes', () => {
    const { api, manager } = setup();
    const fake = fakeWindow(7);
    registerWindowPowerSaveBlockerCleanup(fake.window, manager);
    manager.request(7);

    fake.crash();

    expect(api.stop).toHaveBeenCalledTimes(1);
    expect(manager.isHeld(7)).toBe(false);
  });

  it('releases the blocker when the window navigates', () => {
    const { api, manager } = setup();
    const fake = fakeWindow(7);
    registerWindowPowerSaveBlockerCleanup(fake.window, manager);
    manager.request(7);

    fake.navigate();

    expect(api.stop).toHaveBeenCalledTimes(1);
    expect(manager.isHeld(7)).toBe(false);
  });
});
