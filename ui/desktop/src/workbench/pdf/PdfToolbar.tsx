import { type ReactNode, memo, useEffect, useState } from 'react';
import { ChevronDown, ChevronUp, Images, LoaderCircle, Minus, Plus } from 'lucide-react';
import { cn } from '../../utils';
import {
  pillButtonClass,
  smallIconButtonClass,
  toolLabelClass,
  toolRowClass,
} from '../panes/paneStyles';

import type { PdfPageOcrStatus } from './PdfPage';

interface PdfToolbarProps {
  pageCount: number;
  currentPage: number;
  onGoToPage: (page: number) => void;
  zoomPercent: number;
  isFitWidth: boolean;
  onFitWidth: () => void;
  onZoomIn: () => void;
  onZoomOut: () => void;
  /** Absent when the pane has no "Figures" action. */
  onFigures?: () => void;
  figuresBusy: boolean;
  /** Local Darkline OCR state for the current visible page. */
  ocrState?: PdfPageOcrStatus;
  /** Deprecated alias for `ocrState="ready"`. */
  isOcrPage?: boolean;
  /** Optional controls at the end of the toolbar (for example figure-box mode and annotations). */
  endSlot?: ReactNode;
}

function PageField({
  pageCount,
  currentPage,
  onGoToPage,
}: Pick<PdfToolbarProps, 'pageCount' | 'currentPage' | 'onGoToPage'>) {
  const [draft, setDraft] = useState<string | null>(null);

  useEffect(() => setDraft(null), [currentPage]);

  const applyDraft = () => {
    const page = Number.parseInt(draft ?? '', 10);
    setDraft(null);
    if (Number.isInteger(page)) onGoToPage(Math.min(pageCount, Math.max(1, page)));
  };

  return (
    <label className="flex min-w-0 items-center gap-1 tabular-nums">
      <span className="flex-none @max-[366px]:hidden">Page</span>
      <input
        type="text"
        inputMode="numeric"
        aria-label={`Page, of ${pageCount}`}
        value={draft ?? String(currentPage)}
        onChange={(event) => setDraft(event.target.value.replace(/\D/g, ''))}
        onFocus={(event) => event.target.select()}
        onBlur={applyDraft}
        onKeyDown={(event) => {
          if (event.key === 'Enter') event.currentTarget.blur();
          if (event.key === 'Escape') {
            setDraft(null);
            event.currentTarget.blur();
          }
        }}
        style={{ width: `calc(${Math.max(2, String(pageCount).length)}ch + 12px)` }}
        className="h-6 flex-none rounded-md bg-transparent text-center font-medium text-text-primary outline-none transition-colors hover:bg-background-tertiary focus:bg-background-tertiary"
      />
      {/* The only part that gives way when a very long page count or annotation count fills the row. */}
      <span className="min-w-0 truncate">/ {pageCount}</span>
    </label>
  );
}

/**
 * The toolbar gives way in steps before a control can go out of view. The limits are the width of
 * the row without its 20px of padding, measured with a 4-digit page count and a 2-digit count of
 * annotations: "Fit width" goes first (the zoom percent does the same), then the labels of
 * "Figures", "Box" and "Annotations", the page arrows, the word "Page", the zoom percent, and last
 * the zoom buttons. The page field and the three end buttons stay.
 */
function PdfToolbarInner({
  pageCount,
  currentPage,
  onGoToPage,
  zoomPercent,
  isFitWidth,
  onFitWidth,
  onZoomIn,
  onZoomOut,
  onFigures,
  figuresBusy,
  ocrState,
  isOcrPage = false,
  endSlot,
}: PdfToolbarProps) {
  const resolvedOcrState: PdfPageOcrStatus = ocrState ?? (isOcrPage ? 'ready' : 'idle');

  return (
    <div className={toolRowClass} role="toolbar" aria-label="PDF controls">
      <PageField pageCount={pageCount} currentPage={currentPage} onGoToPage={onGoToPage} />
      <div className="flex flex-none items-center @max-[418px]:hidden">
        <button
          type="button"
          className={smallIconButtonClass}
          onClick={() => onGoToPage(currentPage - 1)}
          disabled={currentPage <= 1}
          title="Previous page"
          aria-label="Previous page"
        >
          <ChevronUp className="size-3.5" />
        </button>
        <button
          type="button"
          className={smallIconButtonClass}
          onClick={() => onGoToPage(currentPage + 1)}
          disabled={currentPage >= pageCount}
          title="Next page"
          aria-label="Next page"
        >
          <ChevronDown className="size-3.5" />
        </button>
      </div>

      {resolvedOcrState === 'loading' && (
        <span
          role="status"
          aria-live="polite"
          className="ml-1 inline-flex h-[18px] flex-none select-none items-center gap-1 rounded-full border border-border-secondary bg-background-secondary px-1.5 text-[10px] font-medium tracking-wide text-text-secondary @max-[340px]:hidden"
          title="Recognizing scanned text locally via Darkline…"
        >
          <LoaderCircle className="size-2.5 animate-spin" aria-hidden="true" />
          OCR…
        </span>
      )}
      {resolvedOcrState === 'ready' && (
        <span
          className="ml-1 inline-flex h-[18px] flex-none select-none items-center rounded-full border border-emerald-500/30 bg-emerald-500/10 px-1.5 text-[10px] font-medium tracking-wide text-emerald-700 dark:text-emerald-300 @max-[340px]:hidden"
          title="Text recognized locally via Darkline — select, copy, annotate, or ask agent"
        >
          OCR
        </span>
      )}

      <div className="min-w-0 flex-1" />

      <button
        type="button"
        className={cn(
          pillButtonClass,
          'h-6 px-2 @max-[634px]:hidden',
          isFitWidth && 'bg-background-tertiary text-text-primary'
        )}
        aria-pressed={isFitWidth}
        onClick={onFitWidth}
        title="Fit the page to the width of the pane"
      >
        Fit width
      </button>
      <button
        type="button"
        className={cn(smallIconButtonClass, '@max-[272px]:hidden')}
        onClick={onZoomOut}
        title="Zoom out"
        aria-label="Zoom out"
      >
        <Minus className="size-3.5" />
      </button>
      <button
        type="button"
        className="h-6 min-w-[42px] flex-none rounded-md px-1 text-center font-medium tabular-nums text-text-primary transition-colors hover:bg-background-tertiary @max-[318px]:hidden"
        onClick={onFitWidth}
        title="Zoom. Click to fit the width"
        aria-label={`Zoom ${zoomPercent} percent. Fit the width`}
      >
        {zoomPercent}%
      </button>
      <button
        type="button"
        className={cn(smallIconButtonClass, '@max-[272px]:hidden')}
        onClick={onZoomIn}
        title="Zoom in"
        aria-label="Zoom in"
      >
        <Plus className="size-3.5" />
      </button>

      {(onFigures || endSlot) && (
        <span className="mx-1 h-4 w-px flex-none bg-border-secondary" aria-hidden="true" />
      )}

      {onFigures && (
        <button
          type="button"
          className={cn(pillButtonClass, 'h-6 px-2')}
          onClick={onFigures}
          disabled={figuresBusy}
          title="Open the drawings of this PDF beside it"
          aria-label="Figures"
        >
          {figuresBusy ? (
            <LoaderCircle className="size-3.5 animate-spin" />
          ) : (
            <Images className="size-3.5 text-text-tertiary" />
          )}
          <span className={toolLabelClass}>Figures</span>
        </button>
      )}

      {endSlot}
    </div>
  );
}

export const PdfToolbar = memo(PdfToolbarInner);
