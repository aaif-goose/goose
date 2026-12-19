import crypto from 'node:crypto';
import fsSync from 'node:fs';
import fs from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod';
import { generateUlid, normalizeRelativePath } from '@patbeam/craft';
import { readJsonFile, writeJsonAtomic } from './atomicFile';
import { resolveConfinedMatterFile } from './matterFiles';
import { PATBEAM_DIR_NAME, getPatbeamDir } from './matterStore';
import type {
  AddAnnotationReplyPayload,
  CreateAnnotationPayload,
  MatterAnnotation,
  MatterAnnotationThreadEntry,
} from './types';

export const ANNOTATIONS_DIR_NAME = 'annotations';

const SAFE_ANNOTATION_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;

export function isSafeAnnotationId(id: string): boolean {
  if (typeof id !== 'string') {
    return false;
  }
  return SAFE_ANNOTATION_ID_RE.test(id.trim());
}

export function assertSafeAnnotationId(id: string): string {
  if (typeof id !== 'string') {
    throw new Error('Annotation ID must be a string');
  }
  const trimmed = id.trim();
  if (!SAFE_ANNOTATION_ID_RE.test(trimmed)) {
    throw new Error(`Invalid annotation ID: ${id}`);
  }
  return trimmed;
}

export function generateAnnotationId(nowMs?: number): string {
  return `a_${generateUlid(nowMs)}`;
}

export function normalizeAnnotationDocumentPath(relativePath: string): string {
  const normalized = normalizeRelativePath(relativePath);
  const firstSegment = normalized.split('/')[0];
  if (firstSegment.toLowerCase() === PATBEAM_DIR_NAME) {
    throw new Error(`Relative path must not reference internal .patbeam metadata: ${relativePath}`);
  }
  return normalized;
}

export function isSafeAnnotationDocumentPath(relativePath: string): boolean {
  try {
    normalizeAnnotationDocumentPath(relativePath);
    return true;
  } catch {
    return false;
  }
}

export function getAnnotationsDir(folderPath: string): string {
  return path.join(folderPath, PATBEAM_DIR_NAME, ANNOTATIONS_DIR_NAME);
}

export function getAnnotationFilePath(folderPath: string, id: string): string {
  const safeId = assertSafeAnnotationId(id);
  const annotationsDir = path.resolve(getAnnotationsDir(folderPath));
  const candidate = path.resolve(annotationsDir, `${safeId}.json`);
  if (path.dirname(candidate) !== annotationsDir) {
    throw new Error(`Invalid annotation ID: ${id}`);
  }
  return candidate;
}

/**
 * Schema matching `AnnotationFileSchema` in `packages/patbeam-mcp/src/pdf-passages.ts`
 * so `read_annotation(id)` validates every persisted annotation file cleanly.
 */
export const AnnotationAnchorSchema = z
  .object({
    kind: z.enum(['passage', 'region', 'figure', 'paragraph']).optional(),
    document: z
      .string()
      .refine((value) => isSafeAnnotationDocumentPath(value), {
        message: 'Anchor document must be a safe relative path inside the matter folder',
      })
      .transform((value) => normalizeAnnotationDocumentPath(value))
      .optional(),
    sha256: z.string().trim().min(1).optional(),
    page: z.number().int().positive().nullable().optional(),
    paraId: z.string().trim().min(1).nullable().optional(),
    quads: z.array(z.array(z.number())).optional(),
    charStart: z.number().int().nonnegative().optional(),
    charEnd: z.number().int().nonnegative().optional(),
    quote: z.string().optional(),
    prefix: z.string().optional(),
    suffix: z.string().optional(),
  })
  .passthrough();

export const AnnotationThreadEntrySchema = z
  .object({
    id: z.string().trim().min(1).optional(),
    author: z.string().trim().min(1),
    role: z.enum(['attorney', 'user', 'person', 'agent', 'assistant']).optional(),
    body: z.string().optional(),
    text: z.string().optional(),
    createdAt: z.string().trim().min(1),
  })
  .passthrough()
  .refine((entry) => typeof entry.body === 'string' || typeof entry.text === 'string', {
    message: 'Thread entry must contain either "body" or "text"',
  });

export const AnnotationFileSchema = z
  .object({
    id: z
      .string()
      .refine((value) => isSafeAnnotationId(value), {
        message: 'Annotation id must be a safe identifier',
      })
      .transform((value) => assertSafeAnnotationId(value)),
    document: z
      .string()
      .refine((value) => isSafeAnnotationDocumentPath(value), {
        message: 'Annotation document must be a safe relative path inside the matter folder',
      })
      .transform((value) => normalizeAnnotationDocumentPath(value)),
    sha256: z.string().trim().min(1).optional(),
    anchor: AnnotationAnchorSchema,
    thread: z.array(AnnotationThreadEntrySchema),
    state: z.enum(['open', 'resolved']),
    jobId: z.string().trim().min(1).optional(),
    createdAt: z.string().trim().min(1).optional(),
    updatedAt: z.string().trim().min(1).optional(),
    resolvedAt: z.string().trim().min(1).optional(),
    resolvedBy: z.string().trim().min(1).optional(),
  })
  .passthrough();

