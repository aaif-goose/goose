export {
  DARKLINE_SCHEMAS,
  DEFAULT_DARKLINE_MAX_BUFFER_BYTES,
  DEFAULT_DARKLINE_OCR_TIMEOUT_MS,
  DEFAULT_DARKLINE_TIMEOUT_MS,
  DarklineConfinementError,
  checkFilingPairPdf,
  detectDarkline,
  diffPdfBytesWithCurrentDarkline,
  diffPdfsWithDarkline,
  ocrPdfPageWithDarkline,
  resolveDarklineBinary,
  resolveDarklineMatterTarget,
} from './darkline';

export {
  DEFAULT_OCR_CACHE_MAX_ENTRIES,
  DEFAULT_OCR_MAX_CONCURRENCY,
  DarklineOcrCache,
} from './darklineOcrCache';

export type {
  ConfinedDarklineTarget,
  DarklineDetectionResult,
  DarklineDiffChange,
  DarklineDiffChangeKind,
  DarklineDiffChangeTarget,
  DarklineDiffData,
  DarklineDiffPage,
  DarklineDiffResult,
  DarklineDiffSummary,
  DarklineFallbackReason,
  DarklineFallbackResult,
  DarklineFilingPairCheckData,
  DarklineFilingPairCheckResult,
  DarklineFontEntry,
  DarklineJobName,
  DarklineOcrPageData,
  DarklineOcrPageResult,
  DarklineOcrWord,
  DarklineOptions,
  DarklinePageSize,
  DarklineSchemaName,
} from './darkline';

export type { DarklineOcrCacheOptions, DarklineOcrRunner } from './darklineOcrCache';
