import { MessageSquare, SquareDashed } from 'lucide-react';
import { cn } from '../../utils';
import { pillButtonClass, toolLabelClass } from '../panes/paneStyles';

export interface PdfAnnotationToolsProps {
  boxMode: boolean;
  onToggleBoxMode: () => void;
  /** True when the annotations drawer shows this PDF. */
  annotationsOpen: boolean;
  /** The number of open annotations of this PDF. */
  openCount: number;
  onToggleAnnotations: () => void;
}

/**
 * The "Box" and "Annotations" buttons at the end of the PDF toolbar. In a narrow toolbar each one
 * stays as its icon (and the count of open annotations), with its name in `aria-label`.
 */
export function PdfAnnotationTools({
  boxMode,
  onToggleBoxMode,
  annotationsOpen,
  openCount,
  onToggleAnnotations,
}: PdfAnnotationToolsProps) {
  return (
    <>
      <button
        type="button"
        className={cn(
          pillButtonClass,
          'h-6 px-2',
          boxMode && 'bg-background-tertiary text-text-primary'
        )}
        aria-pressed={boxMode}
        aria-label="Box"
        onClick={onToggleBoxMode}
        title="Draw a figure box on the page (or hold Shift and drag)"
        data-testid="pdf-box-mode-button"
      >
        <SquareDashed className="size-3.5 text-text-tertiary" aria-hidden="true" />
        <span className={toolLabelClass}>Box</span>
      </button>
      <button
        type="button"
        className={cn(
          pillButtonClass,
          'h-6 px-2',
          annotationsOpen && 'bg-background-tertiary text-text-primary'
        )}
        aria-pressed={annotationsOpen}
        aria-label={openCount > 0 ? `Annotations (${openCount} open)` : 'Annotations'}
        onClick={onToggleAnnotations}
        title="Toggle annotations drawer"
        data-testid="pdf-annotations-button"
      >
        <MessageSquare className="size-3.5 text-text-tertiary" aria-hidden="true" />
        <span className={toolLabelClass}>Annotations</span>
        {openCount > 0 && (
          <span className="inline-flex min-w-[16px] items-center justify-center rounded-full bg-background-secondary px-1 text-[11px] font-medium tabular-nums text-text-secondary">
            {openCount}
          </span>
        )}
      </button>
    </>
  );
}
