import { app, shell, type WebPreferences } from 'electron';
import { PATBEAM_WEB_PARTITION } from '../workbench/web/webUrlPolicy';

export type WebviewAttachParams = Record<string, string | undefined>;

export type WebviewAttachPreferences = WebPreferences & {
  preloadURL?: string;
};

export type WebviewAttachDecision =
  | { allowed: true }
  | { allowed: false; reason: string };

const EXPLICIT_HTTP_PREFIX_RE = /^https?:\/\//i;
const TRIPLE_SLASH_HTTP_RE = /^https?:\/\/\//i;

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

/**
 * Strictly validates that a guest `<webview>` URL uses an explicit `http:` or `https:`
 * origin with a non-empty hostname. Blocks `file:`, `javascript:`, `data:`, `patbeam-file:`,
 * `chrome:`, `about:`, and malformed URLs.
 */
export function isAllowedWebviewUrl(rawUrl: string | undefined): boolean {
  if (typeof rawUrl !== 'string') {
    return false;
  }

  const trimmed = rawUrl.trim();
  if (!trimmed || hasControlChars(trimmed)) {
    return false;
  }

  if (!EXPLICIT_HTTP_PREFIX_RE.test(trimmed) || TRIPLE_SLASH_HTTP_RE.test(trimmed)) {
    return false;
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return false;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== 'http:' && protocol !== 'https:') {
    return false;
  }

  return parsed.hostname.length > 0;
}

/**
 * Pure, testable validator & sanitizer for Electron's `will-attach-webview` event.
 *
 * Always strips `preload` / `preloadURL` and forces hard sandboxed `webPreferences`
 * regardless of whether attachment is ultimately allowed or rejected.
 */
export function validateWebviewAttach(
  params: WebviewAttachParams,
  webPreferences: WebviewAttachPreferences
): WebviewAttachDecision {
  // Always strip preloads and enforce strict sandbox isolation on guest webviews.
  delete webPreferences.preload;
  delete webPreferences.preloadURL;

  webPreferences.nodeIntegration = false;
  webPreferences.nodeIntegrationInWorker = false;
  webPreferences.nodeIntegrationInSubFrames = false;
  webPreferences.contextIsolation = true;
  webPreferences.sandbox = true;
  webPreferences.webSecurity = true;
  webPreferences.allowRunningInsecureContent = false;
  webPreferences.webviewTag = false;

  if (params.partition !== PATBEAM_WEB_PARTITION) {
    return {
      allowed: false,
      reason: `Disallowed webview partition: ${params.partition ?? '(default)'}`,
    };
  }

  if (!isAllowedWebviewUrl(params.src)) {
    return {
      allowed: false,
      reason: `Disallowed webview URL: ${params.src ?? '(empty)'}`,
    };
  }

  return { allowed: true };
}

/**
 * Builds the `setWindowOpenHandler` callback for guest `<webview>` contents:
 * never spawns unmanaged Electron windows, and routes valid `http:`/`https:`
 * popups (`target="_blank"`) to the OS browser.
 */
export function createGuestWindowOpenHandler(
  openExternal: (url: string) => void | Promise<void> = (url) => shell.openExternal(url)
): (details: { url: string }) => { action: 'deny' } {
  return ({ url }) => {
    if (isAllowedWebviewUrl(url)) {
      void Promise.resolve(openExternal(url)).catch(() => {
        // Ignore OS launcher failures so popup attempts never crash the main process.
      });
    }
    return { action: 'deny' };
  };
}

let guardsRegistered = false;

/**
 * Registers main-process Electron `<webview>` security guards once per app lifecycle:
 * - Intercepts `will-attach-webview` to strip preloads, force sandboxing, and restrict
 *   attachments to `persist:patbeam-web` + `http:`/`https:` URLs.
 * - Intercepts guest `<webview>` popups (`setWindowOpenHandler`) and routes `http:`/`https:`
 *   URLs safely to the system browser.
 * - Blocks guest navigations/redirects to non-`http(s):` schemes.
 */
export function registerWebviewSecurityGuards(): void {
  if (guardsRegistered) {
    return;
  }
  guardsRegistered = true;

  app.on('web-contents-created', (_event, contents) => {
    contents.on('will-attach-webview', (event, webPreferences, params) => {
      const decision = validateWebviewAttach(params, webPreferences as WebviewAttachPreferences);
      if (!decision.allowed) {
        event.preventDefault();
      }
    });

    if (contents.getType() === 'webview') {
      contents.setWindowOpenHandler(createGuestWindowOpenHandler());

      contents.on('will-navigate', (event, url) => {
        if (!isAllowedWebviewUrl(url)) {
          event.preventDefault();
        }
      });

      contents.on('will-redirect', (event, url) => {
        if (!isAllowedWebviewUrl(url)) {
          event.preventDefault();
        }
      });
    }
  });
}

/** Test-only hook to reset idempotency flag between unit tests. */
export function resetWebviewSecurityGuardsForTest(): void {
  guardsRegistered = false;
}
