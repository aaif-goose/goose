import { useEffect, useMemo, useState } from 'react';
import { X } from 'lucide-react';
import type { HistoryVersion } from '../../history/historyTypes';
import { cn } from '../../utils';
import { openPdf, type PDFDocumentProxy } from '../pdf/pdfDocument';
import { linesFromTextItems, type TextItemLike } from '../pdf/pdfUtils';
import { smallIconButtonClass } from '../panes/paneStyles';
import type {
  DarklineDiffChange,
  DarklineDiffData,
  DarklineDiffPage,
  DarklineDiffResult,
} from '../tools/darkline';
import { compareDocx } from './docxCompare';
import { formatHistoryTime, plainErrorMessage } from './historyFormat';
import { countChangedWords, diffWords, type WordDiffPart } from './wordDiff';

export type HistoryCompareKind = 'pdf' | 'text' | 'docx';

export interface HistoryCompareViewProps {
  documentLabel: string;
  /** Matter-relative path of the document, used for enhanced local PDF diffing. */
  documentPath?: string;
  kind: HistoryCompareKind;
  version: HistoryVersion;
  loadVersion: () => Promise<Uint8Array>;
  loadCurrent: () => Promise<Uint8Array>;
  /**
   * Optional local Darkline semantic PDF diff (`reader.diff/2`). When provided for a PDF
   * comparison and `available: true`, enhances the compare view; falls back silently to
   * in-app pdf.js page-by-page word diff whenever unavailable or on error.
   */
  diffPdfVersion?: (versionId: string, relativePath: string) => Promise<DarklineDiffResult>;
  onClose: () => void;
  className?: string;
}

interface ComparedSection {
  key: string;
  /** A small head above the text, for example "Page 3". */
  label: string | null;
  parts: WordDiffPart[];
  /** Set for a stretch with no change: this one line shows in place of its text. */
  unchanged: string | null;
}

interface Comparison {
  sections: ComparedSection[];
  /** How to read the compare, when it needs a word. */
  note: string | null;
}

const DOCX_PARAGRAPH_LABELS = {
  changed: null,
  added: 'Added paragraph',
  removed: 'Removed paragraph',
};

function compareDocxSections(before: Uint8Array, after: Uint8Array): Comparison {
  const { paragraphs, hasTrackedChanges } = compareDocx(before, after);
  return {
    sections: paragraphs.map((paragraph, index) =>
      paragraph.kind === 'same'
        ? {
            key: `paragraph-${index}`,
            label: null,
            parts: [],
            unchanged: `${paragraph.count} ${paragraph.count === 1 ? 'paragraph' : 'paragraphs'} · no change`,
          }
        : {
            key: `paragraph-${index}`,
            label: DOCX_PARAGRAPH_LABELS[paragraph.kind],
            parts: paragraph.parts,
            unchanged: null,
          }
    ),
    note: hasTrackedChanges
      ? 'Tracked changes count as accepted, as in the compare of Word.'
      : null,
  };
}

async function pdfPageTexts(bytes: Uint8Array): Promise<string[]> {
  // pdf.js may take over the buffer it gets: give it a copy.
  const opening = openPdf({ loadBytes: async () => bytes.slice() });
  try {
    const pdf: PDFDocumentProxy = await opening.promise;
    const pages: string[] = [];
    for (let pageNumber = 1; pageNumber <= pdf.numPages; pageNumber++) {
      const page = await pdf.getPage(pageNumber);
      const content = await page.getTextContent();
      const items = content.items.filter(
        (item): item is typeof item & TextItemLike => 'str' in item
      );
      pages.push(linesFromTextItems(items).join('\n'));
    }
    return pages;
  } finally {
    opening.cancel();
  }
}

