/**
 * Pure URL parser and security router for links emitted by Goose / MCP App views.
 *
 * Contract (ADR 0002):
 *   patbeam://open?doc=<relativePath>&sha=<sha>&page=<n>&quote=<text>&para=<paraId>&anchor=<annotationId>
 *
 * Security invariants:
 * - Only `patbeam://open` (matter-relative document paths) and `http:` / `https:` links are allowed.
 * - Rejects path traversal (`..`), absolute paths (`/`, `\`, `C:\`), backslashes, and `.patbeam/` paths.
 * - Blocks `javascript:`, `file:`, `data:`, `vbscript:`, and all unknown schemes.
 */

export interface PatbeamOpenTarget {
  /** Matter-relative POSIX path to the document (e.g. `D1 WO 2016-041573 A1.pdf`). */
  doc: string;
  /** Optional SHA-256 hex digest (or 7..64-char hex prefix) of the cited document version. */
  sha?: string;
  /** Optional 1-based page number. */
  page?: number;
  /** Optional cited text quote on the target page/paragraph. */
  quote?: string;
  /** Optional DOCX paragraph identifier (e.g. `w14:paraId` or `[0042]`). */
  para?: string;
  /** Optional annotation identifier (matches `.patbeam/annotations/<annotationId>.json`). */
  anchor?: string;
}

export type ParsePatbeamOpenUrlResult =
  | { ok: true; target: PatbeamOpenTarget }
  | { ok: false; reason: string };

export type ClassifiedAppLink =
  | { kind: 'patbeam-open'; target: PatbeamOpenTarget }
  | { kind: 'external-web'; url: string }
  | { kind: 'blocked'; reason: string };

export interface PatbeamViewOpenLinkDetail {
  url: string;
}

/**
 * Custom DOM event dispatched by a hosted view (or McpAppRenderer integration)
 * so an enclosing `ViewTab` can route `patbeam://open` clicks into workbench panes.
 */
export const PATBEAM_VIEW_OPEN_LINK_EVENT = 'patbeam:view-open-link';

const WINDOWS_DRIVE_RE = /^[a-zA-Z]:/;
const POSITIVE_INT_RE = /^[1-9]\d*$/;
const SHA_HEX_RE = /^[a-fA-F0-9]{7,64}$/;
const PARA_ID_RE = /^[A-Za-z0-9_.:[\]-]{1,64}$/;
const ANNOTATION_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;
const MAX_QUOTE_LENGTH = 4096;
const MAX_PAGE_NUMBER = 100_000;

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

function validateRelativeDocPath(rawDoc: string): { ok: true; doc: string } | { ok: false; reason: string } {
  const doc = rawDoc.trim();

  if (!doc) {
    return { ok: false, reason: 'Missing required "doc" parameter' };
  }

  if (hasControlChars(doc)) {
    return { ok: false, reason: 'Document path contains invalid control characters' };
  }

  if (doc.startsWith('/') || doc.startsWith('\\') || WINDOWS_DRIVE_RE.test(doc)) {
    return { ok: false, reason: 'Absolute document paths are not allowed' };
  }

  if (doc.includes('\\')) {
    return { ok: false, reason: 'Backslashes are not allowed in matter-relative document paths' };
  }

  if (doc.endsWith('/')) {
    return { ok: false, reason: 'Document path must point to a file, not a directory' };
  }

  const segments = doc.split('/');
  for (const segment of segments) {
    if (segment.length === 0) {
      return { ok: false, reason: 'Document path contains empty path segments' };
    }
    if (segment === '..' || segment === '.') {
      return { ok: false, reason: 'Path traversal segments ("." or "..") are not allowed' };
    }
    if (segment.toLowerCase() === '.patbeam') {
      return { ok: false, reason: 'Access to internal ".patbeam" directory is not allowed' };
    }
  }

  return { ok: true, doc };
}

/**
 * Parse and strictly validate a `patbeam://open?...` link.
 */
