import type { ExternalBackendConfig } from './settings';

const DEFAULT_CONNECT_SOURCES = [
  "'self'",
  'patbeam-file:',
  'http://127.0.0.1:*',
  'https://127.0.0.1:*',
  'ws://127.0.0.1:*',
  'wss://127.0.0.1:*',
  'http://localhost:*',
  'https://localhost:*',
  'ws://localhost:*',
  'wss://localhost:*',
  'https://api.github.com',
  'https://github.com',
  'https://objects.githubusercontent.com',
];

export interface BackendOriginLease {
  release: () => void;
}

interface LeasedBackendOrigin {
  origin: string;
  insecure: boolean;
}

const leasedBackendOrigins = new Set<LeasedBackendOrigin>();

// A redirected backend serves ACP from an origin the settings do not name, so
// the renderer needs it in connect-src for as long as a window uses it.
export function leaseBackendOrigin(acpUrl: string): BackendOriginLease {
  const url = new URL(acpUrl);
  const leased: LeasedBackendOrigin = { origin: url.origin, insecure: url.protocol === 'ws:' };
  leasedBackendOrigins.add(leased);
  return { release: () => leasedBackendOrigins.delete(leased) };
}

export function buildConnectSrc(externalBackend?: ExternalBackendConfig): string {
  const sources = [
    ...DEFAULT_CONNECT_SOURCES,
    ...[...leasedBackendOrigins].map((leased) => leased.origin),
  ];

  if (externalBackend?.enabled && externalBackend.url) {
    try {
      const externalUrl = new URL(externalBackend.url);
      sources.push(externalUrl.origin);
      externalUrl.protocol = externalUrl.protocol === 'https:' ? 'wss:' : 'ws:';
      sources.push(externalUrl.origin);
    } catch {
      console.warn('Invalid external backend URL in settings, skipping CSP entry');
    }
  }

  return sources.join(' ');
}

/**
 * Returns true when upgrade-insecure-requests should be included in the CSP.
 *
 * The directive is omitted when the user has configured an external backend
 * that uses plain HTTP, or when a leased backend was resolved to plain HTTP,
 * because Chromium would silently rewrite those requests to HTTPS. The remote
 * server typically does not speak TLS, so the upgraded requests fail with
 * "Failed to fetch".
 *
 * Loopback addresses (127.0.0.1 / localhost) are exempt from the upgrade
 * per the CSP spec, which is why the built-in local backend is unaffected.
 */
export function shouldUpgradeInsecureRequests(externalBackend?: ExternalBackendConfig): boolean {
  if ([...leasedBackendOrigins].some((leased) => leased.insecure)) {
    return false;
  }

  if (!externalBackend?.enabled || !externalBackend.url) {
    return true;
  }

  try {
    const parsed = new URL(externalBackend.url);
    return parsed.protocol !== 'http:';
  } catch {
    return true;
  }
}

// Documents goose serves into iframes (the MCP app proxy and guest pages)
// already carry a policy built from the app's declared domains. A second
// header would intersect with it and block every declared resource domain.
export function shouldApplyRendererCsp(resourceType: string): boolean {
  return resourceType !== 'subFrame';
}

export function buildCSP(externalBackend?: ExternalBackendConfig): string {
  const connectSrc = buildConnectSrc(externalBackend);
  const upgradeDirective = shouldUpgradeInsecureRequests(externalBackend)
    ? 'upgrade-insecure-requests;'
    : '';

  return (
    "default-src 'self';" +
    "style-src 'self' 'unsafe-inline';" +
    // 'wasm-unsafe-eval' permits WebAssembly only, not eval(). The worker of pdf.js decodes the
    // scanned pages of a PDF (JBIG2, JPEG 2000) with WebAssembly: without it these pages are white.
    "script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval';" +
    "img-src 'self' data: https: patbeam-file:;" +
    `connect-src ${connectSrc};` +
    "object-src 'none';" +
    "frame-src 'self' https: http:;" +
    "font-src 'self' data: https:;" +
    "media-src 'self' mediastream:;" +
    "form-action 'none';" +
    "base-uri 'self';" +
    "manifest-src 'self';" +
    "worker-src 'self';" +
    upgradeDirective
  );
}
