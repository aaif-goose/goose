import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertCircle,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ExternalLink,
  Globe,
  RotateCw,
  X,
} from 'lucide-react';
import { cn } from '../../utils';
import {
  DEFAULT_PATLEAP_URL,
  PATBEAM_WEB_PARTITION,
  createPatentWebPresets,
  normalizeWebUrl,
  type WebPreset,
} from './webUrlPolicy';
import {
  asElectronWebView,
  type ElectronWebViewElement,
  type WebViewDidFailLoadEvent,
  type WebViewDidNavigateEvent,
  type WebViewDidNavigateInPageEvent,
  type WebViewPageTitleUpdatedEvent,
} from './webviewTypes';

export interface WebPaneProps {
  /** Initial URL to open (defaults to `patleapUrl` / `DEFAULT_PATLEAP_URL`). */
  initialUrl?: string;
  /** Configurable PatLeap base URL for the quick-open pill (e.g. firm URL or local dev). */
  patleapUrl?: string;
  /** Optional custom presets list; defaults to `createPatentWebPresets(patleapUrl)`. */
  presets?: readonly WebPreset[];
  /** Called whenever the embedded page navigates to a new URL. */
  onUrlChange?: (url: string) => void;
  /** Called whenever the embedded page updates its document title. */
  onTitleChange?: (title: string) => void;
  /** Optional override for "Open in browser" (defaults to `window.electron.openExternal`). */
  onOpenExternal?: (url: string) => void | Promise<unknown>;
  className?: string;
}

interface LoadFailure {
  errorCode: number;
  errorDescription: string;
  validatedURL: string;
}

/** Chromium net error code for aborted navigation (redirects, user cancel, quick click). */
const ERR_ABORTED = -3;

function getOriginSafe(url: string): string | null {
  try {
    return new URL(url).origin;
  } catch {
    return null;
  }
}

function resolveInitialUrl(initialUrl: string | undefined, patleapUrl: string): string {
  if (initialUrl) {
    const normalized = normalizeWebUrl(initialUrl);
    if (normalized.ok) {
      return normalized.url;
    }
  }
  const normalizedPatleap = normalizeWebUrl(patleapUrl);
  return normalizedPatleap.ok ? normalizedPatleap.url : DEFAULT_PATLEAP_URL;
}

/**
 * Calm, isolated Electron embedded browser pane for PatLeap & patent office portals
 * (ADR 0002 M1-T5).
 *
 * Security invariants:
 * - Runs in `partition="persist:patbeam-web"` (persists PatLeap login, isolated from app IPC).
 * - Zero `nodeintegration`, `allowpopups={false}`, sandboxed webpreferences.
 * - All user-typed URLs pass through `normalizeWebUrl` before loading.
 */
