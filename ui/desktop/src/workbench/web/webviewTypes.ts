/**
 * Scoped Electron `<webview>` runtime element and event types for `workbench/web/`.
 * Avoids polluting global JSX or DOM namespaces (React's `@types/react` already
 * declares `JSX.IntrinsicElements.webview` via `WebViewHTMLAttributes`).
 */

export interface WebViewDidNavigateEvent extends Event {
  url: string;
}

export interface WebViewDidNavigateInPageEvent extends Event {
  url: string;
  isMainFrame: boolean;
}

export interface WebViewDidFailLoadEvent extends Event {
  errorCode: number;
  errorDescription: string;
  validatedURL: string;
  isMainFrame: boolean;
}

export interface WebViewPageTitleUpdatedEvent extends Event {
  title: string;
  explicitSet: boolean;
}

export interface ElectronWebViewElement extends HTMLElement {
  loadURL: (url: string) => Promise<void>;
  reload: () => void;
  stop: () => void;
  canGoBack: () => boolean;
  canGoForward: () => boolean;
  goBack: () => void;
  goForward: () => void;
  getURL: () => string;
  getTitle: () => string;
}

export function asElectronWebView(node: HTMLElement | null): ElectronWebViewElement | null {
  return node as ElectronWebViewElement | null;
}
