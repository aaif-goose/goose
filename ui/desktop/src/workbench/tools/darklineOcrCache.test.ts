import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DARKLINE_SCHEMAS,
  DarklineConfinementError,
  type DarklineOcrPageData,
  type DarklineOcrPageResult,
} from './darkline';
import { DarklineOcrCache } from './darklineOcrCache';

const tempDirs: string[] = [];

async function makeTempMatter(): Promise<{ root: string; matterDir: string }> {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'patbeam-ocr-cache-test-'));
  tempDirs.push(root);
  const matterDir = path.join(root, 'matter');
  await fs.mkdir(matterDir, { recursive: true });
  await fs.writeFile(path.join(matterDir, 'scan.pdf'), '%PDF-1.4\n%v1\n%%EOF\n', 'utf8');
  await fs.writeFile(path.join(root, 'outside.pdf'), '%PDF-1.4\n%%EOF\n', 'utf8');
  return { root, matterDir };
}

function makeOcrPage(page: number, word = `word-${page}`): DarklineOcrPageData {
  return {
    available: true,
    schema: DARKLINE_SCHEMAS.ocr,
    page,
    width: 595,
    height: 842,
    engine: 'vision:test',
    text: word,
    words: [{ text: word, bbox: [72, 100, 140, 114], confidence: 0.99 }],
  };
}

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await fs.rm(dir, { recursive: true, force: true });
  }
});

