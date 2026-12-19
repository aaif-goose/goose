import { realpath } from 'node:fs/promises';
import path from 'node:path';

export interface PatbeamOpenLinkParams {
  readonly doc: string;
  readonly sha?: string;
  readonly page?: number;
  readonly quote?: string;
  readonly para?: string;
  readonly anchor?: string;
}

export interface ConfinedPathResult {
  readonly root: string;
  readonly relativePath: string;
  readonly absolutePath: string;
}

export interface ConfinedExistingFileResult extends ConfinedPathResult {
  readonly realPath: string;
}

const ANNOTATION_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;
const POSITIVE_INT_RE = /^[1-9]\d*$/;
const CONTROL_OR_SPACE_RE = /[\s\u0000-\u001f\u007f]/;
const CONTROL_CHARS_RE = /[\u0000-\u001f\u007f]/;

/**
 * Normalizes a document path relative to a matter folder root.
 * Rejects absolute paths, Windows drive letters, null bytes, `..` traversal,
 * and internal `.patbeam` metadata paths.
 */
export function normalizeSafeRelativePath(input: string): string {
  if (typeof input !== 'string') {
    throw new Error('Relative path must be a string');
  }

  const trimmed = input.trim();
  if (!trimmed) {
    throw new Error('Relative path must not be empty');
  }
  if (trimmed.includes('\0')) {
    throw new Error('Relative path must not contain null bytes');
  }

  const slashNormalized = trimmed.replace(/\\/g, '/');

  if (slashNormalized.startsWith('/') || /^[a-zA-Z]:/.test(slashNormalized)) {
    throw new Error(`Expected a relative path inside the matter folder, got absolute path: ${input}`);
  }

  const rawSegments = slashNormalized.split('/');
  const normalizedSegments: string[] = [];

  for (const segment of rawSegments) {
    if (!segment || segment === '.') {
      continue;
    }
    if (segment === '..') {
      throw new Error(`Path must not traverse outside the matter folder: ${input}`);
    }
    normalizedSegments.push(segment);
  }

  if (normalizedSegments.length === 0) {
    throw new Error(`Relative path must refer to a file inside the matter folder: ${input}`);
  }

  if (normalizedSegments[0].toLowerCase() === '.patbeam') {
    throw new Error(`Path must not access internal .patbeam metadata directly: ${input}`);
  }

  return normalizedSegments.join('/');
}

export function isSafeRelativePath(input: string): boolean {
  try {
    normalizeSafeRelativePath(input);
    return true;
  } catch {
    return false;
  }
}

/**
 * Validates an annotation ID before resolving `<matterRoot>/.patbeam/annotations/<id>.json`.
 * Rejects path separators, traversal segments (`..`), leading dots, and control chars.
 */
export function validateAnnotationId(id: string): string {
  if (typeof id !== 'string') {
    throw new Error('Annotation ID must be a string');
  }
  const trimmed = id.trim();
  if (!ANNOTATION_ID_RE.test(trimmed)) {
    throw new Error(`Invalid annotation ID: ${id}`);
  }
  return trimmed;
}

export function isSafeAnnotationId(id: string): boolean {
  try {
    validateAnnotationId(id);
    return true;
  } catch {
    return false;
  }
}

function looksAbsolute(value: string): boolean {
  return (
    path.isAbsolute(value) ||
    value.startsWith('/') ||
    value.startsWith('\\') ||
    /^[a-zA-Z]:/.test(value)
  );
}

/**
 * Strictly confines a file path (relative, or absolute within `rootDir`) inside `rootDir`.
 * Rejects `..` traversal, absolute paths escaping `rootDir`, and `.patbeam/` metadata reads.
 */
export function resolveConfinedPath(rootDir: string, targetPath: string): ConfinedPathResult {
  if (typeof rootDir !== 'string' || !rootDir.trim()) {
    throw new Error('Matter root directory must be a non-empty path');
  }
  if (typeof targetPath !== 'string' || !targetPath.trim()) {
    throw new Error('File path must be a non-empty string');
  }
  const trimmedTarget = targetPath.trim();
  if (trimmedTarget.includes('\0') || rootDir.includes('\0')) {
    throw new Error('Path must not contain null bytes');
  }

  const root = path.resolve(rootDir);

  if (looksAbsolute(trimmedTarget)) {
    const candidate = path.resolve(trimmedTarget);
    const rel = path.relative(root, candidate);
    if (!rel || rel === '.' || rel.startsWith('..') || path.isAbsolute(rel)) {
      throw new Error(`File path escapes the matter folder root: ${targetPath}`);
    }
    const relativePath = normalizeSafeRelativePath(rel);
    return {
      root,
      relativePath,
      absolutePath: path.resolve(root, relativePath),
    };
  }

  const relativePath = normalizeSafeRelativePath(trimmedTarget);
  const absolutePath = path.resolve(root, relativePath);
  const verifyRel = path.relative(root, absolutePath);
  if (!verifyRel || verifyRel === '.' || verifyRel.startsWith('..') || path.isAbsolute(verifyRel)) {
    throw new Error(`File path escapes the matter folder root: ${targetPath}`);
  }

  return {
    root,
    relativePath,
    absolutePath,
  };
}