async function compare(
  kind: HistoryCompareKind,
  before: Uint8Array,
  after: Uint8Array
): Promise<Comparison> {
  if (kind === 'docx') return compareDocxSections(before, after);
  if (kind === 'text') {
    const decoder = new TextDecoder('utf-8');
    const parts = diffWords(decoder.decode(before), decoder.decode(after));
    return { sections: [{ key: 'text', label: null, parts, unchanged: null }], note: null };
  }
  const [beforePages, afterPages] = await Promise.all([pdfPageTexts(before), pdfPageTexts(after)]);
  const sections: ComparedSection[] = [];
  for (let index = 0; index < Math.max(beforePages.length, afterPages.length); index++) {
    const parts = diffWords(beforePages[index] ?? '', afterPages[index] ?? '');
    const label = `Page ${index + 1}`;
    const changed = parts.some((part) => part.kind !== 'same');
    sections.push({ key: label, label, parts, unchanged: changed ? null : `${label} · no change` });
  }
  return { sections, note: null };
}

function DiffText({ parts }: { parts: readonly WordDiffPart[] }) {
  return (
    <p className="whitespace-pre-wrap text-[13px] leading-[21px] text-text-secondary [overflow-wrap:anywhere]">
      {parts.map((part, index) =>
        part.kind === 'same' ? (
          <span key={index}>{part.text}</span>
        ) : part.kind === 'added' ? (
          <ins
            key={index}
            className="rounded-sm bg-background-success/20 text-text-primary no-underline"
          >
            {part.text}
          </ins>
        ) : (
          <del
            key={index}
            className="rounded-sm bg-background-danger/15 text-text-tertiary line-through decoration-text-danger/60"
          >
            {part.text}
          </del>
        )
      )}
    </p>
  );
}

function wordsLabel(count: number): string {
  return `${count} ${count === 1 ? 'word' : 'words'}`;
}

function pagesLabel(count: number): string {
  return `${count} ${count === 1 ? 'page' : 'pages'}`;
}

function compactChangeLabel(change: DarklineDiffChange): string {
  switch (change.on) {
    case 'page':
      if (change.kind === 'insert') return 'Page added';
      if (change.kind === 'delete') return 'Page removed';
      return 'Page layout changed';
    case 'form':
      if (change.kind === 'insert') return 'Form field added';
      if (change.kind === 'delete') return 'Form field removed';
      return 'Form field changed';
    case 'annotation':
      if (change.kind === 'insert') return 'Annotation added';
      if (change.kind === 'delete') return 'Annotation removed';
      return 'Annotation changed';
    case 'graphics':
      return 'Drawing / visual change';
    default:
      return `${change.on} ${change.kind}`;
  }
}

