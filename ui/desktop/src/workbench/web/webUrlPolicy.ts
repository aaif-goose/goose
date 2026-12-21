/**
 * URL normalization, security policy, and curated patent office presets
 * for the embedded workbench web pane (ADR 0002 M1-T5).
 */

/**
 * Persistent Electron session partition for the embedded web pane.
 * Keeps PatLeap login cookies across restarts while remaining isolated
 * from Electron Node/IPC and the main renderer session.
 */
export const PATBEAM_WEB_PARTITION = 'persist:patbeam-web';

export const DEFAULT_PATLEAP_URL = 'https://app.patleap.com/';

export type NormalizeWebUrlResult =
  | { ok: true; url: string }
  | { ok: false; reason: string };

export interface WebPreset {
  id: string;
  label: string;
  url: string;
  description: string;
}

const WHITESPACE_RE = /\s/;
const EXPLICIT_SCHEME_RE = /^([a-zA-Z][a-zA-Z0-9+.-]*):/;
const LOCAL_BARE_HOST_RE = /^(?:localhost|127\.0\.0\.1|\[::1\])(?::\d{1,5})?(?:[/?#].*)?$/i;
const BARE_DOMAIN_WITH_PORT_RE = /^[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+:\d{1,5}(?:[/?#].*)?$/;

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

const BLOCKED_SCHEMES = new Set([
  'file:',
  'javascript:',
  'data:',
  'vbscript:',
  'chrome:',
  'chrome-extension:',
  'about:',
  'blob:',
  'devtools:',
  'view-source:',
]);

function isValidWebHostname(hostname: string): boolean {
  if (!hostname) return false;
  const lower = hostname.toLowerCase();
  if (lower === 'localhost' || lower === '127.0.0.1' || lower === '[::1]') {
    return true;
  }
  if (lower.startsWith('.') || lower.endsWith('.') || lower.includes('..')) {
    return false;
  }
  // Require a dot for public/intranet FQDNs when entered as a bare domain or URL.
  return lower.includes('.');
}

/**
 * Normalize and validate a user-entered or preset URL for the embedded web pane.
 *
 * Rules:
 * - Allows only `http:` and `https:` URLs.
 * - Auto-prefixes `http://` for bare loopback hosts (`localhost:*`, `127.0.0.1:*`, `[::1]:*`).
 * - Auto-prefixes `https://` for bare domain names (`patleap.com`, `app.patleap.com/path`).
 * - Strictly blocks `file:`, `javascript:`, `data:`, `vbscript:`, `chrome:`, and all other schemes.
 */
export function normalizeWebUrl(input: string): NormalizeWebUrlResult {
  if (typeof input !== 'string') {
    return { ok: false, reason: 'URL must be a string' };
  }

  const trimmed = input.trim();
  if (!trimmed) {
    return { ok: false, reason: 'Enter a URL to open' };
  }

  if (hasControlChars(trimmed)) {
    return { ok: false, reason: 'URL contains invalid control characters' };
  }

  if (WHITESPACE_RE.test(trimmed)) {
    return { ok: false, reason: 'URL cannot contain spaces' };
  }

  let candidate: string;

  if (/^https?:\/\//i.test(trimmed)) {
    candidate = trimmed;
  } else if (LOCAL_BARE_HOST_RE.test(trimmed)) {
    candidate = `http://${trimmed}`;
  } else if (BARE_DOMAIN_WITH_PORT_RE.test(trimmed)) {
    candidate = `https://${trimmed}`;
  } else {
    const schemeMatch = EXPLICIT_SCHEME_RE.exec(trimmed);
    if (schemeMatch) {
      const scheme = `${schemeMatch[1].toLowerCase()}:`;
      if (BLOCKED_SCHEMES.has(scheme)) {
        return { ok: false, reason: `Blocked URL scheme: ${scheme}` };
      }
      if (scheme === 'http:' || scheme === 'https:') {
        return { ok: false, reason: 'Malformed web URL: expected "http://" or "https://"' };
      }
      return { ok: false, reason: `Unsupported URL scheme: ${scheme}` };
    }
    candidate = `https://${trimmed}`;
  }

  let parsed: URL;
  try {
    parsed = new URL(candidate);
  } catch {
    return { ok: false, reason: 'Invalid URL' };
  }

  const protocol = parsed.protocol.toLowerCase();
  if (protocol !== 'http:' && protocol !== 'https:') {
    return { ok: false, reason: `Blocked URL scheme: ${protocol}` };
  }

  if (!isValidWebHostname(parsed.hostname)) {
    return { ok: false, reason: `Invalid hostname: "${parsed.hostname || trimmed}"` };
  }

  return { ok: true, url: parsed.toString() };
}

/**
 * Build the curated patent office & PatLeap quick-open presets.
 * Accepts an optional custom PatLeap base URL (e.g. local dev server or firm deployment).
 */
export function createPatentWebPresets(patleapUrl: string = DEFAULT_PATLEAP_URL): WebPreset[] {
  const normalizedPatleap = normalizeWebUrl(patleapUrl);
  const resolvedPatleapUrl = normalizedPatleap.ok ? normalizedPatleap.url : DEFAULT_PATLEAP_URL;

  return [
    {
      id: 'patleap',
      label: 'PatLeap',
      url: resolvedPatleapUrl,
      description: 'Firm workspace, matters, and jobs',
    },
    {
      id: 'espacenet',
      label: 'Espacenet',
      url: 'https://worldwide.espacenet.com/',
      description: 'EPO worldwide patent search',
    },
    {
      id: 'epo-register',
      label: 'EPO Register',
      url: 'https://register.epo.org/',
      description: 'European Patent Register & file inspection',
    },
    {
      id: 'dpma-register',
      label: 'DPMAregister',
      url: 'https://register.dpma.de/',
      description: 'German Patent and Trade Mark Office register',
    },
    {
      id: 'uspto-patent-center',
      label: 'USPTO Patent Center',
      url: 'https://patentcenter.uspto.gov/',
      description: 'USPTO patent application & prosecution portal',
    },
  ];
}

export const PATENT_WEB_PRESETS: readonly WebPreset[] = createPatentWebPresets();
