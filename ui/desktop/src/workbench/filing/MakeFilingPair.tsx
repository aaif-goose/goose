import { memo, useEffect, useId, useMemo, useRef, useState, type DragEvent, type ReactNode } from 'react';
import {
  AlertTriangle,
  ArrowUpRight,
  CheckCircle2,
  ExternalLink,
  FileCheck2,
  FileText,
  Upload,
  X,
} from 'lucide-react';
import { cn } from '../../utils';
import { formatHistoryTime } from '../history/historyFormat';
import { smallIconButtonClass } from '../panes/paneStyles';
import type { SigningGateBlocker, SigningGateState } from '../signing/SignButton';

export type { SigningGateBlocker, SigningGateState };

export interface FilingBaselineVersion {
  id: string;
  label: string;
  timestamp: number;
  isFiled?: boolean;
}

export interface MakeFilingPairStats {
  changedParagraphs: number;
  insertedRuns: number;
  deletedRuns: number;
}

export type MakeFilingPairOutcome =
  | {
      ok: true;
      cleanPath: string;
      markedUpPath: string;
      stats: MakeFilingPairStats;
    }
  | {
      ok: false;
      message: string;
      blockers?: readonly SigningGateBlocker[];
    };

export interface FilingPdfCheck {
  label: string;
  passed: boolean;
  detail?: string;
}

export interface FilingPdfMismatch {
  document: 'clean' | 'marked-up';
  paraId?: string;
  paragraphIndex?: number;
  kind: string;
  expectedSnippet?: string;
  actualSnippet?: string;
  message?: string;
}

export interface FilingPdfVerifyInput {
  cleanDocxPath: string;
  markedUpDocxPath: string;
  cleanPdfPath?: string;
  markedUpPdfPath?: string;
  cleanPdfFile?: File;
  markedUpPdfFile?: File;
}

export type FilingPdfVerifyOutcome =
  | {
      ok: true;
      checks: FilingPdfCheck[];
    }
  | {
      ok: false;
      mismatches: FilingPdfMismatch[];
      formalIssues?: string[];
    };

export interface MakeFilingPairProps {
  /** Path of the working document, relative to the matter folder (e.g. `Claims.docx`). */
  documentPath: string;
  /** Optional display label in the panel header. Defaults to the file name. */
  documentLabel?: string;
  /** Kept versions available as comparison baselines for the marked-up copy. */
  versions: readonly FilingBaselineVersion[];
  /** Byte-level staged-change gate state read in the main process (never derived from UI state). */
  gate: SigningGateState;
  /** Jumps directly to a blocking agent-staged change in the document pane. */
  onJumpToBlocker?: (blocker: SigningGateBlocker) => void;
  /** Builds the clean + marked-up `.docx` filing pair against the chosen baseline version. */
  onMakePair: (baselineVersionId: string) => Promise<MakeFilingPairOutcome>;
  /** Opens a generated `.docx` file in Word. */
  onOpenInWord?: (relativePath: string) => void;
  /** Verifies Word-saved PDFs against the generated clean and marked-up `.docx` files. */
  onVerifyPdfs?: (input: FilingPdfVerifyInput) => Promise<FilingPdfVerifyOutcome>;
  /** Optional slot for rendering `<SignButton ... />` alongside the filing actions. */
  signSlot?: ReactNode;
  onClose?: () => void;
  className?: string;
}

const pillClass =
  'inline-flex h-[26px] flex-none items-center gap-1.5 whitespace-nowrap rounded-full border border-border-secondary bg-background-secondary px-2.5 text-xs font-medium text-text-secondary transition-colors duration-150 hover:text-text-primary disabled:pointer-events-none disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const primaryPillClass =
  'inline-flex h-7 flex-none items-center gap-1.5 whitespace-nowrap rounded-full bg-background-inverse px-3 text-xs font-medium text-text-inverse transition-opacity duration-150 hover:opacity-90 disabled:pointer-events-none disabled:opacity-45 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

const FILED_LABEL_RE = /^(?:filing pair made|filed)\b/i;

/**
 * Returns true when a version represents a previously filed state, either via the
 * explicit `isFiled` flag or a History subject such as "Filing pair made" / "Filed".
 */
export function isFiledBaselineVersion(version: FilingBaselineVersion): boolean {
  if (version.isFiled === true) return true;
  if (version.isFiled === false) return false;
  return FILED_LABEL_RE.test(version.label.trim());
}