function buildThreadEntry(
  reply: AddAnnotationReplyPayload,
  createdAt: string
): MatterAnnotationThreadEntry {
  const author = reply.author.trim();
  if (!author) {
    throw new Error('Annotation reply author must not be empty');
  }
  const body = reply.body.trim();
  if (!body) {
    throw new Error('Annotation reply body must not be empty');
  }

  return AnnotationThreadEntrySchema.parse({
    id: `e_${generateUlid()}`,
    author,
    role: reply.role ?? 'attorney',
    body,
    createdAt,
  });
}

/**
 * Computes the SHA-256 hex digest of a confined file inside a matter folder using
 * streaming I/O so large PDFs never spike main-process memory.
 */
export async function computeMatterFileSha256(
  folderPath: string,
  relativePath: string
): Promise<string> {
  const { fileReal } = await resolveConfinedMatterFile(folderPath, relativePath);
  return new Promise<string>((resolve, reject) => {
    const hash = crypto.createHash('sha256');
    const stream = fsSync.createReadStream(fileReal);
    stream.on('data', (chunk) => {
      hash.update(chunk);
    });
    stream.on('error', (error) => {
      reject(error);
    });
    stream.on('end', () => {
      resolve(hash.digest('hex'));
    });
  });
}

/**
 * Manages `<matterFolder>/.patbeam/annotations/<id>.json` with atomic writes.
 * Never writes, moves, or deletes anything outside `<matterFolder>/.patbeam/annotations/`,
 * and never deletes annotation files or clears threads on resolve/reopen.
 */
export class AnnotationStore {
  public readonly folderPath: string;
  private readonly disposers = new Set<() => void>();

  constructor(folderPath: string) {
    if (!folderPath?.trim()) {
      throw new Error('Matter folder path is required');
    }
    this.folderPath = path.resolve(folderPath);
  }

  async listAnnotations(documentFilter?: string): Promise<MatterAnnotation[]> {
    const normalizedFilter =
      documentFilter !== undefined && documentFilter.trim().length > 0
        ? normalizeAnnotationDocumentPath(documentFilter)
        : undefined;

    const annotationsDir = getAnnotationsDir(this.folderPath);
    let entries: string[];
    try {
      entries = await fs.readdir(annotationsDir);
    } catch (error) {
      if ((error as { code?: string })?.code === 'ENOENT') {
        return [];
      }
      throw error;
    }

    const jsonFiles = entries.filter((name) => name.endsWith('.json') && !name.endsWith('.tmp'));
    const loaded = await Promise.all(
      jsonFiles.map((fileName) =>
        readJsonFile(path.join(annotationsDir, fileName), AnnotationFileSchema)
      )
    );

    return loaded
      .filter((annotation): annotation is MatterAnnotation => {
        if (annotation === null) {
          return false;
        }
        if (normalizedFilter && annotation.document !== normalizedFilter) {
          return false;
        }
        return true;
      })
      .sort(
        (a, b) => (a.createdAt ?? '').localeCompare(b.createdAt ?? '') || a.id.localeCompare(b.id)
      );
  }

  async getAnnotation(id: string): Promise<MatterAnnotation | null> {
    const filePath = getAnnotationFilePath(this.folderPath, id);
    return readJsonFile(filePath, AnnotationFileSchema);
  }

  async createAnnotation(input: CreateAnnotationPayload): Promise<MatterAnnotation> {
    const cleanDocument = normalizeAnnotationDocumentPath(input.document);
    const parsedAnchor = AnnotationAnchorSchema.parse(input.anchor);
    const trimmedSha = input.sha256?.trim() || undefined;
    const trimmedJobId = input.jobId?.trim() || undefined;
    const now = new Date().toISOString();

    const thread: MatterAnnotationThreadEntry[] = input.initialReply
      ? [buildThreadEntry(input.initialReply, now)]
      : [];

    const annotation: MatterAnnotation = AnnotationFileSchema.parse({
      id: generateAnnotationId(),
      document: cleanDocument,
      ...(trimmedSha ? { sha256: trimmedSha } : {}),
      anchor: {
        ...parsedAnchor,
        document: cleanDocument,
        ...(trimmedSha && !parsedAnchor.sha256 ? { sha256: trimmedSha } : {}),
      },
      thread,
      state: 'open',
      ...(trimmedJobId ? { jobId: trimmedJobId } : {}),
      createdAt: now,
      updatedAt: now,
    });

    await writeJsonAtomic(getAnnotationFilePath(this.folderPath, annotation.id), annotation);
    return annotation;
  }