export function parsePatbeamOpenUrl(rawUrl: string): ParsePatbeamOpenUrlResult {
  if (typeof rawUrl !== 'string') {
    return { ok: false, reason: 'URL must be a string' };
  }

  const trimmed = rawUrl.trim();
  if (!trimmed) {
    return { ok: false, reason: 'URL cannot be empty' };
  }

  if (hasControlChars(trimmed)) {
    return { ok: false, reason: 'URL contains invalid control characters' };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, reason: 'Malformed URL' };
  }

  if (parsed.protocol.toLowerCase() !== 'patbeam:') {
    return { ok: false, reason: `Expected "patbeam:" scheme, got "${parsed.protocol}"` };
  }

  if (parsed.hostname.toLowerCase() !== 'open') {
    return { ok: false, reason: `Unsupported patbeam action "${parsed.hostname || parsed.pathname}"` };
  }

  if (parsed.username || parsed.password || parsed.port) {
    return { ok: false, reason: 'Credentials and ports are not allowed in patbeam://open URLs' };
  }

  if (parsed.pathname !== '' && parsed.pathname !== '/') {
    return { ok: false, reason: 'Unexpected path component in patbeam://open URL' };
  }

  const params = parsed.searchParams;
  const rawDoc = params.get('doc');
  if (rawDoc === null) {
    return { ok: false, reason: 'Missing required "doc" parameter' };
  }

  const docResult = validateRelativeDocPath(rawDoc);
  if (!docResult.ok) {
    return docResult;
  }

  const target: PatbeamOpenTarget = { doc: docResult.doc };

  if (params.has('sha')) {
    const rawSha = (params.get('sha') ?? '').trim();
    if (!SHA_HEX_RE.test(rawSha)) {
      return { ok: false, reason: 'Invalid "sha" parameter: expected 7 to 64 hex characters' };
    }
    target.sha = rawSha.toLowerCase();
  }

  if (params.has('page')) {
    const rawPage = (params.get('page') ?? '').trim();
    if (!POSITIVE_INT_RE.test(rawPage)) {
      return { ok: false, reason: `Invalid page number: "${rawPage}"` };
    }
    const page = Number.parseInt(rawPage, 10);
    if (!Number.isSafeInteger(page) || page < 1 || page > MAX_PAGE_NUMBER) {
      return { ok: false, reason: `Page number out of range: "${rawPage}"` };
    }
    target.page = page;
  }

  if (params.has('quote')) {
    const rawQuote = params.get('quote') ?? '';
    if (hasControlChars(rawQuote)) {
      return { ok: false, reason: 'Quote parameter contains invalid control characters' };
    }
    if (rawQuote.length > MAX_QUOTE_LENGTH) {
      return { ok: false, reason: `Quote exceeds maximum length of ${MAX_QUOTE_LENGTH} characters` };
    }
    const trimmedQuote = rawQuote.trim();
    if (trimmedQuote.length > 0) {
      target.quote = trimmedQuote;
    }
  }

  if (params.has('para')) {
    const rawPara = (params.get('para') ?? '').trim();
    if (!PARA_ID_RE.test(rawPara)) {
      return { ok: false, reason: `Invalid paragraph identifier: "${rawPara}"` };
    }
    target.para = rawPara;
  }

  if (params.has('anchor')) {
    const rawAnchor = (params.get('anchor') ?? '').trim();
    if (!ANNOTATION_ID_RE.test(rawAnchor)) {
      return { ok: false, reason: `Invalid annotation identifier: "${rawAnchor}"` };
    }
    target.anchor = rawAnchor;
  }

  return { ok: true, target };
}

/**
 * Classify any URL emitted by an agent view (`AppBridge.openLink`).
 *
 * - Valid `patbeam://open?...` -> `{ kind: 'patbeam-open', target }`
 * - Valid `http:` / `https:` -> `{ kind: 'external-web', url }`
 * - Everything else (`javascript:`, `file:`, `data:`, malformed, invalid `patbeam://`) -> `{ kind: 'blocked', reason }`
 */
export function classifyAppLink(rawUrl: string): ClassifiedAppLink {
  if (typeof rawUrl !== 'string') {
    return { kind: 'blocked', reason: 'URL must be a string' };
  }

  const trimmed = rawUrl.trim();
  if (!trimmed) {
    return { kind: 'blocked', reason: 'URL cannot be empty' };
  }

  if (hasControlChars(trimmed)) {
    return { kind: 'blocked', reason: 'URL contains invalid control characters' };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { kind: 'blocked', reason: 'Invalid URL' };
  }

  const protocol = parsed.protocol.toLowerCase();

  if (protocol === 'patbeam:') {
    const result = parsePatbeamOpenUrl(trimmed);
    if (!result.ok) {
      return { kind: 'blocked', reason: result.reason };
    }
    return { kind: 'patbeam-open', target: result.target };
  }

  if (protocol === 'http:' || protocol === 'https:') {
    if (!parsed.hostname) {
      return { kind: 'blocked', reason: 'Web URL is missing a hostname' };
    }
    return { kind: 'external-web', url: parsed.toString() };
  }

  return { kind: 'blocked', reason: `Blocked URL scheme: ${protocol}` };
}

/**
 * Build a canonical `patbeam://open?...` URL from a validated target.
 */
export function buildPatbeamOpenUrl(target: PatbeamOpenTarget): string {
  const params = new URLSearchParams();
  params.set('doc', target.doc);
  if (target.sha !== undefined) {
    params.set('sha', target.sha);
  }
  if (target.page !== undefined) {
    params.set('page', String(target.page));
  }
  if (target.quote !== undefined) {
    params.set('quote', target.quote);
  }
  if (target.para !== undefined) {
    params.set('para', target.para);
  }
  if (target.anchor !== undefined) {
    params.set('anchor', target.anchor);
  }
  return `patbeam://open?${params.toString()}`;
}

export interface RouteAppLinkHandlers {
  onOpenPassage?: (target: PatbeamOpenTarget) => void | Promise<void>;
  onOpenExternal?: (url: string) => Promise<'opened' | 'blocked' | 'cancelled'>;
}

/**
 * Drop-in routing helper for `McpAppRenderer`'s `handleOpenLink` callback.
 */
export async function routeAppLink(
  rawUrl: string,
  handlers: RouteAppLinkHandlers
): Promise<{ status: 'success' | 'error'; message?: string }> {
  const classified = classifyAppLink(rawUrl);

  if (classified.kind === 'blocked') {
    return { status: 'error', message: classified.reason };
  }

  if (classified.kind === 'patbeam-open') {
    if (!handlers.onOpenPassage) {
      return { status: 'error', message: 'Passage navigation is not available in this context' };
    }
    await handlers.onOpenPassage(classified.target);
    return { status: 'success' };
  }

  if (!handlers.onOpenExternal) {
    return { status: 'error', message: 'External browser handler is not available' };
  }

  const result = await handlers.onOpenExternal(classified.url);
  if (result === 'opened') {
    return { status: 'success' };
  }
  return {
    status: 'error',
    message: result === 'cancelled' ? 'User cancelled' : 'Link blocked',
  };
}