/**
 * Picks the default baseline version for an EPO filing pair:
 * 1. The most recent version marked as filed (`isFiled: true` or label matching
 *    "Filing pair made" / "Filed").
 * 2. Otherwise, the earliest kept version (e.g. "First version in PatBeam").
 */
export function selectDefaultBaselineId(versions: readonly FilingBaselineVersion[]): string {
  if (versions.length === 0) return '';

  const filedVersions = versions.filter(isFiledBaselineVersion);
  if (filedVersions.length > 0) {
    let latest = filedVersions[0];
    for (let i = 1; i < filedVersions.length; i++) {
      if (filedVersions[i].timestamp > latest.timestamp) {
        latest = filedVersions[i];
      }
    }
    return latest.id;
  }

  let earliest = versions[0];
  for (let i = 1; i < versions.length; i++) {
    const candidate = versions[i];
    if (
      candidate.timestamp < earliest.timestamp ||
      (candidate.timestamp === earliest.timestamp && /^first version/i.test(candidate.label.trim()))
    ) {
      earliest = candidate;
    }
  }
  return earliest.id;
}

function fileBasename(filePath: string): string {
  const parts = filePath.split(/[\\/]/);
  return parts[parts.length - 1] || filePath;
}

function plainFilingError(reason: unknown, fallback: string): string {
  const raw = reason instanceof Error ? reason.message : String(reason ?? '');
  const message = raw
    .replace(/^Error invoking remote method '[^']*':\s*/, '')
    .replace(/^(?:[A-Za-z]*Error:\s*)+/, '')
    .trim();
  return message || fallback;
}

function truncateSnippet(text: string, maxLength = 72): string {
  const normalized = text.replace(/\s+/g, ' ').trim();
  if (normalized.length <= maxLength) return normalized;
  return `${normalized.slice(0, maxLength - 1).trimEnd()}…`;
}

function blockerKindLabel(kind: SigningGateBlocker['kind']): string | null {
  if (kind === 'ins') return 'Insertion';
  if (kind === 'del') return 'Deletion';
  return null;
}

function formatGateBannerMessage(blockers: readonly SigningGateBlocker[]): string {
  const count = blockers.length;
  if (count === 0) {
    return 'Staged changes must be accepted or rejected before making the filing pair.';
  }

  const authors = Array.from(
    new Set(blockers.map((blocker) => blocker.author.trim()).filter((author) => author.length > 0))
  );
  const changeWord = count === 1 ? 'staged change' : 'staged changes';

  if (authors.length === 1) {
    return `${count} ${changeWord} from ${authors[0]} must be accepted or rejected before making the filing pair.`;
  }
  return `${count} ${changeWord} must be accepted or rejected before making the filing pair.`;
}

function formatBaselineOption(version: FilingBaselineVersion): string {
  const dateText = formatHistoryTime(version.timestamp);
  const showFiledTag =
    version.isFiled === true && !/\bfiled\b/i.test(version.label);
  const title = showFiledTag ? `${version.label} (Filed)` : version.label;
  return `${title} — ${dateText}`;
}

function formatPairStats(stats: MakeFilingPairStats): string {
  if (stats.changedParagraphs === 0 && stats.insertedRuns === 0 && stats.deletedRuns === 0) {
    return 'No text changes from the selected baseline.';
  }
  const parts = [
    `${stats.changedParagraphs} ${stats.changedParagraphs === 1 ? 'paragraph' : 'paragraphs'} changed`,
    `${stats.insertedRuns} ${stats.insertedRuns === 1 ? 'insertion' : 'insertions'}`,
    `${stats.deletedRuns} ${stats.deletedRuns === 1 ? 'deletion' : 'deletions'}`,
  ];
  return parts.join(' · ');
}

function formatMismatchLine(mismatch: FilingPdfMismatch): string {
  const location =
    mismatch.paragraphIndex !== undefined && mismatch.paraId
      ? `Paragraph ${mismatch.paragraphIndex} (${mismatch.paraId})`
      : mismatch.paragraphIndex !== undefined
        ? `Paragraph ${mismatch.paragraphIndex}`
        : mismatch.paraId
          ? `Paragraph (${mismatch.paraId})`
          : 'Document';

  const hasSnippets =
    mismatch.expectedSnippet !== undefined || mismatch.actualSnippet !== undefined;
  if (hasSnippets) {
    const expected = mismatch.expectedSnippet ?? '';
    const actual = mismatch.actualSnippet ?? '';
    const snippetSummary = `expected "${expected}" vs PDF "${actual}"`;
    return mismatch.message
      ? `${location}: ${snippetSummary} (${mismatch.message})`
      : `${location}: ${snippetSummary}`;
  }

  return `${location}: ${mismatch.message ?? mismatch.kind}`;
}

