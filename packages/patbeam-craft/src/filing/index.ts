export {
  DEFAULT_AGENT_AUTHORS,
  checkStagedChangeGate,
} from './gate.js';

export type {
  FilingGateFileInput,
  FilingGateOptions,
  FilingGateBlocker,
  FilingGateResult,
} from './gate.js';

export {
  PATBEAM_FILING_NAMESPACE,
  buildFilingPair,
  selfCheckMarkedUpPair,
  extractAcceptedTextFromMarkedUp,
  extractRejectedTextFromMarkedUp,
} from './pair.js';

export type {
  BuildFilingPairOptions,
  SelfCheckMismatch,
  SelfCheckResult,
  FilingPairStats,
  BuildFilingPairResult,
} from './pair.js';

export { redlineBetween } from './redline.js';

export type { VersionRedline } from './redline.js';

export {
  verifyPdfText,
  verifyPdfAgainstDocx,
} from './verifyPdf.js';

export type {
  PdfExpectedParagraph,
  PdfParagraphMismatch,
  PdfVerificationResult,
} from './verifyPdf.js';
