import crypto from 'node:crypto';
import fsSync from 'node:fs';
import fs from 'node:fs/promises';
import path from 'node:path';
import { Readable } from 'node:stream';
import { protocol, session, shell, type Session } from 'electron';
import mammoth from 'mammoth';
import { isSafeRelativePath, normalizeRelativePath } from '@patbeam/craft';
import type {
  MatterDocxHtmlResult,
  MatterFileEntry,
  MatterFileKind,
  MatterFilesChangedEvent,
  MatterOpenExternalResult,
} from './types';

export const MATTER_FILE_SCHEME = 'patbeam-file';

const MAX_SCAN_DEPTH = 6;
const MAX_LISTED_FILES = 2000;
const MAX_IPC_BYTES = 100 * 1024 * 1024;
const MAX_DOCX_BYTES = 50 * 1024 * 1024;
const MAX_TEXT_BYTES = 10 * 1024 * 1024;

const IGNORED_DIRS = new Set([
  '.patbeam',
  'node_modules',
  '.git',
  'target',
  'dist',
  'build',
  'out',
  'coverage',
  '.next',
  '.vite',
  '__pycache__',
  '.venv',
  'venv',
]);

const IGNORED_FILE_NAMES = new Set(['.ds_store', 'thumbs.db']);

const KIND_BY_EXTENSION: Record<string, MatterFileKind> = {
  '.pdf': 'pdf',
  '.docx': 'docx',
  '.md': 'markdown',
  '.markdown': 'markdown',
  '.txt': 'markdown',
  '.png': 'image',
  '.jpg': 'image',
  '.jpeg': 'image',
  '.webp': 'image',
  '.svg': 'image',
  '.gif': 'image',
};

const MIME_BY_EXTENSION: Record<string, string> = {
  '.pdf': 'application/pdf',
  '.docx': 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  '.md': 'text/markdown; charset=utf-8',
  '.markdown': 'text/markdown; charset=utf-8',
  '.txt': 'text/plain; charset=utf-8',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.webp': 'image/webp',
  '.svg': 'image/svg+xml',
  '.gif': 'image/gif',
  '.json': 'application/json; charset=utf-8',
};

/**
 * The CORS headers of each `patbeam-file://` answer. The renderer has a different origin
 * (`http://localhost:5173` in development, `file://` in a package), and it sends a `Range` header.
 * Where Chromium applies CORS to the scheme, these headers let the renderer read the answer and its
 * `Content-Range`. The access control is the folder token in the URL, not the origin.
 */
const CORS_HEADERS: Readonly<Record<string, string>> = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Methods': 'GET, HEAD, OPTIONS',
  'Access-Control-Allow-Headers': 'Range',
  'Access-Control-Expose-Headers': 'Accept-Ranges, Content-Range, Content-Length, Content-Type',
};

const authorizedTokenByRoot = new Map<string, string>();
const authorizedRootByToken = new Map<string, string>();
const registeredProtocolSessions = new WeakSet<Session>();
let defaultProtocolRegistered = false;

export function getMatterFileKind(filePath: string): MatterFileKind {
  const ext = path.extname(filePath).toLowerCase();
  return KIND_BY_EXTENSION[ext] ?? 'other';
}

export function getMatterMimeType(filePath: string): string {
  const ext = path.extname(filePath).toLowerCase();
  return MIME_BY_EXTENSION[ext] ?? 'application/octet-stream';
}

function isIgnoredEntryName(name: string): boolean {
  if (!name) return true;
  if (name.startsWith('~$')) return true;
  if (name.startsWith('.')) return true;
  if (IGNORED_FILE_NAMES.has(name.toLowerCase())) return true;
  return false;
}

function isInsidePatbeamRelative(relativePosixPath: string): boolean {
  const firstSegment = relativePosixPath.split('/')[0];
  return firstSegment.toLowerCase() === '.patbeam';
}

function isConfinedWithin(rootReal: string, candidateReal: string): string | null {
  const rel = path.relative(rootReal, candidateReal);
  if (!rel || rel.startsWith('..') || path.isAbsolute(rel)) {
    return null;
  }
  const posixRel = rel.split(path.sep).join('/');
  if (isInsidePatbeamRelative(posixRel)) {
    return null;
  }
  return posixRel;
}

