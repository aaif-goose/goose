import {
  DarklineConfinementError,
  type DarklineOcrPageData,
  type DarklineOcrPageResult,
  type DarklineOptions,
  ocrPdfPageWithDarkline,
  resolveDarklineMatterTarget,
} from './darkline';

export const DEFAULT_OCR_CACHE_MAX_ENTRIES = 200;
export const DEFAULT_OCR_MAX_CONCURRENCY = 2;

export type DarklineOcrRunner = (
  matterFolder: string,
  relativePdfPath: string,
  pageNumber: number,
  options?: DarklineOptions
) => Promise<DarklineOcrPageResult>;

export interface DarklineOcrCacheOptions {
  /** Maximum number of successful OCR pages retained in the LRU cache. Defaults to 200. */
  maxEntries?: number;
  /** Maximum number of concurrent `darkline ocr` subprocesses. Defaults to 2. */
  maxConcurrency?: number;
  /** Custom OCR runner (defaults to `ocrPdfPageWithDarkline`; overridable in tests). */
  runner?: DarklineOcrRunner;
}

/**
 * Main-process bounded LRU cache + in-flight deduplicator + concurrency limiter for
 * per-page Darkline OCR (`darkline ocr --json --pages <N>`).
 *
 * - Keyed by `${canonicalFilePath}:${size}:${mtimeMs}:${pageNumber}` so edits on disk
 *   invalidate stale OCR automatically.
 * - Deduplicates concurrent requests for the same page before acquiring a concurrency slot.
 * - Limits active Vision/OCR subprocesses (default 2) so fast scrolling never floods the host.
 * - Caches only `available: true` results; transient failures (`timeout`, `command-failed`)
 *   and `not-installed` fallbacks are never permanently cached here.
 */
export class DarklineOcrCache {
  private readonly maxEntries: number;
  private readonly maxConcurrency: number;
  private readonly runner: DarklineOcrRunner;

  private readonly cache = new Map<string, DarklineOcrPageData>();
  private readonly inFlight = new Map<string, Promise<DarklineOcrPageResult>>();
  private activeCount = 0;
  private readonly waiters: Array<() => void> = [];

  constructor(options: DarklineOcrCacheOptions = {}) {
    this.maxEntries =
      options.maxEntries !== undefined
        ? Math.max(0, Math.floor(options.maxEntries))
        : DEFAULT_OCR_CACHE_MAX_ENTRIES;
    this.maxConcurrency =
      options.maxConcurrency !== undefined
        ? Math.max(1, Math.floor(options.maxConcurrency))
        : DEFAULT_OCR_MAX_CONCURRENCY;
    this.runner = options.runner ?? ocrPdfPageWithDarkline;
  }

  get size(): number {
    return this.cache.size;
  }

  get inFlightCount(): number {
    return this.inFlight.size;
  }

  clear(): void {
    this.cache.clear();
  }

  private getCached(key: string): DarklineOcrPageData | undefined {
    const existing = this.cache.get(key);
    if (!existing) {
      return undefined;
    }
    // Refresh recency in insertion-ordered Map (O(1) LRU).
    this.cache.delete(key);
    this.cache.set(key, existing);
    return existing;
  }

  private setCached(key: string, value: DarklineOcrPageData): void {
    if (this.maxEntries <= 0) {
      return;
    }
    if (this.cache.has(key)) {
      this.cache.delete(key);
    }
    this.cache.set(key, value);
    while (this.cache.size > this.maxEntries) {
      const oldestKey = this.cache.keys().next().value;
      if (oldestKey === undefined) break;
      this.cache.delete(oldestKey);
    }
  }

  private acquireSlot(): Promise<void> {
    if (this.activeCount < this.maxConcurrency) {
      this.activeCount += 1;
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      this.waiters.push(() => {
        this.activeCount += 1;
        resolve();
      });
    });
  }

  private releaseSlot(): void {
    this.activeCount = Math.max(0, this.activeCount - 1);
    const next = this.waiters.shift();
    if (next) {
      next();
    }
  }

  async ocrPage(
    matterFolder: string,
    relativePdfPath: string,
    pageNumber: number,
    options?: DarklineOptions
  ): Promise<DarklineOcrPageResult> {
    if (!Number.isInteger(pageNumber) || pageNumber < 1) {
      throw new DarklineConfinementError(
        'INVALID_ARGUMENT',
        `OCR page number must be a positive integer (received ${String(pageNumber)}).`
      );
    }

    const target = await resolveDarklineMatterTarget(matterFolder, relativePdfPath);
    const cacheKey = `${target.canonicalTarget}:${target.size}:${target.mtimeMs}:${pageNumber}`;

    const cached = this.getCached(cacheKey);
    if (cached) {
      return cached;
    }

    const pending = this.inFlight.get(cacheKey);
    if (pending) {
      return pending;
    }

    const task = (async (): Promise<DarklineOcrPageResult> => {
      await this.acquireSlot();
      try {
        const result = await this.runner(matterFolder, relativePdfPath, pageNumber, options);
        if (result.available) {
          this.setCached(cacheKey, result);
        }
        return result;
      } finally {
        this.releaseSlot();
      }
    })();

    this.inFlight.set(cacheKey, task);
    try {
      return await task;
    } finally {
      if (this.inFlight.get(cacheKey) === task) {
        this.inFlight.delete(cacheKey);
      }
    }
  }
}
