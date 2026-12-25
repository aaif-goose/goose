export {
  ULID_REGEX,
  generateUlid,
  isUlid,
  normalizeRelativePath,
  isSafeRelativePath,
} from './matter/ulid.js';

export {
  JOB_STATES,
  JobStateSchema,
  UlidSchema,
  IsoTimestampSchema,
  RelativePathSchema,
  MatterPatLeapLinkSchema,
  MatterSchema,
  JobPatLeapLinkSchema,
  JobSchema,
  WORKBENCH_LAYOUTS,
  WorkbenchLayoutSchema,
  AGENT_SIDES,
  AgentSideSchema,
  PANE_TAB_KINDS,
  PaneTabKindSchema,
  PaneTabSchema,
  DocumentPaneSchema,
  MAX_DOCUMENT_PANES_M1,
  ArrangementSchema,
  DEFAULT_ARRANGEMENT,
  PersonJobStateSchema,
  RecentMatterEntrySchema,
  RecentMattersFileSchema,
} from './matter/schema.js';

export type {
  JobState,
  Matter,
  Job,
  WorkbenchLayout,
  AgentSide,
  PaneTabKind,
  PaneTab,
  DocumentPane,
  Arrangement,
  PersonJobState,
  RecentMatterEntry,
  RecentMattersFile,
} from './matter/schema.js';

export {
  HISTORY_SNAPSHOT_KINDS,
  PATBEAM_KIND_TRAILER,
  PATBEAM_FILES_TRAILER,
  isHistorySnapshotKind,
  getHistorySnapshotActor,
  formatHistorySubject,
  formatHistoryCommitMessage,
  parseHistoryCommitMessage,
} from './history/labels.js';

export type {
  HistorySnapshotKind,
  HistorySnapshotActor,
  FormatHistoryCommitMessageInput,
  ParsedHistoryCommitMessage,
} from './history/labels.js';

export {
  MAX_HISTORY_FILE_SIZE_BYTES,
  TRACKED_HISTORY_EXTENSIONS,
  isWordLockFile,
  shouldTrackInHistory,
} from './history/ignore.js';

export type {
  TrackedHistoryExtension,
  HistoryTrackRejectionReason,
  HistoryTrackDecision,
} from './history/ignore.js';

export { parseClaims } from './claims/parseClaims.js';

export type {
  ClaimLanguage,
  ClaimDependencyStatus,
  ParsedClaim,
} from './claims/parseClaims.js';

export {
  parsePatentCitations,
  extractReferenceNumerals,
} from './citations/parseCitations.js';

export type {
  PatentCitation,
  ReferenceNumeralOccurrence,
  ReferenceNumeralEntry,
  ReferenceNumeralWarning,
  ReferenceNumeralExtractionResult,
} from './citations/parseCitations.js';

export { DocxFormatError } from './ooxml/errors.js';

export { readZip, writeZip, readZipEntry, zipEntryData } from './ooxml/zip.js';

export type { ZipArchive, ZipEntry } from './ooxml/zip.js';

export { readDocxParagraphs, hashDocxText } from './ooxml/paragraphs.js';

export type {
  DocxParagraph,
  DocxInlineRun,
  DocxTrackedChange,
  DocxComment,
  UnsupportedReason,
} from './ooxml/paragraphs.js';

export { proposeDocxChanges } from './ooxml/propose.js';

export type {
  DocxChangeOperation,
  ProposedParagraphChange,
  DocxRefusalCode,
  DocxChangeRefusal,
  StagedDocxChange,
  ProposeDocxChangesResult,
} from './ooxml/propose.js';

export {
  acceptDocxChanges,
  rejectDocxChanges,
  pendingChangesByAuthor,
  buildRedlineModel,
} from './ooxml/review.js';

export type {
  PendingDocxChange,
  DocxReviewRefusalCode,
  DocxReviewRefusal,
  ReviewDocxChangesResult,
  ReviewDocxChangesOptions,
  RedlineList,
  RedlineBlock,
  RedlineTableRow,
  RedlineTableCell,
  RedlineChange,
  RedlineModel,
} from './ooxml/review.js';

export {
  DEFAULT_AGENT_AUTHORS,
  checkStagedChangeGate,
  PATBEAM_FILING_NAMESPACE,
  buildFilingPair,
  selfCheckMarkedUpPair,
  extractAcceptedTextFromMarkedUp,
  extractRejectedTextFromMarkedUp,
  redlineBetween,
  verifyPdfAgainstDocx,
  verifyPdfText,
} from './filing/index.js';

export type {
  FilingGateFileInput,
  FilingGateOptions,
  FilingGateBlocker,
  FilingGateResult,
  BuildFilingPairOptions,
  SelfCheckMismatch,
  SelfCheckResult,
  FilingPairStats,
  BuildFilingPairResult,
  PdfExpectedParagraph,
  PdfParagraphMismatch,
  PdfVerificationResult,
  VersionRedline,
} from './filing/index.js';

export {
  BASIS_DIR_NAME,
  BASIS_SOURCE_FILE,
  BasisAnswerFileSchema,
  BasisChoiceFileSchema,
  BasisSourceFileSchema,
  basisSourceFromDocx,
  basisTable,
  basisTableDocx,
  coverPageNote,
  laterClaimsNote,
  renumberingNote,
  uncomparedTexts,
  basisWords,
  type BasisWords,
  checkBasis,
  countWords,
  createWordFinder,
  describeBasisPlace,
  basisRowsToAsk,
  readBasisAnswer,
  requestBasisSuggestions,
} from './basis/index.js';

export type {
  BasisAnswer,
  BasisCheckRefusal,
  BasisCheckResult,
  BasisChoice,
  BasisItem,
  BasisLanguage,
  BasisNote,
  BasisOption,
  BasisPartialPhrase,
  BasisPassage,
  BasisPlace,
  BasisPlacePart,
  BasisSource,
  BasisSourcePage,
  BasisSourceText,
  BasisSuggestion,
  BasisSuggestionRequest,
  BasisSuggestions,
  BasisTable,
  BasisTableRow,
  BasisRenumbering,
  BasisUncompared,
  SameWords,
  WordFinder,
} from './basis/index.js';

export { RESPONSE_STRENGTHS, selectionHeading, selectionMessage } from './offer/offer.js';

export type {
  OfferedPackage,
  OfferSelection,
  PackageOffer,
  ResponseChoice,
  ResponseChoiceOption,
  ResponseStrength,
} from './offer/offer.js';

export {
  RESPONSE_PACKAGES_TOOL,
  ResponseOfferSchema,
  responsePackageOffer,
} from './response/packages.js';

export type { ResponseOffer } from './response/packages.js';

export { FILING_PLANS_TOOL, FilingOfferSchema, filingPlanOffer } from './disclosure/plans.js';

export type { FilingOffer } from './disclosure/plans.js';

export { GRANT_PACKAGES_TOOL, GrantOfferSchema, grantPackageOffer } from './grant/packages.js';

export type { GrantOffer } from './grant/packages.js';

export {
  DEFENCE_PACKAGES_TOOL,
  DefenceOfferSchema,
  defencePackageOffer,
} from './opposition/packages.js';

export type { DefenceOffer } from './opposition/packages.js';

export { OFFER_READERS } from './offer/tools.js';

export type { OfferReadResult } from './offer/tools.js';