function encodeRelativePathForUrl(relativePath: string): string {
  return relativePath
    .split('/')
    .map((segment) => encodeURIComponent(segment))
    .join('/');
}

/**
 * Registers `patbeam-file://` as a privileged standard streaming scheme.
 * MUST be called synchronously before `app.whenReady()`.
 */
export function registerMatterFileScheme(): void {
  protocol.registerSchemesAsPrivileged([
    {
      scheme: MATTER_FILE_SCHEME,
      privileges: {
        standard: true,
        secure: true,
        supportFetchAPI: true,
        corsEnabled: true,
        stream: true,
      },
    },
  ]);
}

/**
 * Authorizes a matter folder for `patbeam-file://` streaming and returns its opaque token
 * and base URL (`patbeam-file://<token>`).
 */
export async function authorizeMatterFolder(
  folderPath: string
): Promise<{ token: string; rootReal: string; baseUrl: string }> {
  if (!folderPath?.trim()) {
    throw new Error('Matter folder path is required');
  }
  const rootReal = await fs.realpath(path.resolve(folderPath));
  const stat = await fs.stat(rootReal);
  if (!stat.isDirectory()) {
    throw new Error('Matter folder path must be a directory');
  }

  let token = authorizedTokenByRoot.get(rootReal);
  if (!token) {
    token = crypto.randomBytes(16).toString('hex');
    authorizedTokenByRoot.set(rootReal, token);
    authorizedRootByToken.set(token, rootReal);
  }

  return {
    token,
    rootReal,
    baseUrl: `${MATTER_FILE_SCHEME}://${token}`,
  };
}

/**
 * Clears all authorized folders (intended for tests).
 */
export function clearAuthorizedMatterFolders(): void {
  authorizedTokenByRoot.clear();
  authorizedRootByToken.clear();
}

export interface ConfinedMatterFile {
  rootReal: string;
  fileReal: string;
  relativePath: string;
  stat: fsSync.Stats;
}

/**
 * Resolves a relative path strictly inside the matter folder using `realpath` confinement.
 * Rejects traversal (`..`), absolute paths, symlinks escaping the folder, and `.patbeam/`.
 */
export async function resolveConfinedMatterFile(
  folderPath: string,
  relativePath: string
): Promise<ConfinedMatterFile> {
  if (!folderPath?.trim() || !relativePath?.trim()) {
    throw new Error('Matter folder and relative file path are required');
  }

  if (!isSafeRelativePath(relativePath)) {
    throw new Error('Access denied: invalid relative matter file path');
  }

  const normalized = normalizeRelativePath(relativePath);
  if (isInsidePatbeamRelative(normalized)) {
    throw new Error('Access denied: internal matter metadata cannot be accessed as a document');
  }

  const rootReal = await fs.realpath(path.resolve(folderPath));
  const candidate = path.resolve(rootReal, ...normalized.split('/'));
  const fileReal = await fs.realpath(candidate);

  const confinedRel = isConfinedWithin(rootReal, fileReal);
  if (!confinedRel) {
    throw new Error('Access denied: file escapes the authorized matter folder');
  }

  const stat = await fs.stat(fileReal);
  if (!stat.isFile()) {
    throw new Error('Target path is not a regular file');
  }

  return { rootReal, fileReal, relativePath: confinedRel, stat };
}

export interface ParsedByteRange {
  start: number;
  end: number;
}

/**
 * Parses a single HTTP `Range: bytes=<start>-<end>` header per RFC 9110.
 * Returns `null` when the header is missing; returns `'invalid'` when malformed or unsatisfiable.
 */