  async addReply(id: string, reply: AddAnnotationReplyPayload): Promise<MatterAnnotation> {
    const existing = await this.requireAnnotation(id);
    const now = new Date().toISOString();
    const entry = buildThreadEntry(reply, now);

    const updated: MatterAnnotation = AnnotationFileSchema.parse({
      ...existing,
      thread: [...existing.thread, entry],
      updatedAt: now,
    });

    await writeJsonAtomic(getAnnotationFilePath(this.folderPath, updated.id), updated);
    return updated;
  }

  async resolveAnnotation(id: string, resolvedBy: string): Promise<MatterAnnotation> {
    const existing = await this.requireAnnotation(id);
    const trimmedBy = resolvedBy.trim();
    if (!trimmedBy) {
      throw new Error('resolvedBy must not be empty');
    }

    const now = new Date().toISOString();
    const updated: MatterAnnotation = AnnotationFileSchema.parse({
      ...existing,
      state: 'resolved',
      resolvedAt: now,
      resolvedBy: trimmedBy,
      updatedAt: now,
    });

    await writeJsonAtomic(getAnnotationFilePath(this.folderPath, updated.id), updated);
    return updated;
  }

  async reopenAnnotation(id: string): Promise<MatterAnnotation> {
    const existing = await this.requireAnnotation(id);
    const now = new Date().toISOString();
    const { resolvedAt: _resolvedAt, resolvedBy: _resolvedBy, ...rest } = existing;

    const updated: MatterAnnotation = AnnotationFileSchema.parse({
      ...rest,
      state: 'open',
      updatedAt: now,
    });

    await writeJsonAtomic(getAnnotationFilePath(this.folderPath, updated.id), updated);
    return updated;
  }

  /**
   * Watches `.patbeam/annotations/` (and `.patbeam/` for creation of `annotations/`)
   * so external annotation additions or replies (e.g. from a colleague or agent) refresh cleanly.
   */
  watch(onChange: (annotations: MatterAnnotation[]) => void, debounceMs = 60): () => void {
    let closed = false;
    let debounceTimer: ReturnType<typeof setTimeout> | null = null;
    let patbeamWatcher: fsSync.FSWatcher | null = null;
    let annotationsWatcher: fsSync.FSWatcher | null = null;

    const emitReload = async () => {
      if (closed) {
        return;
      }
      try {
        const annotations = await this.listAnnotations();
        if (!closed) {
          onChange(annotations);
        }
      } catch {
        // Ignore transient read errors during concurrent atomic renames
      }
    };

    const scheduleReload = () => {
      if (closed) {
        return;
      }
      if (debounceTimer) {
        clearTimeout(debounceTimer);
      }
      debounceTimer = setTimeout(() => {
        debounceTimer = null;
        void emitReload();
      }, debounceMs);
    };

    const ensureAnnotationsWatcher = () => {
      if (closed || annotationsWatcher) {
        return;
      }
      const annotationsDir = getAnnotationsDir(this.folderPath);
      if (!fsSync.existsSync(annotationsDir)) {
        return;
      }
      try {
        annotationsWatcher = fsSync.watch(annotationsDir, (_eventType, filename) => {
          if (typeof filename === 'string' && filename.endsWith('.tmp')) {
            return;
          }
          scheduleReload();
        });
        annotationsWatcher.on('error', () => {
          annotationsWatcher?.close();
          annotationsWatcher = null;
        });
      } catch {
        annotationsWatcher = null;
      }
    };

    const patbeamDir = getPatbeamDir(this.folderPath);
    if (fsSync.existsSync(patbeamDir)) {
      try {
        patbeamWatcher = fsSync.watch(patbeamDir, (_eventType, filename) => {
          const name = typeof filename === 'string' ? filename : null;
          if (name && name !== ANNOTATIONS_DIR_NAME) {
            return;
          }
          ensureAnnotationsWatcher();
          scheduleReload();
        });
        patbeamWatcher.on('error', () => {
          patbeamWatcher?.close();
          patbeamWatcher = null;
        });
      } catch {
        patbeamWatcher = null;
      }
    }

    ensureAnnotationsWatcher();

    const dispose = () => {
      if (closed) {
        return;
      }
      closed = true;
      if (debounceTimer) {
        clearTimeout(debounceTimer);
        debounceTimer = null;
      }
      patbeamWatcher?.close();
      patbeamWatcher = null;
      annotationsWatcher?.close();
      annotationsWatcher = null;
      this.disposers.delete(dispose);
    };

    this.disposers.add(dispose);
    return dispose;
  }

  dispose(): void {
    for (const dispose of [...this.disposers]) {
      dispose();
    }
    this.disposers.clear();
  }

  private async requireAnnotation(id: string): Promise<MatterAnnotation> {
    const annotation = await this.getAnnotation(id);
    if (!annotation) {
      throw new Error(`Annotation not found: ${id}`);
    }
    return annotation;
  }
}
