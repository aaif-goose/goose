import { EventEmitter } from 'node:events';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mockApp = vi.hoisted(() => {
  const listeners = new Map<string, Array<(...args: unknown[]) => void>>();
  return {
    on(event: string, listener: (...args: unknown[]) => void) {
      const list = listeners.get(event) ?? [];
      list.push(listener);
      listeners.set(event, list);
      return this;
    },
    emit(event: string, ...args: unknown[]) {
      for (const listener of listeners.get(event) ?? []) {
        listener(...args);
      }
    },
    listenerCount(event: string) {
      return (listeners.get(event) ?? []).length;
    },
    removeAllListeners() {
      listeners.clear();
    },
  };
});
const mockOpenExternal = vi.hoisted(() => vi.fn().mockResolvedValue(undefined));

vi.mock('electron', () => ({
  app: mockApp,
  shell: {
    openExternal: mockOpenExternal,
  },
}));

import { PATBEAM_WEB_PARTITION } from '../workbench/web/webUrlPolicy';
import {
  createGuestWindowOpenHandler,
  isAllowedWebviewUrl,
  registerWebviewSecurityGuards,
  resetWebviewSecurityGuardsForTest,
  validateWebviewAttach,
  type WebviewAttachPreferences,
} from './webviewSecurity';

describe('validateWebviewAttach', () => {
  it('allows valid https://app.patleap.com/ on persist:patbeam-web while stripping preload and forcing sandbox', () => {
    const webPreferences: WebviewAttachPreferences = {
      preload: '/tmp/evil-preload.js',
      preloadURL: 'file:///tmp/evil-preload.js',
      nodeIntegration: true,
      nodeIntegrationInWorker: true,
      nodeIntegrationInSubFrames: true,
      contextIsolation: false,
      sandbox: false,
      webSecurity: false,
      allowRunningInsecureContent: true,
      webviewTag: true,
    };

    const decision = validateWebviewAttach(
      {
        partition: PATBEAM_WEB_PARTITION,
        src: 'https://app.patleap.com/',
      },
      webPreferences
    );

    expect(decision).toEqual({ allowed: true });
    expect(webPreferences.preload).toBeUndefined();
    expect(webPreferences.preloadURL).toBeUndefined();
    expect(webPreferences.nodeIntegration).toBe(false);
    expect(webPreferences.nodeIntegrationInWorker).toBe(false);
    expect(webPreferences.nodeIntegrationInSubFrames).toBe(false);
    expect(webPreferences.contextIsolation).toBe(true);
    expect(webPreferences.sandbox).toBe(true);
    expect(webPreferences.webSecurity).toBe(true);
    expect(webPreferences.allowRunningInsecureContent).toBe(false);
    expect(webPreferences.webviewTag).toBe(false);
  });

  it('allows local http:// dev URLs on persist:patbeam-web', () => {
    const webPreferences: WebviewAttachPreferences = {};
    const decision = validateWebviewAttach(
      {
        partition: PATBEAM_WEB_PARTITION,
        src: 'http://localhost:3000/matters/HAL-012-EP',
      },
      webPreferences
    );

    expect(decision).toEqual({ allowed: true });
  });

  it('rejects wrong or default partitions', () => {
    for (const partition of ['persist:goose', '', undefined, 'persist:other', 'patbeam-web']) {
      const webPreferences: WebviewAttachPreferences = {
        preload: '/tmp/preload.js',
        nodeIntegration: true,
      };
      const decision = validateWebviewAttach(
        {
          partition,
          src: 'https://app.patleap.com/',
        },
        webPreferences
      );

      expect(decision.allowed, `expected partition "${String(partition)}" to be rejected`).toBe(
        false
      );
      // Preferences are still hardened even on rejection.
      expect(webPreferences.preload).toBeUndefined();
      expect(webPreferences.nodeIntegration).toBe(false);
    }
  });

  it('rejects dangerous and non-http(s) URLs', () => {
    const blockedUrls = [
      'file:///etc/passwd',
      'FILE:///C:/Windows/win.ini',
      'javascript:alert(1)',
      'data:text/html,<script>alert(1)</script>',
      'patbeam-file://matter-1/office/action.pdf',
      'chrome://settings',
      'about:blank',
      'http:///etc/passwd',
      'app.patleap.com',
      '',
      undefined,
    ];

    for (const src of blockedUrls) {
      const webPreferences: WebviewAttachPreferences = {};
      const decision = validateWebviewAttach(
        {
          partition: PATBEAM_WEB_PARTITION,
          src,
        },
        webPreferences
      );

      expect(decision.allowed, `expected URL "${String(src)}" to be rejected`).toBe(false);
    }
  });
});

