import crypto from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { z } from 'zod';
import {
  AnnotationStore,
  computeMatterFileSha256,
  getAnnotationFilePath,
  getAnnotationsDir,
} from './annotationStore';
import type { MatterAnnotation } from './types';

/**
 * Exact mirror of `AnnotationFileSchema` from `packages/patbeam-mcp/src/pdf-passages.ts`
 * so tests verify that every JSON persisted by `AnnotationStore` is accepted by `read_annotation(id)`.
 */
const MCP_SAFE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;

function isMcpSafeRelativePath(input: string): boolean {
  const trimmed = input.trim();
  if (!trimmed || trimmed.includes('\0')) return false;
  const slashNormalized = trimmed.replace(/\\/g, '/');
  if (slashNormalized.startsWith('/') || /^[a-zA-Z]:/.test(slashNormalized)) return false;
  const segments: string[] = [];
  for (const segment of slashNormalized.split('/')) {
    if (!segment || segment === '.') continue;
    if (segment === '..') return false;
    segments.push(segment);
  }
  if (segments.length === 0) return false;
  if (segments[0].toLowerCase() === '.patbeam') return false;
  return true;
}

const McpReadAnnotationSchema = z
  .object({
    id: z.string().refine((value) => MCP_SAFE_ID_RE.test(value.trim())),
    document: z.string().refine((value) => isMcpSafeRelativePath(value)),
    sha256: z.string().trim().min(1).optional(),
    anchor: z
      .object({
        kind: z.enum(['passage', 'region', 'figure', 'paragraph']).optional(),
        document: z
          .string()
          .refine((value) => isMcpSafeRelativePath(value))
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
      .passthrough(),
    thread: z.array(
      z
        .object({
          id: z.string().trim().min(1).optional(),
          author: z.string().trim().min(1),
          role: z.enum(['attorney', 'user', 'person', 'agent', 'assistant']).optional(),
          body: z.string().optional(),
          text: z.string().optional(),
          createdAt: z.string().trim().min(1),
        })
        .passthrough()
        .refine((entry) => typeof entry.body === 'string' || typeof entry.text === 'string')
    ),
    state: z.enum(['open', 'resolved']),
    jobId: z.string().trim().min(1).optional(),
    createdAt: z.string().trim().min(1).optional(),
    updatedAt: z.string().trim().min(1).optional(),
    resolvedAt: z.string().trim().min(1).optional(),
    resolvedBy: z.string().trim().min(1).optional(),
  })
  .passthrough();

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function listAllRelativePaths(rootDir: string, baseDir = rootDir): Promise<string[]> {
  const entries = await fs.readdir(baseDir, { withFileTypes: true });
  const results: string[] = [];

  for (const entry of entries) {
    const full = path.join(baseDir, entry.name);
    const rel = path.relative(rootDir, full).replace(/\\/g, '/');
    if (entry.isDirectory()) {
      results.push(...(await listAllRelativePaths(rootDir, full)));
    } else {
      results.push(rel);
    }
  }

  return results.sort();
}

function createSeededRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state * 1664525 + 1013904223) >>> 0;
    return state / 0x100000000;
  };
}

interface ExpectedAnnotationModel {
  id: string;
  document: string;
  state: 'open' | 'resolved';
  messages: Array<{ author: string; role: string; body: string }>;
}

function assertAnnotationInvariants(
  actualList: MatterAnnotation[],
  modelById: Map<string, ExpectedAnnotationModel>,
  seenIds: Set<string>,
  allDiskFiles: string[],
  expectedAttorneyFiles: string[]
): void {
  const actualById = new Map(actualList.map((annotation) => [annotation.id, annotation]));

  // Invariant 1: Annotation ID set NEVER shrinks
  for (const id of seenIds) {
    expect(actualById.has(id)).toBe(true);
  }
  expect(actualById.size).toBe(modelById.size);

  // Invariant 2: Every thread keeps every message in exact order & state matches
  for (const [id, expected] of modelById.entries()) {
    const actual = actualById.get(id);
    expect(actual).toBeDefined();
    expect(actual?.document).toBe(expected.document);
    expect(actual?.state).toBe(expected.state);
    expect(
      actual?.thread.map((entry) => ({
        author: entry.author,
        role: entry.role,
        body: entry.body,
      }))
    ).toEqual(expected.messages);
  }

  // Invariant 3: Matter folder outside `.patbeam/` stays untouched, no stray `.tmp` files
  const outsidePatbeam = allDiskFiles.filter((file) => !file.startsWith('.patbeam/'));
  expect(outsidePatbeam).toEqual([...expectedAttorneyFiles].sort());
  expect(allDiskFiles.filter((file) => file.endsWith('.tmp'))).toEqual([]);
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await fs.rm(dir, { recursive: true, force: true });
  }
});