function DarklineChangeRow({ change }: { change: DarklineDiffChange }) {
  if (change.kind === 'move') {
    const movedAcrossPages =
      change.beforePage !== undefined &&
      change.afterPage !== undefined &&
      change.beforePage !== change.afterPage;
    const movedText = change.afterText ?? change.beforeText;
    const hasEditedMove =
      Boolean(change.beforeText) &&
      Boolean(change.afterText) &&
      change.beforeText !== change.afterText;

    return (
      <div className="rounded-md border border-border-secondary bg-background-secondary/40 px-2.5 py-2">
        <div className="mb-1 flex flex-wrap items-center gap-2">
          <span className="inline-flex h-[18px] flex-none select-none items-center rounded-full border border-border-info/40 bg-background-info/15 px-2 text-[10px] font-medium text-text-info">
            Moved
          </span>
          {movedAcrossPages ? (
            <span className="text-[11px] text-text-tertiary tabular-nums">
              Page {change.beforePage} → Page {change.afterPage}
            </span>
          ) : change.beforePage !== undefined ? (
            <span className="text-[11px] text-text-tertiary tabular-nums">
              Repositioned on page {change.afterPage ?? change.beforePage}
            </span>
          ) : null}
        </div>
        {hasEditedMove ? (
          <p className="whitespace-pre-wrap text-[13px] leading-[21px] text-text-secondary [overflow-wrap:anywhere]">
            <del className="rounded-sm bg-background-danger/15 px-0.5 text-text-tertiary line-through decoration-text-danger/60">
              {change.beforeText}
            </del>
            <span className="mx-1.5 select-none text-text-tertiary" aria-hidden="true">
              →
            </span>
            <ins className="rounded-sm bg-background-success/20 px-0.5 text-text-primary no-underline">
              {change.afterText}
            </ins>
          </p>
        ) : movedText ? (
          <p className="whitespace-pre-wrap text-[13px] leading-[21px] text-text-secondary [overflow-wrap:anywhere]">
            {movedText}
          </p>
        ) : null}
      </div>
    );
  }

  if (change.on === 'text') {
    if (change.kind === 'insert' && change.afterText) {
      return (
        <p className="whitespace-pre-wrap text-[13px] leading-[21px] text-text-secondary [overflow-wrap:anywhere]">
          <ins className="rounded-sm bg-background-success/20 px-0.5 text-text-primary no-underline">
            {change.afterText}
          </ins>
        </p>
      );
    }
    if (change.kind === 'delete' && change.beforeText) {
      return (
        <p className="whitespace-pre-wrap text-[13px] leading-[21px] text-text-secondary [overflow-wrap:anywhere]">
          <del className="rounded-sm bg-background-danger/15 px-0.5 text-text-tertiary line-through decoration-text-danger/60">
            {change.beforeText}
          </del>
        </p>
      );
    }
    if (change.beforeText || change.afterText) {
      return (
        <p className="whitespace-pre-wrap text-[13px] leading-[21px] text-text-secondary [overflow-wrap:anywhere]">
          {change.beforeText && (
            <del className="rounded-sm bg-background-danger/15 px-0.5 text-text-tertiary line-through decoration-text-danger/60">
              {change.beforeText}
            </del>
          )}
          {change.beforeText && change.afterText && (
            <span className="mx-1.5 select-none text-text-tertiary" aria-hidden="true">
              →
            </span>
          )}
          {change.afterText && (
            <ins className="rounded-sm bg-background-success/20 px-0.5 text-text-primary no-underline">
              {change.afterText}
            </ins>
          )}
        </p>
      );
    }
  }

  return (
    <div className="flex flex-wrap items-baseline gap-2">
      <span className="inline-flex h-[18px] flex-none select-none items-center rounded-full border border-border-secondary bg-background-secondary px-2 text-[10px] font-medium text-text-secondary">
        {compactChangeLabel(change)}
      </span>
      {(change.beforeText || change.afterText) && (
        <span className="whitespace-pre-wrap text-xs leading-[18px] text-text-secondary [overflow-wrap:anywhere]">
          {change.beforeText && (
            <del className="rounded-sm bg-background-danger/15 px-0.5 text-text-tertiary line-through decoration-text-danger/60">
              {change.beforeText}
            </del>
          )}
          {change.beforeText && change.afterText && (
            <span className="mx-1.5 select-none text-text-tertiary" aria-hidden="true">
              →
            </span>
          )}
          {change.afterText && (
            <ins className="rounded-sm bg-background-success/20 px-0.5 text-text-primary no-underline">
              {change.afterText}
            </ins>
          )}
        </span>
      )}
    </div>
  );
}

