import fs from 'node:fs/promises';
import path from 'node:path';
import os from 'node:os';
import mammoth from 'mammoth';

export type WorkspaceDocumentKind = 'docx' | 'pdf' | 'markdown' | 'text' | 'html' | 'image';

export interface WorkspaceDocumentSummary {
  path: string;
  relativePath: string;
  name: string;
  ext: string;
  kind: WorkspaceDocumentKind;
  size: number;
  mtimeMs: number;
}

export interface WorkspaceDocumentContent extends WorkspaceDocumentSummary {
  html?: string;
  text?: string;
  base64?: string;
  dataUrl?: string;
  warnings?: string[];
}

const ALLOWED_EXTENSIONS: Record<string, WorkspaceDocumentKind> = {
  '.docx': 'docx',
  '.pdf': 'pdf',
  '.md': 'markdown',
  '.markdown': 'markdown',
  '.txt': 'text',
  '.html': 'html',
  '.htm': 'html',
  '.png': 'image',
  '.jpg': 'image',
  '.jpeg': 'image',
  '.svg': 'image',
  '.webp': 'image',
};

const IMAGE_MIME_TYPES: Record<string, string> = {
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.svg': 'image/svg+xml',
  '.webp': 'image/webp',
};

const IGNORED_DIRS = new Set([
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

const MAX_DOCUMENT_BYTES = 25 * 1024 * 1024;
const MAX_LISTED_FILES = 200;
const MAX_SCAN_DEPTH = 2;

function expandTildePath(inputPath: string): string {
  if (!inputPath) return inputPath;
  if (inputPath === '~') return os.homedir();
  if (inputPath.startsWith('~/') || inputPath.startsWith('~\\')) {
    return path.join(os.homedir(), inputPath.slice(2));
  }
  return inputPath;
}

export function getDocumentKind(filePath: string): WorkspaceDocumentKind | null {
  const ext = path.extname(filePath).toLowerCase();
  return ALLOWED_EXTENSIONS[ext] ?? null;
}

export async function resolveScopedDocumentPath(
  dirPath: string,
  filePath: string
): Promise<{ rootReal: string; fileReal: string; relativePath: string }> {
  if (!dirPath || !filePath) {
    throw new Error('Workspace directory and file path are required');
  }

  const expandedDir = path.resolve(expandTildePath(dirPath));
  const rootReal = await fs.realpath(expandedDir);

  const expandedFile = expandTildePath(filePath);
  const candidate = path.isAbsolute(expandedFile)
    ? path.resolve(expandedFile)
    : path.resolve(rootReal, expandedFile);

  const fileReal = await fs.realpath(candidate);
  const rel = path.relative(rootReal, fileReal);

  if (rel.startsWith('..') || path.isAbsolute(rel)) {
    throw new Error('Access denied: document must be inside the active workspace directory');
  }

  const kind = getDocumentKind(fileReal);
  if (!kind) {
    throw new Error(`Unsupported document type: ${path.extname(fileReal) || 'unknown'}`);
  }

  return { rootReal, fileReal, relativePath: rel.split(path.sep).join('/') };
}

export async function listWorkspaceDocuments(dirPath: string): Promise<WorkspaceDocumentSummary[]> {
  if (!dirPath) return [];

  let rootReal: string;
  try {
    rootReal = await fs.realpath(path.resolve(expandTildePath(dirPath)));
  } catch {
    return [];
  }

  const results: WorkspaceDocumentSummary[] = [];

  async function scanDir(currentDir: string, depth: number): Promise<void> {
    if (results.length >= MAX_LISTED_FILES || depth > MAX_SCAN_DEPTH) return;

    let entries;
    try {
      entries = await fs.readdir(currentDir, { withFileTypes: true });
    } catch {
      return;
    }

    for (const entry of entries) {
      if (results.length >= MAX_LISTED_FILES) break;
      if (entry.name.startsWith('.')) continue;

      const fullPath = path.join(currentDir, entry.name);

      if (entry.isDirectory()) {
        if (IGNORED_DIRS.has(entry.name)) continue;
        if (depth < MAX_SCAN_DEPTH) {
          await scanDir(fullPath, depth + 1);
        }
        continue;
      }

      if (!entry.isFile()) continue;

      const kind = getDocumentKind(entry.name);
      if (!kind) continue;

      try {
        const stat = await fs.stat(fullPath);
        const rel = path.relative(rootReal, fullPath).split(path.sep).join('/');
        results.push({
          path: fullPath,
          relativePath: rel,
          name: entry.name,
          ext: path.extname(entry.name).toLowerCase(),
          kind,
          size: stat.size,
          mtimeMs: stat.mtimeMs,
        });
      } catch {
        // Skip unreadable files
      }
    }
  }

  await scanDir(rootReal, 0);

  results.sort((a, b) => b.mtimeMs - a.mtimeMs);
  return results;
}

export async function readWorkspaceDocument(
  dirPath: string,
  filePath: string
): Promise<WorkspaceDocumentContent> {
  const { fileReal, relativePath } = await resolveScopedDocumentPath(dirPath, filePath);
  const stat = await fs.stat(fileReal);

  if (!stat.isFile()) {
    throw new Error('Target path is not a file');
  }
  if (stat.size > MAX_DOCUMENT_BYTES) {
    throw new Error(
      `Document is too large to preview inline (${Math.round(stat.size / (1024 * 1024))} MB). Open it externally instead.`
    );
  }

  const ext = path.extname(fileReal).toLowerCase();
  const kind = ALLOWED_EXTENSIONS[ext];
  const base: WorkspaceDocumentSummary = {
    path: fileReal,
    relativePath,
    name: path.basename(fileReal),
    ext,
    kind,
    size: stat.size,
    mtimeMs: stat.mtimeMs,
  };

  if (kind === 'docx') {
    const buffer = await fs.readFile(fileReal);
    const result = await mammoth.convertToHtml({ buffer });
    return {
      ...base,
      html: result.value,
      warnings: result.messages.map((m) => m.message),
    };
  }

  if (kind === 'pdf') {
    const buffer = await fs.readFile(fileReal);
    return {
      ...base,
      base64: buffer.toString('base64'),
    };
  }

  if (kind === 'image') {
    const buffer = await fs.readFile(fileReal);
    const mime = IMAGE_MIME_TYPES[ext] ?? 'application/octet-stream';
    return {
      ...base,
      dataUrl: `data:${mime};base64,${buffer.toString('base64')}`,
    };
  }

  const text = await fs.readFile(fileReal, 'utf8');
  if (kind === 'html') {
    return { ...base, html: text };
  }
  return { ...base, text };
}