function extractFilePath(file: File): string {
  const withPath = file as File & { path?: unknown };
  if (typeof withPath.path === 'string' && withPath.path.trim().length > 0) {
    return withPath.path.trim();
  }
  return file.name;
}

interface PickedPdfsState {
  cleanPdfPath?: string;
  markedUpPdfPath?: string;
  cleanPdfFile?: File;
  markedUpPdfFile?: File;
}

function assignPickedPdfs(
  files: FileList | readonly File[],
  current: PickedPdfsState
): PickedPdfsState {
  let cleanPdfPath = current.cleanPdfPath;
  let markedUpPdfPath = current.markedUpPdfPath;
  let cleanPdfFile = current.cleanPdfFile;
  let markedUpPdfFile = current.markedUpPdfFile;
  const pdfFiles = Array.from(files).filter((file) => /\.pdf$/i.test(file.name));

  for (const file of pdfFiles) {
    const filePath = extractFilePath(file);
    const lowerName = file.name.toLowerCase();
    if (/(marked|markup|redline|annotated|tracked)/.test(lowerName)) {
      markedUpPdfPath = filePath;
      markedUpPdfFile = file;
    } else if (/clean/.test(lowerName)) {
      cleanPdfPath = filePath;
      cleanPdfFile = file;
    } else if (!cleanPdfPath) {
      cleanPdfPath = filePath;
      cleanPdfFile = file;
    } else {
      markedUpPdfPath = filePath;
      markedUpPdfFile = file;
    }
  }

  return { cleanPdfPath, markedUpPdfPath, cleanPdfFile, markedUpPdfFile };
}

interface MakeErrorState {
  message: string;
  blockers?: readonly SigningGateBlocker[];
}

interface PairSuccessState {
  cleanPath: string;
  markedUpPath: string;
  stats: MakeFilingPairStats;
}

function BlockerLinks({
  blockers,
  onJumpToBlocker,
}: {
  blockers: readonly SigningGateBlocker[];
  onJumpToBlocker?: (blocker: SigningGateBlocker) => void;
}) {
  if (blockers.length === 0) return null;

  return (
    <ul className="mt-2 flex flex-col gap-1">
      {blockers.map((blocker) => {
        const kindLabel = blockerKindLabel(blocker.kind);
        const snippet = truncateSnippet(blocker.text);
        const fileLabel = fileBasename(blocker.path);

        return (
          <li key={`${blocker.path}:${blocker.changeId}`}>
            <button
              type="button"
              className="group flex w-full items-center gap-1.5 rounded-md border border-border-secondary bg-background-primary px-2 py-1.5 text-left text-xs text-text-primary transition-colors duration-150 hover:bg-background-tertiary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
              onClick={() => onJumpToBlocker?.(blocker)}
            >
              <span className="min-w-0 flex-1 truncate">
                <span className="font-medium">{fileLabel}</span>
                {kindLabel && <span className="text-text-tertiary"> · {kindLabel}</span>}
                {snippet && <span className="text-text-secondary"> · “{snippet}”</span>}
              </span>
              <ArrowUpRight
                className="size-3.5 flex-none text-text-tertiary transition-colors group-hover:text-text-primary"
                aria-hidden="true"
              />
            </button>
          </li>
        );
      })}
    </ul>
  );
}