export function parseByteRange(
  rangeHeader: string | null,
  fileSize: number
): ParsedByteRange | 'invalid' | null {
  if (rangeHeader === null) {
    return null;
  }
  const trimmed = rangeHeader.trim();
  if (!trimmed) {
    return null;
  }

  const match = /^bytes=([^,]+)$/i.exec(trimmed);
  if (!match) {
    return 'invalid';
  }

  const spec = match[1].trim();
  const dashIndex = spec.indexOf('-');
  if (dashIndex === -1 || spec.indexOf('-', dashIndex + 1) !== -1) {
    return 'invalid';
  }

  if (fileSize <= 0) {
    return 'invalid';
  }

  const startStr = spec.slice(0, dashIndex).trim();
  const endStr = spec.slice(dashIndex + 1).trim();

  if (startStr === '' && endStr === '') {
    return 'invalid';
  }

  // Suffix-byte-range-spec: bytes=-<length>
  if (startStr === '') {
    if (!/^\d+$/.test(endStr)) {
      return 'invalid';
    }
    const suffixLength = Number(endStr);
    if (!Number.isSafeInteger(suffixLength) || suffixLength <= 0) {
      return 'invalid';
    }
    const start = Math.max(0, fileSize - suffixLength);
    return { start, end: fileSize - 1 };
  }

  if (!/^\d+$/.test(startStr)) {
    return 'invalid';
  }
  const start = Number(startStr);
  if (!Number.isSafeInteger(start) || start < 0 || start >= fileSize) {
    return 'invalid';
  }

  // Open-ended range: bytes=<start>-
  if (endStr === '') {
    return { start, end: fileSize - 1 };
  }

  if (!/^\d+$/.test(endStr)) {
    return 'invalid';
  }
  const rawEnd = Number(endStr);
  if (!Number.isSafeInteger(rawEnd) || rawEnd < start) {
    return 'invalid';
  }

  return { start, end: Math.min(rawEnd, fileSize - 1) };
}

interface ParsedProtocolUrl {
  token: string;
  relativePath: string;
}

/**
 * Extracts and validates the folder token and relative path from a `patbeam-file://` URL.
 * Checks raw segments BEFORE `URL` dot-segment normalization so `/../` is always caught as 403.
 */
function parseProtocolUrl(rawUrl: string): ParsedProtocolUrl | null {
  const prefix = `${MATTER_FILE_SCHEME}://`;
  if (!rawUrl.toLowerCase().startsWith(prefix)) {
    return null;
  }

  const afterScheme = rawUrl.slice(prefix.length);
  const withoutFragment = afterScheme.split('#')[0];
  const withoutQuery = withoutFragment.split('?')[0];
  const slashIndex = withoutQuery.indexOf('/');
  if (slashIndex <= 0) {
    return null;
  }

  const token = withoutQuery.slice(0, slashIndex).toLowerCase();
  const rawPath = withoutQuery.slice(slashIndex + 1);
  if (!token || !rawPath) {
    return null;
  }

  const rawSegments = rawPath.split('/');
  const decodedSegments: string[] = [];

  for (const rawSegment of rawSegments) {
    if (!rawSegment || rawSegment === '.' || rawSegment === '..') {
      return null;
    }
    let decoded: string;
    try {
      decoded = decodeURIComponent(rawSegment);
    } catch {
      return null;
    }
    if (
      !decoded ||
      decoded === '.' ||
      decoded === '..' ||
      decoded.includes('/') ||
      decoded.includes('\\') ||
      decoded.includes('\0')
    ) {
      return null;
    }
    decodedSegments.push(decoded);
  }

  const relativePath = decodedSegments.join('/');
  if (!isSafeRelativePath(relativePath) || isInsidePatbeamRelative(relativePath)) {
    return null;
  }

  return { token, relativePath };
}

/**
 * Builds a Range-capable streaming HTTP Response (`200`, `206`, `416`) for a confined file on disk.
 */
