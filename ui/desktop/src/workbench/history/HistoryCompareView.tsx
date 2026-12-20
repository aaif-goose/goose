import { useEffect, useMemo, useState } from 'react';
import { X } from 'lucide-react';
import type { HistoryVersion } from '../../history/historyTypes';
import { cn } from '../../utils';
import { openPdf, type PDFDocumentProxy } from '../pdf/pdfDocument';
import { linesFromTextItems, type TextItemLike } from '../pdf/pdfUtils';
import { smallIconButtonClass } from '../panes/paneStyles';
import { compareDocx } from './docxCompare';
import { formatHistoryTime, plainErrorMessage } from './historyFormat';
import { countChangedWords, diffWords, type WordDiffPart } from './wordDiff';

export type HistoryCompareKind = 'pdf' | 'text' | 'docx';

export interface HistoryCompareViewProps {
  documentLabel: string;
  kind: HistoryCompareKind;
  version: HistoryVersion;
  loadVersion: () => Promise<Uint8Array>;
  loadCurrent: () => Promise<Uint8Array>;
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

/**
 * The text of an earlier version compared with the file as it is now: added words are marked,
 * removed words are struck through. A PDF compares page by page, a Word file paragraph by
 * paragraph.
 */
export function HistoryCompareView({
  documentLabel,
  kind,
  version,
  loadVersion,
  loadCurrent,
  onClose,
  className,
}: HistoryCompareViewProps) {
  const [comparison, setComparison] = useState<Comparison | null>(null);
  const sections = comparison?.sections ?? null;
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let current = true;
    setComparison(null);
    setError(null);
    void (async () => {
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
  }, [kind, loadVersion, loadCurrent]);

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

      {totals && (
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
      )}
      {comparison?.note && (
        <p className="flex-none px-4 pt-1 text-xs text-text-tertiary">{comparison.note}</p>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3">
        {error ? (
          <p role="alert" className="text-xs leading-[18px] text-text-danger">
            {error}
          </p>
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