function DarklinePageBlock({ page }: { page: DarklineDiffPage }) {
  if (!page.changed) {
    return <p className="text-xs text-text-tertiary">Page {page.page} · no change</p>;
  }

  const renderableChanges = page.changes.filter(
    (change) => !(change.on === 'graphics' && !change.beforeText && !change.afterText)
  );

  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-xs font-medium text-text-primary">Page {page.page}</h3>
        {page.summary && (
          <span className="text-[11px] text-text-tertiary tabular-nums">{page.summary}</span>
        )}
        {page.graphicsChanged && (
          <span className="inline-flex h-[20px] flex-none select-none items-center rounded-full border border-border-warning/50 bg-background-warning/20 px-2 text-[11px] font-medium text-text-primary">
            Drawing / visual change detected
          </span>
        )}
      </div>
      {renderableChanges.length > 0 && (
        <div className="flex flex-col gap-2">
          {renderableChanges.map((change, index) => (
            <DarklineChangeRow key={`${page.page}-${index}`} change={change} />
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * The text of an earlier version compared with the file as it is now: added words are marked,
 * removed words are struck through. A PDF compares via local Darkline when available (surfacing
 * text edits, moved blocks, and drawing/graphics changes) and otherwise compares page by page
 * with in-app pdf.js; a Word file compares paragraph by paragraph.
 */
export function HistoryCompareView({
  documentLabel,
  documentPath,
  kind,
  version,
  loadVersion,
  loadCurrent,
  diffPdfVersion,
  onClose,
  className,
}: HistoryCompareViewProps) {
  const [comparison, setComparison] = useState<Comparison | null>(null);
  const [darklineDiff, setDarklineDiff] = useState<DarklineDiffData | null>(null);
  const [showAllPages, setShowAllPages] = useState(false);
  const sections = comparison?.sections ?? null;
  const [error, setError] = useState<string | null>(null);

  const diffTargetPath = documentPath ?? documentLabel;

  useEffect(() => {
    let current = true;
    setComparison(null);
    setDarklineDiff(null);
    setShowAllPages(false);
    setError(null);
    void (async () => {
      if (kind === 'pdf' && diffPdfVersion) {
        try {
          const diffResult = await diffPdfVersion(version.id, diffTargetPath);
          if (!current) return;
          if (diffResult.available) {
            setDarklineDiff(diffResult);
            return;
          }
        } catch {
          // Darkline diff is optional; fall back silently to in-app pdf.js word diff.
          if (!current) return;
        }
      }

      try {
        const [before, after] = await Promise.all([loadVersion(), loadCurrent()]);
        const result = await compare(kind, before, after);
        if (current) setComparison(result);
      } catch (reason) {
        if (current) setError(plainErrorMessage(reason));
      }
    })();
    return () => {
      current = false;
    };
  }, [kind, version.id, diffTargetPath, loadVersion, loadCurrent, diffPdfVersion]);

  const totals = useMemo(() => {
    if (!sections) return null;
    let added = 0;
    let removed = 0;
    for (const section of sections) {
      const counts = countChangedWords(section.parts);
      added += counts.added;
      removed += counts.removed;
    }
    return { added, removed };
  }, [sections]);

  const darklineUnchangedCount = useMemo(() => {
    if (!darklineDiff) return 0;
    return darklineDiff.pages.filter((page) => !page.changed).length;
  }, [darklineDiff]);

  const visibleDarklinePages = useMemo(() => {
    if (!darklineDiff) return [];
    return showAllPages ? darklineDiff.pages : darklineDiff.pages.filter((page) => page.changed);
  }, [darklineDiff, showAllPages]);

  return (
    <section
      aria-label={`Compare ${documentLabel} with now`}
      className={cn('flex h-full min-h-0 min-w-0 flex-col bg-background-primary', className)}
    >
      <header className="flex h-10 flex-none items-center gap-2 border-b border-border-secondary pl-3.5 pr-2">
        <h2 className="min-w-0 truncate text-[13px] font-medium text-text-primary">
          {version.label} · {formatHistoryTime(version.timestamp)}
        </h2>
        <span className="flex-none text-xs text-text-tertiary">compared with now</span>
        <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary" title={documentLabel}>
          {documentLabel}
        </span>
        <button
          type="button"
          className={smallIconButtonClass}
          onClick={onClose}
          title="Close the compare"
          aria-label="Close the compare"
        >
          <X className="size-3.5" />
        </button>
      </header>

      {darklineDiff ? (
        <div className="flex flex-none flex-wrap items-center gap-x-3 gap-y-1.5 px-4 pb-1 pt-2.5 text-xs text-text-tertiary">
          <span
            className="inline-flex h-[18px] flex-none select-none items-center rounded-full border border-border-secondary bg-background-secondary px-1.5 text-[10px] font-medium tracking-wide text-text-secondary"
            title="Semantic PDF diff computed locally via Darkline"
          >
            Darkline
          </span>
          {darklineDiff.identical ? (
            <>
              <span className="text-text-secondary">Identical</span>
              {darklineDiff.pagesCompared > 0 && (
                <span className="tabular-nums">
                  {pagesLabel(darklineDiff.pagesCompared)} compared
                </span>
              )}
            </>
          ) : (
            <>
              <span className="tabular-nums">
                {darklineDiff.pagesCompared > 0
                  ? `${darklineDiff.pagesChanged} of ${pagesLabel(darklineDiff.pagesCompared)} changed`
                  : `${pagesLabel(darklineDiff.pagesChanged)} changed`}
              </span>
              {darklineDiff.addedWords > 0 && (
                <span className="tabular-nums">
                  <span
                    className="mr-1 inline-block size-2 rounded-sm bg-background-success/40"
                    aria-hidden="true"
                  />
                  +{darklineDiff.addedWords} added
                </span>
              )}
              {darklineDiff.removedWords > 0 && (
                <span className="tabular-nums">
                  <span
                    className="mr-1 inline-block size-2 rounded-sm bg-background-danger/30"
                    aria-hidden="true"
                  />
                  -{darklineDiff.removedWords} removed
                </span>
              )}
              {darklineDiff.movedBlocks > 0 && (
                <span className="tabular-nums">
                  <span
                    className="mr-1 inline-block size-2 rounded-sm bg-background-info/50"
                    aria-hidden="true"
                  />
                  {darklineDiff.movedBlocks}{' '}
                  {darklineDiff.movedBlocks === 1 ? 'moved block' : 'moved blocks'}
                </span>
              )}
              {darklineDiff.graphicsChangedPages.length > 0 && (
                <span className="tabular-nums">
                  <span
                    className="mr-1 inline-block size-2 rounded-sm bg-background-warning/60"
                    aria-hidden="true"
                  />
                  {darklineDiff.graphicsChangedPages.length} graphics changed
                </span>
              )}
              {darklineUnchangedCount > 0 && (
                <button
                  type="button"
                  onClick={() => setShowAllPages((prev) => !prev)}
                  className="ml-auto rounded-full border border-border-secondary bg-background-secondary px-2 py-0.5 text-[11px] font-medium text-text-secondary transition-colors hover:text-text-primary"
                >
                  {showAllPages
                    ? 'Changed pages only'
                    : `Show all pages (${darklineDiff.pages.length})`}
                </button>
              )}
            </>
          )}
        </div>
      ) : (
        totals && (
          <div className="flex flex-none items-center gap-3 px-4 pb-1 pt-2.5 text-xs text-text-tertiary">
            {totals.added === 0 && totals.removed === 0 ? (
              <span>The text is the same as now.</span>
            ) : (
              <>
                <span>
                  <span
                    className="mr-1 inline-block size-2 rounded-sm bg-background-success/40"
                    aria-hidden="true"
                  />
                  {wordsLabel(totals.added)} added since then
                </span>
                <span>
                  <span
                    className="mr-1 inline-block size-2 rounded-sm bg-background-danger/30"
                    aria-hidden="true"
                  />
                  {wordsLabel(totals.removed)} removed
                </span>
              </>
            )}
          </div>
        )
      )}
      {!darklineDiff && comparison?.note && (
        <p className="flex-none px-4 pt-1 text-xs text-text-tertiary">{comparison.note}</p>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3">
        {error ? (
          <p role="alert" className="text-xs leading-[18px] text-text-danger">
            {error}
          </p>
        ) : darklineDiff ? (
          <div className="mx-auto flex max-w-[72ch] flex-col gap-4">
            {darklineDiff.identical ? (
              <p className="text-xs text-text-tertiary">
                No text or visual differences between this version and the current PDF.
              </p>
            ) : visibleDarklinePages.length === 0 ? (
              <p className="text-xs text-text-tertiary">Differences detected in PDF structure.</p>
            ) : (
              visibleDarklinePages.map((page) => (
                <DarklinePageBlock key={page.page} page={page} />
              ))
            )}
          </div>
        ) : !sections ? (
          <p className="text-xs text-text-tertiary">Reading both versions…</p>
        ) : (
          <div className="mx-auto flex max-w-[72ch] flex-col gap-4">
            {sections.map((section) =>
              section.unchanged !== null ? (
                <p key={section.key} className="text-xs text-text-tertiary">
                  {section.unchanged}
                </p>
              ) : (
                <div key={section.key}>
                  {section.label !== null && (
                    <h3 className="mb-1 text-xs font-medium text-text-primary">{section.label}</h3>
                  )}
                  <DiffText parts={section.parts} />
                </div>
              )
            )}
          </div>
        )}
      </div>
    </section>
  );
}