export async function buildRangeFileResponse(
  filePath: string,
  request: globalThis.Request
): Promise<Response> {
  const method = request.method.toUpperCase();
  if (method !== 'GET' && method !== 'HEAD') {
    return new Response('Method Not Allowed', {
      status: 405,
      headers: { Allow: 'GET, HEAD, OPTIONS' },
    });
  }

  const stat = await fs.stat(filePath);
  if (!stat.isFile()) {
    return new Response('Forbidden', { status: 403 });
  }

  const fileSize = stat.size;
  const contentType = getMatterMimeType(filePath);
  const baseHeaders: Record<string, string> = {
    'Content-Type': contentType,
    'Accept-Ranges': 'bytes',
    'Cache-Control': 'no-store',
  };

  const rangeHeader = request.headers.get('range');
  const parsedRange = parseByteRange(rangeHeader, fileSize);

  if (parsedRange === 'invalid') {
    return new Response('Range Not Satisfiable', {
      status: 416,
      headers: {
        ...baseHeaders,
        'Content-Range': `bytes */${fileSize}`,
      },
    });
  }

  if (parsedRange !== null) {
    const { start, end } = parsedRange;
    const chunkLength = end - start + 1;
    const headers: Record<string, string> = {
      ...baseHeaders,
      'Content-Range': `bytes ${start}-${end}/${fileSize}`,
      'Content-Length': String(chunkLength),
    };

    if (method === 'HEAD') {
      return new Response(null, { status: 206, headers });
    }

    const nodeStream = fsSync.createReadStream(filePath, { start, end });
    const webStream = Readable.toWeb(nodeStream) as ReadableStream<Uint8Array>;
    return new Response(webStream, { status: 206, headers });
  }

  const headers: Record<string, string> = {
    ...baseHeaders,
    'Content-Length': String(fileSize),
  };

  if (method === 'HEAD') {
    return new Response(null, { status: 200, headers });
  }

  if (fileSize === 0) {
    return new Response(new Uint8Array(0), { status: 200, headers });
  }

  const nodeStream = fsSync.createReadStream(filePath);
  const webStream = Readable.toWeb(nodeStream) as ReadableStream<Uint8Array>;
  return new Response(webStream, { status: 200, headers });
}

/**
 * Handles an incoming `patbeam-file://` Request with strict `realpath` confinement and HTTP Range support.
 * Each answer has the CORS headers.
 */
export async function handleMatterFileRequest(request: globalThis.Request): Promise<Response> {
  const response = await answerMatterFileRequest(request);
  for (const [name, value] of Object.entries(CORS_HEADERS)) {
    response.headers.set(name, value);
  }
  return response;
}

async function answerMatterFileRequest(request: globalThis.Request): Promise<Response> {
  const parsed = parseProtocolUrl(request.url);
  if (!parsed) {
    return new Response('Forbidden', { status: 403 });
  }

  const authorizedRoot = authorizedRootByToken.get(parsed.token);
  if (!authorizedRoot) {
    return new Response('Forbidden', { status: 403 });
  }

  // A CORS preflight for an authorized folder. It reads no file.
  if (request.method.toUpperCase() === 'OPTIONS') {
    return new Response(null, { status: 204 });
  }

  const candidate = path.resolve(authorizedRoot, ...parsed.relativePath.split('/'));

  let fileReal: string;
  try {
    fileReal = await fs.realpath(candidate);
  } catch (error) {
    const code = (error as { code?: string })?.code;
    if (code === 'ENOENT' || code === 'ENOTDIR') {
      return new Response('Not Found', { status: 404 });
    }
    return new Response('Forbidden', { status: 403 });
  }

  if (!isConfinedWithin(authorizedRoot, fileReal)) {
    return new Response('Forbidden', { status: 403 });
  }

  try {
    return await buildRangeFileResponse(fileReal, request);
  } catch (error) {
    const code = (error as { code?: string })?.code;
    if (code === 'ENOENT') {
      return new Response('Not Found', { status: 404 });
    }
    return new Response('Internal Server Error', { status: 500 });
  }
}

/**
 * Registers the `patbeam-file://` protocol handler on Electron's default session and
 * any additional renderer sessions (e.g. `session.fromPartition('persist:goose')`).
 * Must be called after `app.whenReady()`.
 */
export function registerMatterFileProtocol(targetSessions?: Session[]): void {
  if (!defaultProtocolRegistered) {
    protocol.handle(MATTER_FILE_SCHEME, handleMatterFileRequest);
    defaultProtocolRegistered = true;
  }

  const sessions = targetSessions ?? [session.fromPartition('persist:goose')];
  for (const target of sessions) {
    if (!target || target === session.defaultSession || registeredProtocolSessions.has(target)) {
      continue;
    }
    target.protocol.handle(MATTER_FILE_SCHEME, handleMatterFileRequest);
    registeredProtocolSessions.add(target);
  }
}

/**
 * Lists files inside a matter folder recursively (up to sensible depth),
 * ignoring `.patbeam`, `node_modules`, `.git`, `~$*`, `.DS_Store`, and hidden entries.
 */