describe('DarklineOcrCache', () => {
  it('caches successful OCR results and deduplicates simultaneous in-flight requests', async () => {
    const { matterDir } = await makeTempMatter();
    const deferred = createDeferred<DarklineOcrPageResult>();
    const runner = vi.fn(async () => deferred.promise);
    const cache = new DarklineOcrCache({ runner });

    const p1 = cache.ocrPage(matterDir, 'scan.pdf', 1);
    const p2 = cache.ocrPage(matterDir, 'scan.pdf', 1);
    const p3 = cache.ocrPage(matterDir, 'scan.pdf', 1);

    await vi.waitFor(() => expect(runner).toHaveBeenCalledTimes(1));
    expect(cache.inFlightCount).toBe(1);

    const payload = makeOcrPage(1, 'valve');
    deferred.resolve(payload);

    const [r1, r2, r3] = await Promise.all([p1, p2, p3]);
    expect(r1).toEqual(payload);
    expect(r2).toEqual(payload);
    expect(r3).toEqual(payload);
    expect(cache.inFlightCount).toBe(0);
    expect(cache.size).toBe(1);

    // Subsequent request hits the LRU cache with zero extra runner invocations.
    const r4 = await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(r4).toEqual(payload);
    expect(runner).toHaveBeenCalledTimes(1);
  });

  it('invalidates cached entries when the PDF size or mtimeMs changes on disk', async () => {
    const { matterDir } = await makeTempMatter();
    let version = 1;
    const runner = vi.fn(async (_folder: string, _rel: string, page: number) =>
      makeOcrPage(page, `rev-${version}`)
    );
    const cache = new DarklineOcrCache({ runner });

    const first = await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(first.available && first.text).toBe('rev-1');
    expect(runner).toHaveBeenCalledTimes(1);

    // Modify file contents + advance mtime so size and mtimeMs both change.
    version = 2;
    const pdfPath = path.join(matterDir, 'scan.pdf');
    await fs.writeFile(pdfPath, '%PDF-1.4\n%v2-longer-content\n%%EOF\n', 'utf8');
    const futureTime = new Date(Date.now() + 5000);
    await fs.utimes(pdfPath, futureTime, futureTime);

    const second = await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(second.available && second.text).toBe('rev-2');
    expect(runner).toHaveBeenCalledTimes(2);
  });

  it('evicts the least-recently-used page when exceeding maxEntries', async () => {
    const { matterDir } = await makeTempMatter();
    const runner = vi.fn(async (_folder: string, _rel: string, page: number) =>
      makeOcrPage(page)
    );
    const cache = new DarklineOcrCache({ maxEntries: 2, runner });

    await cache.ocrPage(matterDir, 'scan.pdf', 1);
    await cache.ocrPage(matterDir, 'scan.pdf', 2);
    expect(cache.size).toBe(2);

    // Touch page 1 so page 2 becomes the least-recently-used entry.
    await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(runner).toHaveBeenCalledTimes(2);

    // Adding page 3 evicts page 2, keeping pages 1 and 3.
    await cache.ocrPage(matterDir, 'scan.pdf', 3);
    expect(cache.size).toBe(2);
    expect(runner).toHaveBeenCalledTimes(3);

    // Page 1 is still cached; page 2 must re-run.
    await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(runner).toHaveBeenCalledTimes(3);

    await cache.ocrPage(matterDir, 'scan.pdf', 2);
    expect(runner).toHaveBeenCalledTimes(4);
  });

  it('bounds concurrent OCR subprocesses to maxConcurrency and releases slots on failure', async () => {
    const { matterDir } = await makeTempMatter();
    let active = 0;
    let peakActive = 0;
    const activeGates: Array<{
      page: number;
      gate: ReturnType<typeof createDeferred<DarklineOcrPageResult>>;
    }> = [];

    const runner = vi.fn(async (_folder: string, _rel: string, page: number) => {
      active += 1;
      peakActive = Math.max(peakActive, active);
      const gate = createDeferred<DarklineOcrPageResult>();
      activeGates.push({ page, gate });
      try {
        return await gate.promise;
      } finally {
        active -= 1;
      }
    });

    const cache = new DarklineOcrCache({ maxConcurrency: 2, runner });

    const requests = [1, 2, 3, 4, 5, 6].map((page) =>
      cache.ocrPage(matterDir, 'scan.pdf', page).catch((err: unknown) => err)
    );

    // Wave 1: exactly 2 concurrent tasks start; reject the first to verify slot release on error.
    await vi.waitFor(() => expect(activeGates).toHaveLength(2));
    expect(peakActive).toBe(2);
    const first = activeGates.shift()!;
    const second = activeGates.shift()!;
    first.gate.reject(new Error('transient spawn failure'));
    second.gate.resolve(makeOcrPage(second.page));

    // Wave 2: next 2 tasks start.
    await vi.waitFor(() => expect(activeGates).toHaveLength(2));
    expect(peakActive).toBe(2);
    while (activeGates.length > 0) {
      const next = activeGates.shift()!;
      next.gate.resolve(makeOcrPage(next.page));
    }

    // Wave 3: final 2 tasks start.
    await vi.waitFor(() => expect(activeGates).toHaveLength(2));
    expect(peakActive).toBe(2);
    while (activeGates.length > 0) {
      const next = activeGates.shift()!;
      next.gate.resolve(makeOcrPage(next.page));
    }

    const results = await Promise.all(requests);
    expect(results.filter((entry) => entry instanceof Error)).toHaveLength(1);
    expect(peakActive).toBe(2);
    expect(active).toBe(0);
    expect(cache.size).toBe(5);
  });

  it('never caches unavailable fallback results so transient failures can retry', async () => {
    const { matterDir } = await makeTempMatter();
    const runner = vi
      .fn<() => Promise<DarklineOcrPageResult>>()
      .mockResolvedValueOnce({ available: false, fallbackReason: 'timeout', message: 'timed out' })
      .mockResolvedValueOnce({ available: false, fallbackReason: 'not-installed' })
      .mockResolvedValueOnce(makeOcrPage(1, 'recovered'));

    const cache = new DarklineOcrCache({ runner });

    const r1 = await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(r1).toMatchObject({ available: false, fallbackReason: 'timeout' });
    expect(cache.size).toBe(0);

    const r2 = await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(r2).toMatchObject({ available: false, fallbackReason: 'not-installed' });
    expect(cache.size).toBe(0);

    const r3 = await cache.ocrPage(matterDir, 'scan.pdf', 1);
    expect(r3).toMatchObject({ available: true, text: 'recovered' });
    expect(cache.size).toBe(1);
    expect(runner).toHaveBeenCalledTimes(3);
  });

  it('rejects path traversal and invalid page numbers before invoking the runner', async () => {
    const { matterDir } = await makeTempMatter();
    const runner = vi.fn(async () => makeOcrPage(1));
    const cache = new DarklineOcrCache({ runner });

    await expect(cache.ocrPage(matterDir, '../outside.pdf', 1)).rejects.toThrow(
      DarklineConfinementError
    );
    await expect(cache.ocrPage(matterDir, 'scan.pdf', 0)).rejects.toThrow(
      DarklineConfinementError
    );
    await expect(cache.ocrPage(matterDir, 'scan.pdf', -3)).rejects.toThrow(
      DarklineConfinementError
    );
    await expect(cache.ocrPage(matterDir, 'scan.pdf', 1.5)).rejects.toThrow(
      DarklineConfinementError
    );
    expect(runner).not.toHaveBeenCalled();
  });
});
