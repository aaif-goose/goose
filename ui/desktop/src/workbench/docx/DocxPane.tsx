import { useEffect, useMemo, useState } from 'react';
import { Check, ExternalLink, LoaderCircle } from 'lucide-react';
import { cn } from '../../utils';
import { deskClass, pillButtonClass, toolRowClass } from '../panes/paneStyles';
import { useLoadedValue } from '../panes/useLoadedValue';
import { sanitizeDocxHtml } from './sanitizeDocxHtml';
import './docxSheet.css';

export interface DocxHtml {
  /** The HTML that mammoth made from the file. The pane cleans it before it shows. */
  html: string;
  warnings?: string[];
}

export interface DocxPaneProps {
  /** The name of the document, for assistive technology. */
  title: string;
  /**
   * Reads the .docx and converts it with mammoth. The IPC `read-workspace-document` does both in
   * the main process. Keep its identity stable (`useCallback`): a new function loads again.
   */
  loadHtml: () => Promise<DocxHtml>;
  /** Change it when the file is saved (its modified time): the pane then shows the new text. */
  revisionKey?: string | number;
  /** Without it, no "Open in Word" button shows. */
  onOpenInWord?: () => void;
}

const UPDATED_NOTE_MS = 6000;

/** A read-only view of a Word file. The attorney types in Word; this pane follows each save. */
export function DocxPane({ title, loadHtml, revisionKey, onOpenInWord }: DocxPaneProps) {
  const loaded = useLoadedValue(loadHtml, revisionKey);
  const reloads = loaded.status === 'ready' ? loaded.reloads : 0;
  const [showUpdated, setShowUpdated] = useState(false);

  useEffect(() => {
    if (reloads === 0) return undefined;
    setShowUpdated(true);
    const timer = window.setTimeout(() => setShowUpdated(false), UPDATED_NOTE_MS);
    return () => window.clearTimeout(timer);
  }, [reloads]);

  const html = useMemo(
    () => (loaded.status === 'ready' ? sanitizeDocxHtml(loaded.value.html) : ''),
    [loaded]
  );

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col">
      <div className={toolRowClass}>
        <span className="@max-[260px]:hidden">Read only</span>
        <span
          role="status"
          className={cn(
            'ml-2 flex min-w-0 items-center gap-1 text-text-secondary transition-opacity duration-300',
            showUpdated ? 'opacity-100' : 'opacity-0'
          )}
        >
          {showUpdated && (
            <>
              <Check className="size-3.5 flex-none text-text-success" />
              <span className="truncate">Updated from Word</span>
            </>
          )}
        </span>
        <div className="min-w-0 flex-1" />
        {onOpenInWord && (
          <button
            type="button"
            className={cn(pillButtonClass, 'h-6 px-2')}
            onClick={onOpenInWord}
            title="Type in Word. This pane shows each save"
          >
            <ExternalLink className="size-3.5 text-text-tertiary" />
            Open in Word
          </button>
        )}
      </div>

      <div
        tabIndex={0}
        role="region"
        aria-label={title}
        className={cn('@container min-h-0 flex-1 overflow-auto outline-none', deskClass)}
      >
        {loaded.status === 'loading' ? (
          <div className="flex h-full items-center justify-center gap-2 text-xs text-text-secondary">
            <LoaderCircle className="size-3.5 animate-spin" />
            Opening…
          </div>
        ) : loaded.status === 'failed' ? (
          <div className="flex h-full flex-col items-center justify-center gap-1 px-6 text-center">
            <p className="text-sm font-medium text-text-primary">This document cannot show here</p>
            <p className="max-w-xs text-xs leading-relaxed text-text-secondary">
              Word can have it open and locked, or the file is not a Word document.
              {onOpenInWord ? ' Open it in Word to check it.' : ''}
            </p>
          </div>
        ) : (
          <div className="p-5 @max-[520px]:p-2.5">
            {html ? (
              <article
                className="pb-docx-sheet mx-auto max-w-[680px] rounded-[4px] border-[0.5px] border-border-primary bg-background-primary px-9 pb-10 pt-8 text-text-primary shadow-sm @max-[520px]:px-5 @max-[520px]:pt-6"
                // The HTML passed `sanitizeDocxHtml`: plain elements only, no script, no link target.
                dangerouslySetInnerHTML={{ __html: html }}
              />
            ) : (
              <p className="py-10 text-center text-xs text-text-secondary">
                This document has no text yet.
              </p>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