export async function listMatterFiles(folderPath: string): Promise<MatterFileEntry[]> {
  if (!folderPath?.trim()) {
    return [];
  }

  let rootReal: string;
  try {
    rootReal = await fs.realpath(path.resolve(folderPath));
  } catch {
    return [];
  }

  const results: MatterFileEntry[] = [];
  const visitedDirs = new Set<string>([rootReal]);

  async function scanDir(currentDir: string, depth: number): Promise<void> {
    if (results.length >= MAX_LISTED_FILES || depth > MAX_SCAN_DEPTH) {
      return;
    }

    let entries: fsSync.Dirent[];
    try {
      entries = await fs.readdir(currentDir, { withFileTypes: true });
    } catch {
      return;
    }

    for (const entry of entries) {
      if (results.length >= MAX_LISTED_FILES) {
        break;
      }
      if (isIgnoredEntryName(entry.name)) {
        continue;
      }

      const fullPath = path.join(currentDir, entry.name);

      if (entry.isDirectory()) {
        if (IGNORED_DIRS.has(entry.name)) {
          continue;
        }
        if (depth < MAX_SCAN_DEPTH) {
          try {
            const realDir = await fs.realpath(fullPath);
            if (!isConfinedWithin(rootReal, realDir) || visitedDirs.has(realDir)) {
              continue;
            }
            visitedDirs.add(realDir);
            await scanDir(realDir, depth + 1);
          } catch {
            // Skip unreadable directories
          }
        }
        continue;
      }

      if (!entry.isFile() && !entry.isSymbolicLink()) {
        continue;
      }

      try {
        const realPath = await fs.realpath(fullPath);
        const confinedRel = isConfinedWithin(rootReal, realPath);
        if (!confinedRel) {
          continue;
        }
        const stat = await fs.stat(realPath);
        if (stat.isDirectory()) {
          if (depth < MAX_SCAN_DEPTH && !IGNORED_DIRS.has(entry.name) && !visitedDirs.has(realPath)) {
            visitedDirs.add(realPath);
            await scanDir(realPath, depth + 1);
          }
          continue;
        }
        if (!stat.isFile()) {
          continue;
        }

        const rel = path.relative(rootReal, fullPath).split(path.sep).join('/');
        if (isInsidePatbeamRelative(rel)) {
          continue;
        }

        results.push({
          path: rel,
          name: entry.name,
          kind: getMatterFileKind(entry.name),
          sizeBytes: stat.size,
          mtimeMs: stat.mtimeMs,
        });
      } catch {
        // Skip broken symlinks or unreadable entries
      }
    }
  }

  await scanDir(rootReal, 0);

  results.sort((a, b) => a.path.localeCompare(b.path, undefined, { sensitivity: 'base' }));
  return results;
}

/**
 * Authorizes the matter folder and returns the `patbeam-file://` streaming URL for a relative file.
 */
export async function getMatterFileUrl(
  folderPath: string,
  relativePath: string
): Promise<string> {
  if (!isSafeRelativePath(relativePath)) {
    throw new Error('Access denied: invalid relative matter file path');
  }
  const normalized = normalizeRelativePath(relativePath);
  if (isInsidePatbeamRelative(normalized)) {
    throw new Error('Access denied: internal matter metadata cannot be served');
  }
  const { baseUrl } = await authorizeMatterFolder(folderPath);
  return `${baseUrl}/${encodeRelativePathForUrl(normalized)}`;
}

/**
 * Confined raw binary read returning a `Uint8Array` (no base64 bloat).
 */
export async function readMatterFileBytes(
  folderPath: string,
  relativePath: string
): Promise<Uint8Array> {
  const { fileReal, stat } = await resolveConfinedMatterFile(folderPath, relativePath);
  if (stat.size > MAX_IPC_BYTES) {
    throw new Error(
      `File is too large to read into memory (${Math.round(stat.size / (1024 * 1024))} MB)`
    );
  }
  const buffer = await fs.readFile(fileReal);
  return new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
}

/**
 * Confined Word (.docx) conversion to HTML in the main process via mammoth.
 */
export async function readMatterDocxHtml(
  folderPath: string,
  relativePath: string
): Promise<MatterDocxHtmlResult> {
  const { fileReal, stat } = await resolveConfinedMatterFile(folderPath, relativePath);
  if (path.extname(fileReal).toLowerCase() !== '.docx') {
    throw new Error('Target file is not a Word (.docx) document');
  }
  if (stat.size > MAX_DOCX_BYTES) {
    throw new Error(
      `Word document is too large to preview inline (${Math.round(stat.size / (1024 * 1024))} MB)`
    );
  }
  const buffer = await fs.readFile(fileReal);
  const result = await mammoth.convertToHtml({ buffer });
  return {
    html: result.value,
    warnings: result.messages.map((message) => message.message),
  };
}