/**
 * Confines an existing file inside `rootDir`, also verifying symlinks via `realpath`
 * so a symlink inside the matter folder cannot escape to read arbitrary host files.
 */
export async function resolveConfinedExistingFile(
  rootDir: string,
  targetPath: string
): Promise<ConfinedExistingFileResult> {
  const confined = resolveConfinedPath(rootDir, targetPath);
  const [rootReal, targetReal] = await Promise.all([
    realpath(confined.root),
    realpath(confined.absolutePath),
  ]);

  const realRel = path.relative(rootReal, targetReal);
  if (!realRel || realRel === '.' || realRel.startsWith('..') || path.isAbsolute(realRel)) {
    throw new Error(`Resolved file path escapes the matter folder root: ${targetPath}`);
  }
  // Also reject symlinks pointing into `.patbeam/`
  normalizeSafeRelativePath(realRel);

  return {
    ...confined,
    realPath: targetReal,
  };
}

/**
 * Encodes a query parameter value so spaces use `%20` and parentheses are escaped
 * (preventing premature termination of CommonMark `[label](patbeam://open?...)` links).
 */
function encodeQueryValue(value: string): string {
  return encodeURIComponent(value).replace(/\(/g, '%28').replace(/\)/g, '%29');
}

/**
 * Builds a canonical `patbeam://open?...` citation link for a document passage or annotation.
 */
export function buildPatbeamOpenLink(params: PatbeamOpenLinkParams): string {
  const safeDoc = normalizeSafeRelativePath(params.doc);
  const pairs: [string, string][] = [['doc', safeDoc]];

  if (params.sha !== undefined) {
    const sha = params.sha.trim();
    if (!sha || CONTROL_OR_SPACE_RE.test(sha)) {
      throw new Error(`Invalid sha parameter for patbeam://open link: ${params.sha}`);
    }
    pairs.push(['sha', sha]);
  }

  if (params.page !== undefined) {
    if (!Number.isInteger(params.page) || params.page < 1) {
      throw new Error(`Page must be a positive integer, got: ${params.page}`);
    }
    pairs.push(['page', String(params.page)]);
  }

  if (params.quote !== undefined) {
    const quote = params.quote.trim();
    if (quote.length > 0) {
      pairs.push(['quote', quote]);
    }
  }

  if (params.para !== undefined) {
    const para = params.para.trim();
    if (!para || CONTROL_CHARS_RE.test(para)) {
      throw new Error(`Invalid para parameter for patbeam://open link: ${params.para}`);
    }
    pairs.push(['para', para]);
  }

  if (params.anchor !== undefined) {
    const anchor = validateAnnotationId(params.anchor);
    pairs.push(['anchor', anchor]);
  }

  const query = pairs.map(([k, v]) => `${k}=${encodeQueryValue(v)}`).join('&');
  return `patbeam://open?${query}`;
}

/**
 * Parses and validates a `patbeam://open?...` link.
 * Returns `null` if the URL scheme, host, relative `doc` path, `page`, or `anchor` is invalid.
 */
export function parsePatbeamOpenLink(rawUrl: string): PatbeamOpenLinkParams | null {
  if (typeof rawUrl !== 'string') return null;
  const trimmed = rawUrl.trim();
  if (!trimmed) return null;

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }

  if (parsed.protocol !== 'patbeam:') return null;
  if (parsed.hostname !== 'open') return null;
  if (parsed.pathname !== '' && parsed.pathname !== '/') return null;

  const rawDoc = parsed.searchParams.get('doc');
  if (!rawDoc) return null;

  let doc: string;
  try {
    doc = normalizeSafeRelativePath(rawDoc);
  } catch {
    return null;
  }

  const result: {
    doc: string;
    sha?: string;
    page?: number;
    quote?: string;
    para?: string;
    anchor?: string;
  } = { doc };

  const rawSha = parsed.searchParams.get('sha');
  if (rawSha !== null) {
    const sha = rawSha.trim();
    if (!sha || CONTROL_OR_SPACE_RE.test(sha)) return null;
    result.sha = sha;
  }

  const rawPage = parsed.searchParams.get('page');
  if (rawPage !== null) {
    if (!POSITIVE_INT_RE.test(rawPage)) return null;
    const pageNum = Number(rawPage);
    if (!Number.isSafeInteger(pageNum) || pageNum < 1) return null;
    result.page = pageNum;
  }

  const rawQuote = parsed.searchParams.get('quote');
  if (rawQuote !== null) {
    const quote = rawQuote.trim();
    if (quote.length > 0) {
      result.quote = quote;
    }
  }

  const rawPara = parsed.searchParams.get('para');
  if (rawPara !== null) {
    const para = rawPara.trim();
    if (!para || CONTROL_CHARS_RE.test(para)) return null;
    result.para = para;
  }

  const rawAnchor = parsed.searchParams.get('anchor');
  if (rawAnchor !== null) {
    try {
      result.anchor = validateAnnotationId(rawAnchor);
    } catch {
      return null;
    }
  }

  return result;
}