export const WebPane: React.FC<WebPaneProps> = ({
  initialUrl,
  patleapUrl = DEFAULT_PATLEAP_URL,
  presets: customPresets,
  onUrlChange,
  onTitleChange,
  onOpenExternal,
  className,
}) => {
  const presets = useMemo(
    () => customPresets ?? createPatentWebPresets(patleapUrl),
    [customPresets, patleapUrl]
  );

  const patleapPreset = useMemo(
    () => presets.find((p) => p.id === 'patleap') ?? presets[0],
    [presets]
  );

  const otherPresets = useMemo(
    () => presets.filter((p) => p.id !== patleapPreset?.id),
    [presets, patleapPreset]
  );

  const startUrl = useMemo(
    () => resolveInitialUrl(initialUrl, patleapUrl),
    [initialUrl, patleapUrl]
  );

  const [webviewSrc, setWebviewSrc] = useState<string>(startUrl);
  const [currentUrl, setCurrentUrl] = useState<string>(startUrl);
  const [addressInput, setAddressInput] = useState<string>(startUrl);
  const [isLoading, setIsLoading] = useState<boolean>(false);
  const [canGoBack, setCanGoBack] = useState<boolean>(false);
  const [canGoForward, setCanGoForward] = useState<boolean>(false);
  const [validationError, setValidationError] = useState<string | null>(null);
  const [loadFailure, setLoadFailure] = useState<LoadFailure | null>(null);
  const [presetsMenuOpen, setPresetsMenuOpen] = useState<boolean>(false);

  const webviewRef = useRef<ElectronWebViewElement | null>(null);
  const domReadyRef = useRef<boolean>(false);
  const currentUrlRef = useRef<string>(startUrl);
  const presetsMenuRef = useRef<HTMLDivElement>(null);
  const onUrlChangeRef = useRef(onUrlChange);
  const onTitleChangeRef = useRef(onTitleChange);

  useEffect(() => {
    currentUrlRef.current = currentUrl;
    onUrlChangeRef.current = onUrlChange;
    onTitleChangeRef.current = onTitleChange;
  });

  const syncHistoryState = useCallback(() => {
    const wv = webviewRef.current;
    if (!wv || !domReadyRef.current) return;
    try {
      setCanGoBack(typeof wv.canGoBack === 'function' ? wv.canGoBack() : false);
      setCanGoForward(typeof wv.canGoForward === 'function' ? wv.canGoForward() : false);
    } catch {
      // Guest WebContents may not be attached yet; ignore transiently.
    }
  }, []);

  // Attach Electron <webview> lifecycle listeners with clean unmount teardown.
  useEffect(() => {
    const wv = webviewRef.current;
    if (!wv) return;

    const handleDomReady = () => {
      domReadyRef.current = true;
      syncHistoryState();
    };

    const handleStartLoading = () => {
      setIsLoading(true);
      setLoadFailure(null);
    };

    const handleStopLoading = () => {
      setIsLoading(false);
      syncHistoryState();
    };

    const handleDidNavigate = (event: Event) => {
      const navEvent = event as WebViewDidNavigateEvent;
      if (typeof navEvent.url === 'string' && navEvent.url) {
        setCurrentUrl(navEvent.url);
        setAddressInput(navEvent.url);
        setValidationError(null);
        setLoadFailure(null);
        onUrlChangeRef.current?.(navEvent.url);
      }
      syncHistoryState();
    };

    const handleDidNavigateInPage = (event: Event) => {
      const navEvent = event as WebViewDidNavigateInPageEvent;
      if (navEvent.isMainFrame === false) return;
      if (typeof navEvent.url === 'string' && navEvent.url) {
        setCurrentUrl(navEvent.url);
        setAddressInput(navEvent.url);
        onUrlChangeRef.current?.(navEvent.url);
      }
      syncHistoryState();
    };

    const handleDidFailLoad = (event: Event) => {
      const failEvent = event as WebViewDidFailLoadEvent;
      if (failEvent.isMainFrame === false || failEvent.errorCode === ERR_ABORTED) {
        return;
      }
      setIsLoading(false);
      setLoadFailure({
        errorCode: failEvent.errorCode,
        errorDescription: failEvent.errorDescription || 'Page could not be reached',
        validatedURL: failEvent.validatedURL || currentUrlRef.current,
      });
    };

    const handlePageTitleUpdated = (event: Event) => {
      const titleEvent = event as WebViewPageTitleUpdatedEvent;
      if (typeof titleEvent.title === 'string' && titleEvent.title.trim()) {
        onTitleChangeRef.current?.(titleEvent.title.trim());
      }
    };

    wv.addEventListener('dom-ready', handleDomReady);
    wv.addEventListener('did-start-loading', handleStartLoading);
    wv.addEventListener('did-stop-loading', handleStopLoading);
    wv.addEventListener('did-navigate', handleDidNavigate);
    wv.addEventListener('did-navigate-in-page', handleDidNavigateInPage);
    wv.addEventListener('did-fail-load', handleDidFailLoad);
    wv.addEventListener('page-title-updated', handlePageTitleUpdated);

    return () => {
      domReadyRef.current = false;
      wv.removeEventListener('dom-ready', handleDomReady);
      wv.removeEventListener('did-start-loading', handleStartLoading);
      wv.removeEventListener('did-stop-loading', handleStopLoading);
      wv.removeEventListener('did-navigate', handleDidNavigate);
      wv.removeEventListener('did-navigate-in-page', handleDidNavigateInPage);
      wv.removeEventListener('did-fail-load', handleDidFailLoad);
      wv.removeEventListener('page-title-updated', handlePageTitleUpdated);
    };
  }, [syncHistoryState]);

  // Close presets popover on outside click or Escape.
  useEffect(() => {
    if (!presetsMenuOpen) return;

    const handlePointerDown = (event: MouseEvent) => {
      if (presetsMenuRef.current && !presetsMenuRef.current.contains(event.target as Node)) {
        setPresetsMenuOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setPresetsMenuOpen(false);
      }
    };

    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [presetsMenuOpen]);

  const navigateTo = useCallback((rawInput: string) => {
    const result = normalizeWebUrl(rawInput);
    if (!result.ok) {
      setValidationError(result.reason);
      return;
    }

    setValidationError(null);
    setLoadFailure(null);
    setCurrentUrl(result.url);
    setAddressInput(result.url);
    setPresetsMenuOpen(false);

    const wv = webviewRef.current;
    if (wv && domReadyRef.current && typeof wv.loadURL === 'function') {
      void Promise.resolve(wv.loadURL(result.url)).catch(() => {
        // Navigation errors surface through `did-fail-load`.
      });
    } else {
      setWebviewSrc(result.url);
    }
  }, []);

  const handleAddressSubmit = useCallback(
    (event: React.FormEvent) => {
      event.preventDefault();
      navigateTo(addressInput);
    },
    [addressInput, navigateTo]
  );

  const handleAddressKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLInputElement>) => {
      if (event.key === 'Escape') {
        setAddressInput(currentUrl);
        setValidationError(null);
        event.currentTarget.blur();
      }
    },
    [currentUrl]
  );

  const handleBack = useCallback(() => {
    const wv = webviewRef.current;
    if (wv && domReadyRef.current && wv.canGoBack()) {
      wv.goBack();
    }
  }, []);

  const handleForward = useCallback(() => {
    const wv = webviewRef.current;
    if (wv && domReadyRef.current && wv.canGoForward()) {
      wv.goForward();
    }
  }, []);

  const handleReloadOrStop = useCallback(() => {
    const wv = webviewRef.current;
    if (!wv || !domReadyRef.current) {
      navigateTo(currentUrl);
      return;
    }
    if (isLoading) {
      wv.stop();
    } else {
      setLoadFailure(null);
      wv.reload();
    }
  }, [currentUrl, isLoading, navigateTo]);

  const handleOpenExternal = useCallback(() => {
    const normalized = normalizeWebUrl(currentUrl);
    if (!normalized.ok) return;

    if (onOpenExternal) {
      void onOpenExternal(normalized.url);
      return;
    }
    if (typeof window !== 'undefined' && window.electron?.openExternal) {
      void window.electron.openExternal(normalized.url);
    }
  }, [currentUrl, onOpenExternal]);

  const isOnPatleap = useMemo(() => {
    if (!patleapPreset) return false;
    const currentOrigin = getOriginSafe(currentUrl);
    const patleapOrigin = getOriginSafe(patleapPreset.url);
    return currentOrigin !== null && currentOrigin === patleapOrigin;
  }, [currentUrl, patleapPreset]);

  const handleWebViewRef = useCallback((node: HTMLElement | null) => {
    webviewRef.current = asElectronWebView(node);
  }, []);

  return (
    <div
      className={cn(
        'flex h-full min-h-0 w-full min-w-0 flex-col bg-background-primary',
        className
      )}
    >
      {/* Minimal 36px browser toolbar */}
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-border-primary bg-background-primary px-2">
        <button
          type="button"
          onClick={handleBack}
          disabled={!canGoBack}
          title="Back"
          aria-label="Back"
          className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-text-secondary transition-colors hover:bg-background-tertiary hover:text-text-primary disabled:pointer-events-none disabled:opacity-35"
        >
          <ChevronLeft className="h-3.5 w-3.5" aria-hidden="true" />
        </button>

        <button
          type="button"
          onClick={handleForward}
          disabled={!canGoForward}
          title="Forward"
          aria-label="Forward"
          className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-text-secondary transition-colors hover:bg-background-tertiary hover:text-text-primary disabled:pointer-events-none disabled:opacity-35"
        >
          <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
        </button>

        <button
          type="button"
          onClick={handleReloadOrStop}
          title={isLoading ? 'Stop loading' : 'Reload'}
          aria-label={isLoading ? 'Stop loading' : 'Reload'}
          className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-text-secondary transition-colors hover:bg-background-tertiary hover:text-text-primary"
        >
          {isLoading ? (
            <X className="h-3.5 w-3.5" aria-hidden="true" />
          ) : (
            <RotateCw className="h-3.5 w-3.5" aria-hidden="true" />
          )}
        </button>

        {/* Address bar */}
        <form onSubmit={handleAddressSubmit} className="mx-1 min-w-0 flex-1">
          <input
            type="text"
            value={addressInput}
            onChange={(event) => {
              setAddressInput(event.target.value);
              if (validationError) setValidationError(null);
            }}
            onKeyDown={handleAddressKeyDown}
            onFocus={(event) => event.currentTarget.select()}
            spellCheck={false}
            autoCapitalize="off"
            autoComplete="off"
            autoCorrect="off"
            aria-label="Web address"
            placeholder="Enter URL (e.g. app.patleap.com)"
            className={cn(
              'h-6 w-full rounded-full border bg-background-secondary px-2.5 text-xs text-text-primary placeholder:text-text-tertiary focus:outline-none',
              validationError
                ? 'border-border-danger focus:border-border-danger'
                : 'border-border-primary focus:border-ring-primary'
            )}
          />
        </form>

        {/* Quick PatLeap preset pill */}
        {patleapPreset && (
          <button
            type="button"
            onClick={() => navigateTo(patleapPreset.url)}
            title={`Open ${patleapPreset.label} (${patleapPreset.url})`}
            className={cn(
              'inline-flex h-6 shrink-0 items-center gap-1 rounded-full border px-2.5 text-xs font-medium transition-colors',
              isOnPatleap
                ? 'border-border-secondary bg-background-tertiary text-text-primary'
                : 'border-border-primary bg-background-secondary text-text-secondary hover:bg-background-tertiary hover:text-text-primary'
            )}
          >
            <span>{patleapPreset.label}</span>
          </button>
        )}

        {/* Patent office quick-open presets dropdown */}
        {otherPresets.length > 0 && (
          <div ref={presetsMenuRef} className="relative shrink-0">
            <button
              type="button"
              onClick={() => setPresetsMenuOpen((open) => !open)}
              aria-expanded={presetsMenuOpen}
              aria-haspopup="menu"
              title="Patent office portals"
              aria-label="Patent office portals"
              className="inline-flex h-6 items-center gap-0.5 rounded-full px-1.5 text-xs text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary"
            >
              <Globe className="h-3.5 w-3.5" aria-hidden="true" />
              <ChevronDown className="h-3 w-3" aria-hidden="true" />
            </button>

            {presetsMenuOpen && (
              <div
                role="menu"
                className="absolute right-0 top-full z-30 mt-1.5 w-56 rounded-xl border border-border-primary bg-background-primary p-1 shadow-md"
              >
                {otherPresets.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    role="menuitem"
                    onClick={() => navigateTo(preset.url)}
                    className="flex w-full flex-col rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-background-secondary"
                  >
                    <span className="text-xs font-medium text-text-primary">{preset.label}</span>
                    <span className="truncate text-[11px] text-text-tertiary">
                      {preset.description}
                    </span>
                  </button>
                ))}
              </div>
            )}
          </div>
        )}

        {/* Open in system browser */}
        <button
          type="button"
          onClick={handleOpenExternal}
          title="Open in browser"
          aria-label="Open in browser"
          className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary"
        >
          <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
        </button>
      </div>

      {/* Inline URL policy feedback */}
      {validationError && (
        <div
          role="alert"
          className="flex shrink-0 items-center justify-between gap-2 border-b border-border-warning bg-background-warning/40 px-3 py-1.5 text-xs text-text-warning"
        >
          <span className="truncate">{validationError}</span>
          <button
            type="button"
            onClick={() => setValidationError(null)}
            aria-label="Dismiss URL error"
            className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-full hover:bg-background-tertiary"
          >
            <X className="h-3 w-3" aria-hidden="true" />
          </button>
        </div>
      )}

      {/* Embedded webview surface */}
      <div className="relative min-h-0 w-full flex-1 bg-background-secondary/40">
        {/* Subtle top loading progress bar */}
        {isLoading && (
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-x-0 top-0 z-20 h-0.5 overflow-hidden bg-background-tertiary"
          >
            <div className="h-full w-2/5 animate-pulse rounded-full bg-text-info" />
          </div>
        )}

        {/* Isolated Electron <webview> — zero nodeintegration, allowpopups omitted (disabled) */}
        {/* eslint-disable react/no-unknown-property */}
        <webview
          ref={handleWebViewRef}
          src={webviewSrc}
          partition={PATBEAM_WEB_PARTITION}
          webpreferences="contextIsolation=yes,nodeIntegration=no,sandbox=yes"
          className="h-full w-full"
        />
        {/* eslint-enable react/no-unknown-property */}

        {/* Calm fallback banner when a page fails to load */}
        {loadFailure && (
          <div
            role="status"
            className="absolute inset-0 z-10 flex flex-col items-center justify-center bg-background-primary/95 px-6 text-center backdrop-blur-xs"
          >
            <div className="flex max-w-sm flex-col items-center">
              <div className="mb-3 flex h-10 w-10 items-center justify-center rounded-xl border border-border-secondary bg-background-secondary text-text-tertiary">
                <AlertCircle className="h-4 w-4" aria-hidden="true" />
              </div>
              <h3 className="text-sm font-medium text-text-primary">Unable to load page</h3>
              <p className="mt-1 break-all text-xs leading-relaxed text-text-secondary">
                {loadFailure.validatedURL}
              </p>
              <p className="mt-1 text-[11px] text-text-tertiary">
                {loadFailure.errorDescription} (code {loadFailure.errorCode})
              </p>
              <div className="mt-4 flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => navigateTo(loadFailure.validatedURL)}
                  className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border-primary bg-background-primary px-3 text-xs font-medium text-text-primary transition-colors hover:bg-background-tertiary"
                >
                  <RotateCw className="h-3 w-3" aria-hidden="true" />
                  <span>Try again</span>
                </button>
                <button
                  type="button"
                  onClick={handleOpenExternal}
                  className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border-primary bg-background-secondary px-3 text-xs font-medium text-text-secondary transition-colors hover:bg-background-tertiary hover:text-text-primary"
                >
                  <ExternalLink className="h-3 w-3" aria-hidden="true" />
                  <span>Open in browser</span>
                </button>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};

export default WebPane;