/**
 * Confined UTF-8 text read for Markdown and plain text files.
 */
export async function readMatterTextFile(
  folderPath: string,
  relativePath: string
): Promise<string> {
  const { fileReal, stat } = await resolveConfinedMatterFile(folderPath, relativePath);
  if (stat.size > MAX_TEXT_BYTES) {
    throw new Error(
      `Text file is too large to preview inline (${Math.round(stat.size / (1024 * 1024))} MB)`
    );
  }
  return fs.readFile(fileReal, 'utf8');
}

/**
 * Confined external app launch (e.g. "Open in Word") via `shell.openPath`.
 * Strictly verifies the file resides inside the matter folder before opening.
 */
export async function openMatterFileExternal(
  folderPath: string,
  relativePath: string
): Promise<MatterOpenExternalResult> {
  try {
    const { fileReal } = await resolveConfinedMatterFile(folderPath, relativePath);
    const errorMessage = await shell.openPath(fileReal);
    return errorMessage ? { ok: false, error: errorMessage } : { ok: true };
  } catch (error) {
    return {
      ok: false,
      error: error instanceof Error ? error.message : 'Unable to open document externally',
    };
  }
}

function shouldIgnoreWatchFilename(filename: string | null): boolean {
  if (!filename) {
    return false;
  }
  const posix = filename.split(path.sep).join('/');
  const segments = posix.split('/').filter(Boolean);
  if (segments.length === 0) {
    return true;
  }
  for (const segment of segments) {
    if (IGNORED_DIRS.has(segment)) {
      return true;
    }
    if (segment.startsWith('.')) {
      return true;
    }
  }
  const leaf = segments[segments.length - 1];
  if (leaf.startsWith('~$') || leaf.endsWith('.tmp') || IGNORED_FILE_NAMES.has(leaf.toLowerCase())) {
    return true;
  }
  return false;
}

export function buildMtimeMap(files: readonly MatterFileEntry[]): Record<string, number> {
  const map: Record<string, number> = {};
  for (const file of files) {
    map[file.path] = file.mtimeMs;
  }
  return map;
}

/**
 * Watches a matter folder for file additions, deletions, and modifications (e.g. saves in Word)
 * and emits debounced snapshots of the file list and `mtimeMs` map.
 */
export function watchMatterFiles(
  folderPath: string,
  onChange: (event: MatterFilesChangedEvent) => void,
  debounceMs = 150
): () => void {
  const resolvedFolder = path.resolve(folderPath);
  let closed = false;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  let watcher: fsSync.FSWatcher | null = null;

  const emitSnapshot = async () => {
    if (closed) {
      return;
    }
    try {
      const files = await listMatterFiles(resolvedFolder);
      if (closed) {
        return;
      }
      onChange({
        folderPath: resolvedFolder,
        files,
        mtimeByPath: buildMtimeMap(files),
      });
    } catch {
      // Ignore transient filesystem errors while external apps save atomically
    }
  };

  const scheduleEmit = () => {
    if (closed) {
      return;
    }
    if (debounceTimer) {
      clearTimeout(debounceTimer);
    }
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      void emitSnapshot();
    }, debounceMs);
  };

  const onFsEvent = (_eventType: string, filename: string | Buffer | null) => {
    const name = typeof filename === 'string' ? filename : filename?.toString('utf8') ?? null;
    if (shouldIgnoreWatchFilename(name)) {
      return;
    }
    scheduleEmit();
  };

  try {
    watcher = fsSync.watch(resolvedFolder, { recursive: true }, onFsEvent);
  } catch {
    try {
      watcher = fsSync.watch(resolvedFolder, onFsEvent);
    } catch {
      watcher = null;
    }
  }

  watcher?.on('error', () => {
    watcher?.close();
    watcher = null;
  });

  return () => {
    if (closed) {
      return;
    }
    closed = true;
    if (debounceTimer) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    watcher?.close();
    watcher = null;
  };
}