describe('isAllowedWebviewUrl & createGuestWindowOpenHandler', () => {
  it('routes http/https popups to openExternal and denies spawning Electron windows', () => {
    const openExternal = vi.fn();
    const handler = createGuestWindowOpenHandler(openExternal);

    expect(handler({ url: 'https://register.epo.org/application?number=EP1234567' })).toEqual({
      action: 'deny',
    });
    expect(openExternal).toHaveBeenCalledWith(
      'https://register.epo.org/application?number=EP1234567'
    );

    openExternal.mockClear();
    expect(handler({ url: 'file:///etc/passwd' })).toEqual({ action: 'deny' });
    expect(handler({ url: 'javascript:alert(1)' })).toEqual({ action: 'deny' });
    expect(handler({ url: 'patbeam-file://abc/secret.pdf' })).toEqual({ action: 'deny' });
    expect(openExternal).not.toHaveBeenCalled();
  });

  it('rejects control characters in URLs', () => {
    expect(isAllowedWebviewUrl('https://app.patleap.com/\nfoo')).toBe(false);
    expect(isAllowedWebviewUrl('https://app.patleap.com/\tfoo')).toBe(false);
  });
});

describe('registerWebviewSecurityGuards', () => {
  beforeEach(() => {
    mockApp.removeAllListeners();
    mockOpenExternal.mockClear();
    resetWebviewSecurityGuardsForTest();
  });

  it('enforces will-attach-webview, guest popup handling, and guest navigation guards', () => {
    registerWebviewSecurityGuards();
    // Second call is a no-op (idempotent).
    registerWebviewSecurityGuards();
    expect(mockApp.listenerCount('web-contents-created')).toBe(1);

    // 1. Main window webContents attaching webviews
    const hostContents = Object.assign(new EventEmitter(), {
      getType: () => 'window',
      setWindowOpenHandler: vi.fn(),
    });
    mockApp.emit('web-contents-created', {}, hostContents);
    expect(hostContents.setWindowOpenHandler).not.toHaveBeenCalled();

    const blockedEvent = { preventDefault: vi.fn() };
    const blockedPrefs: WebviewAttachPreferences = { preload: '/evil.js', nodeIntegration: true };
    hostContents.emit('will-attach-webview', blockedEvent, blockedPrefs, {
      partition: 'persist:goose',
      src: 'https://app.patleap.com/',
    });
    expect(blockedEvent.preventDefault).toHaveBeenCalledTimes(1);
    expect(blockedPrefs.preload).toBeUndefined();
    expect(blockedPrefs.nodeIntegration).toBe(false);

    const allowedEvent = { preventDefault: vi.fn() };
    const allowedPrefs: WebviewAttachPreferences = { preload: '/evil.js' };
    hostContents.emit('will-attach-webview', allowedEvent, allowedPrefs, {
      partition: PATBEAM_WEB_PARTITION,
      src: 'https://app.patleap.com/',
    });
    expect(allowedEvent.preventDefault).not.toHaveBeenCalled();
    expect(allowedPrefs.preload).toBeUndefined();
    expect(allowedPrefs.sandbox).toBe(true);

    // 2. Guest webview contents
    let registeredPopupHandler: ((details: { url: string }) => { action: 'deny' }) | undefined;
    const guestContents = Object.assign(new EventEmitter(), {
      getType: () => 'webview',
      setWindowOpenHandler: vi.fn((fn) => {
        registeredPopupHandler = fn;
      }),
    });
    mockApp.emit('web-contents-created', {}, guestContents);

    expect(guestContents.setWindowOpenHandler).toHaveBeenCalledTimes(1);
    expect(registeredPopupHandler?.({ url: 'https://worldwide.espacenet.com/' })).toEqual({
      action: 'deny',
    });
    expect(mockOpenExternal).toHaveBeenCalledWith('https://worldwide.espacenet.com/');

    const badNavEvent = { preventDefault: vi.fn() };
    guestContents.emit('will-navigate', badNavEvent, 'file:///etc/passwd');
    expect(badNavEvent.preventDefault).toHaveBeenCalledTimes(1);

    const okNavEvent = { preventDefault: vi.fn() };
    guestContents.emit('will-navigate', okNavEvent, 'https://app.patleap.com/jobs');
    expect(okNavEvent.preventDefault).not.toHaveBeenCalled();
  });
});
