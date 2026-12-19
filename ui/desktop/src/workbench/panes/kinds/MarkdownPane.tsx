import { LoaderCircle } from 'lucide-react';
import MarkdownContent from '../../../components/MarkdownContent';
import { cn } from '../../../utils';
import { deskClass } from '../paneStyles';
import { useLoadedValue } from '../useLoadedValue';

export interface MarkdownPaneProps {
  /** The name of the document, for assistive technology. */
  title: string;
  /** Reads the text of the file. Keep its identity stable (`useCallback`). */
  loadText: () => Promise<string>;
  /** Change it when the file changes on disk. */
  revisionKey?: string | number;
  /** True for a plain text file: the text shows as it is, with no Markdown formatting. */
  plainText?: boolean;
}

/** A read-only sheet for notes and drafts in Markdown or plain text. */
export function MarkdownPane({
  title,
  loadText,
  revisionKey,
  plainText = false,
}: MarkdownPaneProps) {
  const loaded = useLoadedValue(loadText, revisionKey);

  return (
    <div
      tabIndex={0}
      role="region"
      aria-label={title}
      className={cn('@container h-full min-h-0 overflow-auto outline-none', deskClass)}
    >
      {loaded.status === 'loading' ? (
        <div className="flex h-full items-center justify-center gap-2 text-xs text-text-secondary">
          <LoaderCircle className="size-3.5 animate-spin" />
          Opening…
        </div>
      ) : loaded.status === 'failed' ? (
        <div className="flex h-full flex-col items-center justify-center gap-1 px-6 text-center">
          <p className="text-sm font-medium text-text-primary">This file cannot show here</p>
          <p className="max-w-xs text-xs leading-relaxed text-text-secondary">
            It was moved, or it cannot be read as text.
          </p>
        </div>
      ) : (
        <div className="p-5 @max-[520px]:p-2.5">
          <article className="mx-auto max-w-[680px] rounded-[4px] border-[0.5px] border-border-primary bg-background-primary px-9 pb-10 pt-8 text-text-primary shadow-sm @max-[520px]:px-5 @max-[520px]:pt-6">
            {plainText ? (
              <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed">
                {loaded.value}
              </pre>
            ) : (
              <MarkdownContent content={loaded.value} />
            )}
          </article>
        </div>
      )}
    </div>
  );
}