describe('AnnotationStore invariants, schema compatibility, and confinement', () => {
  it('preserves non-shrinking IDs, thread message order, and folder cleanliness across 100 random ops (with calibration)', async () => {
    const matterDir = await makeTempDir('patbeam-annotations-seq-');
    const attorneyFixtures: Record<string, string> = {
      'D1_WO2016041573A1.pdf': '%PDF-1.7 prior art D1 bytes',
      'D2_EP3112233A1.pdf': '%PDF-1.7 prior art D2 bytes',
      'claims/ClaimSet_v1.docx': 'PK\x03\x04claims-document-content',
    };

    for (const [relPath, content] of Object.entries(attorneyFixtures)) {
      const fullPath = path.join(matterDir, relPath);
      await fs.mkdir(path.dirname(fullPath), { recursive: true });
      await fs.writeFile(fullPath, content, 'utf8');
    }

    const expectedAttorneyFiles = Object.keys(attorneyFixtures).sort();
    const docPool = expectedAttorneyFiles;
    const shaByDoc = new Map<string, string>();
    for (const doc of docPool) {
      shaByDoc.set(doc, await computeMatterFileSha256(matterDir, doc));
    }

    const store = new AnnotationStore(matterDir);
    const rng = createSeededRng(20261219);
    const modelById = new Map<string, ExpectedAnnotationModel>();
    const seenIds = new Set<string>();
    const idList: string[] = [];

    // 100 randomized create / reply / resolve / reopen operations
    for (let step = 0; step < 100; step++) {
      const action = idList.length === 0 ? 0 : Math.floor(rng() * 4);

      if (action === 0) {
        const doc = docPool[Math.floor(rng() * docPool.length)];
        const author = step % 2 === 0 ? 'Dr. Ada Lovelace' : 'PatBeam Agent';
        const role = step % 2 === 0 ? ('attorney' as const) : ('agent' as const);
        const body = `Initial note for step ${step}`;
        const page = 1 + Math.floor(rng() * 12);

        const created = await store.createAnnotation({
          document: doc,
          sha256: shaByDoc.get(doc),
          anchor: {
            kind: step % 3 === 0 ? 'figure' : 'passage',
            page,
            quads: [[12.5, 40.25, 180.5, 14.0]],
            quote: step % 3 === 0 ? undefined : `Disclosed sensor assembly (${step})`,
            prefix: 'As shown in Fig. 2, ',
            suffix: ' operates at 100 kHz.',
          },
          initialReply: { author, role, body },
          jobId: '01ARZ3NDEKTSV4RRFFQ69G5FAV',
        });

        expect(created.id).toMatch(/^a_[0-9A-HJKMNP-TV-Z]{26}$/);
        expect(seenIds.has(created.id)).toBe(false);
        seenIds.add(created.id);
        idList.push(created.id);
        modelById.set(created.id, {
          id: created.id,
          document: doc,
          state: 'open',
          messages: [{ author, role, body }],
        });
      } else if (action === 1) {
        const targetId = idList[Math.floor(rng() * idList.length)];
        const author = step % 3 === 0 ? 'PatBeam Agent' : 'Colleague B';
        const role = step % 3 === 0 ? ('agent' as const) : ('attorney' as const);
        const body = `Reply #${step} on ${targetId}`;

        await store.addReply(targetId, { author, role, body });
        modelById.get(targetId)!.messages.push({ author, role, body });
      } else if (action === 2) {
        const targetId = idList[Math.floor(rng() * idList.length)];
        const resolved = await store.resolveAnnotation(targetId, 'Dr. Ada Lovelace');
        expect(resolved.state).toBe('resolved');
        expect(resolved.resolvedAt).toBeTruthy();
        expect(resolved.resolvedBy).toBe('Dr. Ada Lovelace');
        modelById.get(targetId)!.state = 'resolved';
      } else {
        const targetId = idList[Math.floor(rng() * idList.length)];
        const reopened = await store.reopenAnnotation(targetId);
        expect(reopened.state).toBe('open');
        expect(reopened.resolvedAt).toBeUndefined();
        expect(reopened.resolvedBy).toBeUndefined();
        modelById.get(targetId)!.state = 'open';
      }
    }

    const finalList = await store.listAnnotations();
    const allDiskFiles = await listAllRelativePaths(matterDir);

    assertAnnotationInvariants(finalList, modelById, seenIds, allDiskFiles, expectedAttorneyFiles);

    // Every single persisted JSON file must validate cleanly against patbeam-mcp's read_annotation schema
    const annotationDir = getAnnotationsDir(matterDir);
    const jsonFiles = (await fs.readdir(annotationDir)).filter((name) => name.endsWith('.json'));
    expect(jsonFiles.length).toBe(seenIds.size);

    for (const fileName of jsonFiles) {
      const raw = await fs.readFile(path.join(annotationDir, fileName), 'utf8');
      const parsed: unknown = JSON.parse(raw);
      const result = McpReadAnnotationSchema.safeParse(parsed);
      expect(result.success).toBe(true);
      if (result.success) {
        expect(`${result.data.id}.json`).toBe(fileName);
      }
    }

    // Verify document filtering works accurately
    const d1Only = await store.listAnnotations('D1_WO2016041573A1.pdf');
    expect(d1Only.every((a) => a.document === 'D1_WO2016041573A1.pdf')).toBe(true);
    expect(d1Only.length).toBe(
      [...modelById.values()].filter((m) => m.document === 'D1_WO2016041573A1.pdf').length
    );

    // Attorney files must remain byte-for-byte untouched
    for (const [relPath, content] of Object.entries(attorneyFixtures)) {
      const diskContent = await fs.readFile(path.join(matterDir, relPath), 'utf8');
      expect(diskContent).toBe(content);
    }

    // Calibration: a buggy resolve that deletes the annotation file MUST fail the invariant check
    const victimId = idList[0];
    await fs.unlink(getAnnotationFilePath(matterDir, victimId));
    const afterBuggyDelete = await store.listAnnotations();
    const filesAfterBuggyDelete = await listAllRelativePaths(matterDir);
    expect(() =>
      assertAnnotationInvariants(
        afterBuggyDelete,
        modelById,
        seenIds,
        filesAfterBuggyDelete,
        expectedAttorneyFiles
      )
    ).toThrow();
  });

  it('rejects unsafe annotation IDs and traversal document paths across all operations', async () => {
    const matterDir = await makeTempDir('patbeam-annotations-security-');
    await fs.writeFile(path.join(matterDir, 'D1.pdf'), '%PDF-1.7 ok', 'utf8');
    const store = new AnnotationStore(matterDir);

    const badIds = [
      '../matter',
      '../../etc/passwd',
      '.hidden',
      'a/b',
      'a\\b',
      '',
      '   ',
      'id with spaces',
      'id\0null',
    ];

    for (const badId of badIds) {
      expect(() => getAnnotationFilePath(matterDir, badId)).toThrow();
      await expect(store.getAnnotation(badId)).rejects.toThrow();
      await expect(
        store.addReply(badId, { author: 'Ada', role: 'attorney', body: 'hi' })
      ).rejects.toThrow();
      await expect(store.resolveAnnotation(badId, 'Ada')).rejects.toThrow();
      await expect(store.reopenAnnotation(badId)).rejects.toThrow();
    }

    const badDocs = [
      '../matter.json',
      '../../etc/passwd',
      '/etc/passwd',
      'C:\\Windows\\win.ini',
      '.patbeam/matter.json',
      '.PATBEAM/annotations/a_1.json',
      'sub/../../outside.pdf',
      '',
    ];

    for (const badDoc of badDocs) {
      await expect(
        store.createAnnotation({
          document: badDoc,
          anchor: { kind: 'passage', page: 1, quads: [[1, 2, 3, 4]], quote: 'test' },
        })
      ).rejects.toThrow();
      if (badDoc.trim().length > 0) {
        await expect(store.listAnnotations(badDoc)).rejects.toThrow();
      }
      await expect(computeMatterFileSha256(matterDir, badDoc)).rejects.toThrow();
    }

    // Anchor document traversal must also be rejected even if top-level document is safe
    await expect(
      store.createAnnotation({
        document: 'D1.pdf',
        anchor: {
          kind: 'passage',
          document: '../../etc/passwd',
          page: 1,
          quads: [[1, 2, 3, 4]],
        },
      })
    ).rejects.toThrow();
  });

  it('computes streaming SHA-256 and watches external annotation additions in .patbeam/annotations/', async () => {
    const matterDir = await makeTempDir('patbeam-annotations-watch-');
    await fs.mkdir(path.join(matterDir, '.patbeam'), { recursive: true });

    const payload = Buffer.from('%PDF-1.7\nstreamed content for sha256 verification\n', 'utf8');
    await fs.writeFile(path.join(matterDir, 'D1.pdf'), payload);

    const expectedSha = crypto.createHash('sha256').update(payload).digest('hex');
    const actualSha = await computeMatterFileSha256(matterDir, 'D1.pdf');
    expect(actualSha).toBe(expectedSha);

    const watcherStore = new AnnotationStore(matterDir);
    const writerStore = new AnnotationStore(matterDir);

    try {
      let observed: MatterAnnotation[] = [];
      let resolveObserved!: () => void;
      const sawExternal = new Promise<void>((resolve) => {
        resolveObserved = resolve;
      });

      const stop = watcherStore.watch((annotations) => {
        observed = annotations;
        if (annotations.some((item) => item.anchor.quote === 'External agent finding')) {
          resolveObserved();
        }
      }, 25);

      await new Promise((resolve) => setTimeout(resolve, 40));

      const created = await writerStore.createAnnotation({
        document: 'D1.pdf',
        sha256: actualSha,
        anchor: {
          kind: 'passage',
          page: 2,
          quads: [[10, 20, 100, 12]],
          quote: 'External agent finding',
        },
        initialReply: {
          author: 'PatBeam Agent',
          role: 'agent',
          body: 'See claim 1 feature (b).',
        },
      });

      await Promise.race([
        sawExternal,
        new Promise<never>((_, reject) =>
          setTimeout(
            () => reject(new Error('Annotation watcher did not observe external write')),
            4000
          )
        ),
      ]);

      stop();
      expect(observed.map((a) => a.id)).toContain(created.id);
    } finally {
      watcherStore.dispose();
      writerStore.dispose();
    }
  });
});
