import {
  useRef,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
  type RefObject,
} from 'react';
import { cn } from '../../utils';
import { DEFAULT_SPLIT, MAX_SPLIT, MIN_SPLIT } from './paneReducer';

export const SPLIT_VARIABLE = '--pane-split';
const KEYBOARD_STEP = 0.02;

export interface PaneDividerProps {
  /** The share of the width that the first pane takes, from the state. */
  split: number;
  /**
   * The element that holds the two panes. During a drag the divider writes the CSS variable
   * `--pane-split` on it, one time for each frame. React draws nothing until the drag ends.
   */
  containerRef: RefObject<HTMLElement | null>;
  /** The drag ended, or a key moved the divider. */
  onSplitChange: (split: number) => void;
  /** The place for the two place-link arrows (Milestone 2). It sits on the middle of the line. */
  children?: ReactNode;
}

function clamp(split: number): number {
  return Math.min(MAX_SPLIT, Math.max(MIN_SPLIT, split));
}

/** The line between two panes. Drag it, or use the arrow keys; a double click makes the panes equal. */
export function PaneDivider({ split, containerRef, onSplitChange, children }: PaneDividerProps) {
  const dragRef = useRef<{ frame: number; latest: number } | null>(null);

  const splitAt = (clientX: number): number | null => {
    const container = containerRef.current;
    if (!container) return null;
    const rect = container.getBoundingClientRect();
    return rect.width > 0 ? clamp((clientX - rect.left) / rect.width) : null;
  };

  const handlePointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || (event.target as HTMLElement).closest('[data-divider-slot]')) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    event.currentTarget.dataset.dragging = 'true';
    // While the pointer is captured, a page or a web view under it must not take the events.
    containerRef.current?.setAttribute('data-resizing', 'true');
    dragRef.current = { frame: 0, latest: split };
  };

  const handlePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    const next = drag ? splitAt(event.clientX) : null;
    if (!drag || next === null) return;
    drag.latest = next;
    if (drag.frame) return;
    drag.frame = window.requestAnimationFrame(() => {
      drag.frame = 0;
      containerRef.current?.style.setProperty(SPLIT_VARIABLE, String(drag.latest));
    });
  };

  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    dragRef.current = null;
    if (drag.frame) window.cancelAnimationFrame(drag.frame);
    delete event.currentTarget.dataset.dragging;
    containerRef.current?.removeAttribute('data-resizing');
    containerRef.current?.style.setProperty(SPLIT_VARIABLE, String(drag.latest));
    onSplitChange(drag.latest);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    let next: number | null = null;
    if (event.key === 'ArrowLeft') next = split - KEYBOARD_STEP;
    else if (event.key === 'ArrowRight') next = split + KEYBOARD_STEP;
    else if (event.key === 'Home') next = MIN_SPLIT;
    else if (event.key === 'End') next = MAX_SPLIT;
    else if (event.key === 'Enter') next = DEFAULT_SPLIT;
    if (next === null) return;
    event.preventDefault();
    onSplitChange(clamp(next));
  };

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label="Width of the two panes"
      aria-valuemin={Math.round(MIN_SPLIT * 100)}
      aria-valuemax={Math.round(MAX_SPLIT * 100)}
      aria-valuenow={Math.round(split * 100)}
      tabIndex={0}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={() => onSplitChange(DEFAULT_SPLIT)}
      onKeyDown={handleKeyDown}
      className={cn(
        'group relative z-[5] w-px flex-none cursor-col-resize touch-none bg-border-secondary outline-none transition-colors duration-150',
        'hover:bg-border-info focus-visible:bg-border-info data-[dragging=true]:bg-border-info',
        // A wider area to take the pointer, on both sides of the 1px line.
        'after:absolute after:inset-y-0 after:-left-1 after:-right-1 after:content-[""]'
      )}
    >
      {children ? (
        <div
          data-divider-slot
          className="absolute left-1/2 top-1/2 z-[2] grid -translate-x-1/2 -translate-y-1/2 cursor-default gap-1"
        >
          {children}
        </div>
      ) : null}
    </div>
  );
}