function MakeFilingPairInner({
  documentPath,
  documentLabel,
  versions,
  gate,
  onJumpToBlocker,
  onMakePair,
  onOpenInWord,
  onVerifyPdfs,
  signSlot,
  onClose,
  className,
}: MakeFilingPairProps) {
  const baselineSelectId = useId();
  const pdfInputRef = useRef<HTMLInputElement>(null);

  const defaultBaselineId = useMemo(() => selectDefaultBaselineId(versions), [versions]);
  const [selectedBaselineId, setSelectedBaselineId] = useState<string>(() => defaultBaselineId);
  const [making, setMaking] = useState(false);
  const [makeError, setMakeError] = useState<MakeErrorState | null>(null);
  const [pairResult, setPairResult] = useState<PairSuccessState | null>(null);

  const [pickedPdfs, setPickedPdfs] = useState<PickedPdfsState>({});
  const [draggingOver, setDraggingOver] = useState(false);
  const [verifying, setVerifying] = useState(false);
  const [verifyError, setVerifyError] = useState<string | null>(null);
  const [verifyResult, setVerifyResult] = useState<FilingPdfVerifyOutcome | null>(null);

  // Reset workflow output when switching to a different working document.
  const prevDocRef = useRef(documentPath);
  useEffect(() => {
    if (prevDocRef.current !== documentPath) {
      prevDocRef.current = documentPath;
      setSelectedBaselineId(defaultBaselineId);
      setMakeError(null);
      setPairResult(null);
      setPickedPdfs({});
      setVerifyError(null);
      setVerifyResult(null);
    }
  }, [documentPath, defaultBaselineId]);

  // Keep baseline selection valid if versions arrive asynchronously or change.
  useEffect(() => {
    if (versions.length === 0) {
      if (selectedBaselineId !== '') setSelectedBaselineId('');
      return;
    }
    const stillExists = versions.some((version) => version.id === selectedBaselineId);
    if (!stillExists) {
      setSelectedBaselineId(defaultBaselineId);
    }
  }, [versions, selectedBaselineId, defaultBaselineId]);

  // Defensive byte-level gate invariant: never allow pair generation while any blocker exists.
  const gateBlocked = !gate.allowed || gate.blockers.length > 0;
  const canMakePair = !gateBlocked && !making && selectedBaselineId.length > 0;

  const selectedVersion = useMemo(
    () => versions.find((version) => version.id === selectedBaselineId),
    [versions, selectedBaselineId]
  );

  const headerLabel = documentLabel ?? fileBasename(documentPath);

  const handleBaselineChange = (nextId: string) => {
    setSelectedBaselineId(nextId);
    setMakeError(null);
    setPairResult(null);
    setPickedPdfs({});
    setVerifyError(null);
    setVerifyResult(null);
  };

  const handleMakePair = async () => {
    if (!canMakePair) return;
    setMaking(true);
    setMakeError(null);
    setVerifyError(null);
    setVerifyResult(null);

    try {
      const outcome = await onMakePair(selectedBaselineId);
      if (outcome.ok) {
        setPairResult({
          cleanPath: outcome.cleanPath,
          markedUpPath: outcome.markedUpPath,
          stats: outcome.stats,
        });
        setPickedPdfs({});
      } else {
        setPairResult(null);
        setMakeError({
          message: outcome.message,
          blockers: outcome.blockers,
        });
      }
    } catch (reason) {
      setPairResult(null);
      setMakeError({
        message: plainFilingError(
          reason,
          'Could not make the filing pair. Your files were not changed.'
        ),
      });
    } finally {
      setMaking(false);
    }
  };

  const handleVerifyPdfs = async () => {
    if (!pairResult || !onVerifyPdfs || verifying) return;
    setVerifying(true);
    setVerifyError(null);

    try {
      const outcome = await onVerifyPdfs({
        cleanDocxPath: pairResult.cleanPath,
        markedUpDocxPath: pairResult.markedUpPath,
        ...(pickedPdfs.cleanPdfPath ? { cleanPdfPath: pickedPdfs.cleanPdfPath } : {}),
        ...(pickedPdfs.markedUpPdfPath ? { markedUpPdfPath: pickedPdfs.markedUpPdfPath } : {}),
        ...(pickedPdfs.cleanPdfFile ? { cleanPdfFile: pickedPdfs.cleanPdfFile } : {}),
        ...(pickedPdfs.markedUpPdfFile ? { markedUpPdfFile: pickedPdfs.markedUpPdfFile } : {}),
      });
      setVerifyResult(outcome);
    } catch (reason) {
      setVerifyResult(null);
      setVerifyError(
        plainFilingError(
          reason,
          'Could not verify the saved PDFs. Check that both PDFs are saved and try again.'
        )
      );
    } finally {
      setVerifying(false);
    }
  };

  const handlePdfDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setDraggingOver(false);
    const droppedFiles = Array.from(event.dataTransfer.files ?? []);
    if (droppedFiles.length > 0) {
      setPickedPdfs((prev) => assignPickedPdfs(droppedFiles, prev));
      setVerifyResult(null);
      setVerifyError(null);
    }
  };

  const hasPickedPdfs = Boolean(pickedPdfs.cleanPdfPath || pickedPdfs.markedUpPdfPath);

  return (
    <aside
      aria-label="Make filing pair"
      className={cn(
        'flex h-full min-h-0 w-full min-w-0 flex-col bg-background-primary text-[13px] text-text-secondary',
        className
      )}
    >
      <header className="flex h-10 flex-none items-center gap-2 border-b border-border-secondary pl-3.5 pr-2">
        <h2 className="flex-none text-[13px] font-medium text-text-primary">Make filing pair</h2>
        <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary" title={headerLabel}>
          {headerLabel}
        </span>
        {onClose && (
          <button
            type="button"
            className={smallIconButtonClass}
            onClick={onClose}
            title="Close filing pair"
            aria-label="Close filing pair"
          >
            <X className="size-3.5" />
          </button>
        )}
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-3.5 py-3">
        <div className="flex flex-col gap-4">
          {gateBlocked && (
            <section
              aria-label="Staged changes blocking filing pair"
              className="rounded-lg border border-border-secondary bg-background-secondary p-3"
            >
              <div className="flex items-start gap-2">
                <AlertTriangle
                  className="mt-0.5 size-4 flex-none text-text-danger"
                  aria-hidden="true"
                />
                <p className="text-xs leading-[18px] text-text-primary">
                  {formatGateBannerMessage(gate.blockers)}
                </p>
              </div>
              <BlockerLinks blockers={gate.blockers} onJumpToBlocker={onJumpToBlocker} />
            </section>
          )}

          <section aria-label="Baseline version" className="flex flex-col gap-1.5">
            <label
              htmlFor={baselineSelectId}
              className="text-xs font-medium text-text-primary"
            >
              Compare against
            </label>
            {versions.length === 0 ? (
              <p className="rounded-lg border border-border-secondary bg-background-secondary px-2.5 py-2 text-xs leading-[18px] text-text-tertiary">
                No earlier version is kept for this document yet.
              </p>
            ) : (
              <>
                <select
                  id={baselineSelectId}
                  value={selectedBaselineId}
                  disabled={making}
                  onChange={(event) => handleBaselineChange(event.target.value)}
                  className="h-8 w-full rounded-lg border border-border-secondary bg-background-secondary px-2.5 text-xs text-text-primary transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary disabled:opacity-50"
                >
                  {versions.map((version) => (
                    <option key={version.id} value={version.id}>
                      {formatBaselineOption(version)}
                    </option>
                  ))}
                </select>
                {selectedVersion && (
                  <p className="text-[11px] leading-[16px] text-text-tertiary">
                    {isFiledBaselineVersion(selectedVersion)
                      ? 'Selected from your last filed version.'
                      : selectedVersion.id === defaultBaselineId
                        ? 'No filed version yet. Using the earliest kept version.'
                        : 'The marked-up copy will show all changes since this version.'}
                  </p>
                )}
              </>
            )}
          </section>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              className={primaryPillClass}
              disabled={!canMakePair}
              onClick={() => void handleMakePair()}
            >
              <FileText className="size-3.5" aria-hidden="true" />
              <span>{making ? 'Making filing pair…' : 'Make filing pair'}</span>
            </button>
            {signSlot && <div className="inline-flex items-center">{signSlot}</div>}
          </div>

          {makeError && (
            <div
              role="alert"
              className="rounded-lg border border-border-secondary bg-background-secondary p-3 text-xs leading-[18px]"
            >
              <p className="text-text-danger">{makeError.message}</p>
              {makeError.blockers && makeError.blockers.length > 0 && (
                <BlockerLinks blockers={makeError.blockers} onJumpToBlocker={onJumpToBlocker} />
              )}
            </div>
          )}

          {pairResult && (
            <section
              aria-label="Generated filing pair"
              className="flex flex-col gap-2.5 rounded-lg border border-border-secondary bg-background-secondary p-3"
            >
              <div className="flex items-center gap-1.5 text-xs font-medium text-text-primary">
                <CheckCircle2 className="size-3.5 flex-none text-text-primary" aria-hidden="true" />
                <span>Filing pair ready</span>
              </div>

              <p className="text-[11px] leading-[16px] text-text-tertiary">
                {formatPairStats(pairResult.stats)}
              </p>

              <div className="flex flex-col gap-1.5">
                <div
                  aria-label="Clean copy"
                  className="flex items-center gap-2 rounded-md border border-border-secondary bg-background-primary px-2.5 py-2"
                >
                  <div className="min-w-0 flex-1">
                    <div className="text-[11px] font-medium text-text-tertiary">Clean copy</div>
                    <div
                      className="truncate text-xs font-medium text-text-primary"
                      title={pairResult.cleanPath}
                    >
                      {pairResult.cleanPath}
                    </div>
                  </div>
                  {onOpenInWord && (
                    <button
                      type="button"
                      className={pillClass}
                      title={`Open ${fileBasename(pairResult.cleanPath)} in Word`}
                      onClick={() => onOpenInWord(pairResult.cleanPath)}
                    >
                      <ExternalLink className="size-3" aria-hidden="true" />
                      <span>Open in Word</span>
                    </button>
                  )}
                </div>

                <div
                  aria-label="Marked-up copy"
                  className="flex items-center gap-2 rounded-md border border-border-secondary bg-background-primary px-2.5 py-2"
                >
                  <div className="min-w-0 flex-1">
                    <div className="text-[11px] font-medium text-text-tertiary">Marked-up copy</div>
                    <div
                      className="truncate text-xs font-medium text-text-primary"
                      title={pairResult.markedUpPath}
                    >
                      {pairResult.markedUpPath}
                    </div>
                  </div>
                  {onOpenInWord && (
                    <button
                      type="button"
                      className={pillClass}
                      title={`Open ${fileBasename(pairResult.markedUpPath)} in Word`}
                      onClick={() => onOpenInWord(pairResult.markedUpPath)}
                    >
                      <ExternalLink className="size-3" aria-hidden="true" />
                      <span>Open in Word</span>
                    </button>
                  )}
                </div>
              </div>

              <p className="text-xs leading-[18px] text-text-secondary">
                Save both as PDF in Word, then verify the PDFs below.
              </p>
            </section>
          )}

          {pairResult && onVerifyPdfs && (
            <section
              aria-label="Verify PDFs"
              className="flex flex-col gap-2.5 rounded-lg border border-border-secondary bg-background-primary p-3"
            >
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-xs font-medium text-text-primary">Verify PDFs</h3>
                {hasPickedPdfs && (
                  <button
                    type="button"
                    className="text-[11px] text-text-tertiary underline underline-offset-2 hover:text-text-primary"
                    onClick={() => {
                      setPickedPdfs({});
                      setVerifyResult(null);
                      setVerifyError(null);
                    }}
                  >
                    Clear files
                  </button>
                )}
              </div>

              <div
                data-drop-zone="true"
                onDragOver={(event) => {
                  event.preventDefault();
                  setDraggingOver(true);
                }}
                onDragLeave={() => setDraggingOver(false)}
                onDrop={handlePdfDrop}
                className={cn(
                  'flex flex-col items-start gap-2 rounded-md border border-dashed border-border-secondary bg-background-secondary/60 px-2.5 py-2 text-xs text-text-tertiary transition-colors',
                  draggingOver && 'border-border-primary bg-background-secondary text-text-primary'
                )}
              >
                <div className="flex w-full items-center justify-between gap-2">
                  <span className="inline-flex items-center gap-1.5">
                    <Upload className="size-3.5 flex-none" aria-hidden="true" />
                    <span>Drop both PDFs here, or choose files</span>
                  </span>
                  <button
                    type="button"
                    className={pillClass}
                    disabled={verifying}
                    onClick={() => pdfInputRef.current?.click()}
                  >
                    Choose PDFs
                  </button>
                </div>
                <input
                  ref={pdfInputRef}
                  type="file"
                  accept=".pdf,application/pdf"
                  multiple
                  aria-label="Choose saved PDF files"
                  className="hidden"
                  onChange={(event) => {
                    const chosenFiles = Array.from(event.target.files ?? []);
                    if (chosenFiles.length > 0) {
                      setPickedPdfs((prev) => assignPickedPdfs(chosenFiles, prev));
                      setVerifyResult(null);
                      setVerifyError(null);
                    }
                    event.target.value = '';
                  }}
                />
                {hasPickedPdfs && (
                  <div className="flex w-full flex-col gap-0.5 text-[11px] text-text-secondary">
                    {pickedPdfs.cleanPdfPath && (
                      <div className="truncate" title={pickedPdfs.cleanPdfPath}>
                        Clean PDF: {fileBasename(pickedPdfs.cleanPdfPath)}
                      </div>
                    )}
                    {pickedPdfs.markedUpPdfPath && (
                      <div className="truncate" title={pickedPdfs.markedUpPdfPath}>
                        Marked-up PDF: {fileBasename(pickedPdfs.markedUpPdfPath)}
                      </div>
                    )}
                  </div>
                )}
              </div>

              <div className="flex items-center gap-2">
                <button
                  type="button"
                  className={primaryPillClass}
                  disabled={verifying}
                  onClick={() => void handleVerifyPdfs()}
                >
                  <FileCheck2 className="size-3.5" aria-hidden="true" />
                  <span>{verifying ? 'Verifying PDFs…' : 'Verify saved PDFs'}</span>
                </button>
              </div>

              {verifyError && (
                <p
                  role="alert"
                  className="rounded-md bg-background-secondary px-2.5 py-2 text-xs leading-[18px] text-text-danger"
                >
                  {verifyError}
                </p>
              )}

              {verifyResult && verifyResult.ok && (
                <div
                  role="status"
                  className="flex flex-col gap-2 rounded-md border border-border-secondary bg-background-secondary p-2.5 text-xs"
                >
                  <div className="flex items-center gap-1.5 font-medium text-text-primary">
                    <CheckCircle2 className="size-3.5 flex-none" aria-hidden="true" />
                    <span>Both PDFs match the filing pair</span>
                  </div>
                  {verifyResult.checks.length > 0 && (
                    <ul className="flex flex-col gap-1 text-[11px]">
                      {verifyResult.checks.map((check, index) => (
                        <li
                          key={`${check.label}:${index}`}
                          className="flex items-start justify-between gap-2 text-text-secondary"
                        >
                          <span className={check.passed ? 'text-text-primary' : 'text-text-danger'}>
                            {check.passed ? 'Pass' : 'Issue'} · {check.label}
                          </span>
                          {check.detail && (
                            <span className="text-right text-text-tertiary">{check.detail}</span>
                          )}
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              )}

              {verifyResult && !verifyResult.ok && (
                <div
                  role="alert"
                  className="flex flex-col gap-2 rounded-md border border-border-secondary bg-background-secondary p-2.5 text-xs"
                >
                  <div className="flex items-center gap-1.5 font-medium text-text-danger">
                    <AlertTriangle className="size-3.5 flex-none" aria-hidden="true" />
                    <span>
                      {verifyResult.mismatches.length > 0
                        ? 'PDF text does not match the filing pair'
                        : 'Formal PDF checks found issues'}
                    </span>
                  </div>

                  {verifyResult.mismatches.length > 0 && (
                    <ul className="flex flex-col gap-1.5">
                      {verifyResult.mismatches.map((mismatch, index) => (
                        <li
                          key={`${mismatch.document}:${mismatch.paraId ?? ''}:${mismatch.paragraphIndex ?? index}:${index}`}
                          className="rounded-md border border-border-secondary bg-background-primary px-2 py-1.5 leading-[17px] text-text-primary"
                        >
                          <span className="mr-1.5 text-[11px] font-medium text-text-tertiary">
                            {mismatch.document === 'clean' ? 'Clean copy' : 'Marked-up copy'}
                          </span>
                          <span>{formatMismatchLine(mismatch)}</span>
                        </li>
                      ))}
                    </ul>
                  )}

                  {verifyResult.formalIssues && verifyResult.formalIssues.length > 0 && (
                    <div className="flex flex-col gap-1 pt-1">
                      <div className="text-[11px] font-medium text-text-primary">
                        Formal PDF checks
                      </div>
                      <ul className="flex flex-col gap-0.5 text-[11px] text-text-danger">
                        {verifyResult.formalIssues.map((issue, index) => (
                          <li key={`${issue}:${index}`}>{issue}</li>
                        ))}
                      </ul>
                    </div>
                  )}
                </div>
              )}
            </section>
          )}
        </div>
      </div>
    </aside>
  );
}

/**
 * Calm EPO filing pair drawer (ADR 0002 Ticket 8): enforces the byte-level staged-change gate,
 * selects the last filed version (or earliest version) as baseline, creates the clean and
 * marked-up `.docx` pair, and verifies Word-saved PDFs against the pair.
 */
export const MakeFilingPair = memo(MakeFilingPairInner);
