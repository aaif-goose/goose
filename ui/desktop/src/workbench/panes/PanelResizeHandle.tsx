import { useRef, type KeyboardEvent, type PointerEvent, type RefObject } from 'react';
import { cn } from '../../utils';
import { clampPanelWidth, type PanelBounds } from './panelWidths';

const KEYBOARD_STEP = 16;

export interface PanelResizeHandleProps {
  /** The accessible name, for example "Width of the Agent panel". */
  label: string;
  /** The edge of the panel that the handle is on. */
  edge: 'left' | 'right';
  /** The width of the panel from the state, in px. */
  width: number;
  bounds: PanelBounds;
  /** The CSS variable that holds the width of the panel. */
  variable: string;
  /**
   * The element that has the variable. During a drag the handle writes the variable on it, one
   * time for each frame. React draws nothing until the drag ends.
   */
  containerRef: RefObject<HTMLElement | null>;
  /** The width that the panel shares with the documents, read when a change starts. */
  getAvailableWidth?: () => number | undefined;
  /** The drag ended, or a key or a double click changed the width. */
  onWidthChange: (width: number) => void;
  /** Optional drag-past-minimum collapse callback (e.g. for the collapsible chat sidebar). */
  onCollapse?: () => void;
  className?: string;
}

const COLLAPSE_DRAG_RATIO = 0.65;

/**
 * The line on the edge of a panel. Drag it, or use the arrow keys; a double click or Enter gives
 * the default width. It has no width of its own: the line lies on the border of the panel.
 */
export function PanelResizeHandle({
  label,
  edge,
  width,
  bounds,
  variable,
  containerRef,
  getAvailableWidth,
  onWidthChange,
  onCollapse,
  className,
}: PanelResizeHandleProps) {
  const dragRef = useRef<{
    frame: number;
    startX: number;
    startWidth: number;
    available: number | undefined;
    latest: number;
    willCollapse: boolean;
    moved: boolean;
  } | null>(null);

  // The panel grows when its handle moves away from it.
  const direction = edge === 'right' ? 1 : -1;

  const handlePointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    event.currentTarget.dataset.dragging = 'true';
    // While the pointer is captured, a page or a web view under it must not take the events.
    containerRef.current?.setAttribute('data-resizing', 'true');
    const available = getAvailableWidth?.();
    const startWidth = clampPanelWidth(bounds, width, available);
    dragRef.current = {
      frame: 0,
      startX: event.clientX,
      startWidth,
      available,
      latest: startWidth,
      willCollapse: false,
      moved: false,
    };
  };

  const handlePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    drag.moved = true;
    const rawWidth = drag.startWidth + direction * (event.clientX - drag.startX);
    const collapseThreshold = Math.round(bounds.min * COLLAPSE_DRAG_RATIO);
    drag.willCollapse = Boolean(onCollapse) && rawWidth < collapseThreshold;
    if (drag.willCollapse) {
      event.currentTarget.dataset.collapseReady = 'true';
    } else {
      delete event.currentTarget.dataset.collapseReady;
    }
    drag.latest = clampPanelWidth(bounds, rawWidth, drag.available);
    if (drag.frame) return;
    drag.frame = window.requestAnimationFrame(() => {
      drag.frame = 0;
      containerRef.current?.style.setProperty(variable, `${drag.latest}px`);
    });
  };

  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    dragRef.current = null;
    if (drag.frame) window.cancelAnimationFrame(drag.frame);
    delete event.currentTarget.dataset.dragging;
    delete event.currentTarget.dataset.collapseReady;
    containerRef.current?.removeAttribute('data-resizing');
    // A click with no move keeps the width, also when the window now shows the panel narrower.
    if (!drag.moved) return;
    if (drag.willCollapse && onCollapse) {
      containerRef.current?.style.setProperty(variable, `${width}px`);
      onCollapse();
      return;
    }
    containerRef.current?.style.setProperty(variable, `${drag.latest}px`);
    onWidthChange(drag.latest);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const available = getAvailableWidth?.();
    const shown = clampPanelWidth(bounds, width, available);
    let next: number | null = null;
    if (event.key === 'ArrowLeft') next = shown - direction * KEYBOARD_STEP;
    else if (event.key === 'ArrowRight') next = shown + direction * KEYBOARD_STEP;
    else if (event.key === 'Home') next = bounds.min;
    else if (event.key === 'End') next = bounds.max;
    else if (event.key === 'Enter') next = bounds.defaultWidth;
    if (next === null) return;
    event.preventDefault();
    onWidthChange(clampPanelWidth(bounds, next, available));
  };

  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuemin={bounds.min}
      aria-valuemax={bounds.max}
      aria-valuenow={width}
      tabIndex={0}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={() => onWidthChange(bounds.defaultWidth)}
      onKeyDown={handleKeyDown}
      className={cn(
        'relative z-[25] w-0 flex-none cursor-col-resize touch-none outline-none',
        // The 1px line lies on the border of the panel and shows on hover, focus and drag.
        'before:absolute before:inset-y-0 before:w-px before:bg-transparent before:transition-colors before:duration-150 before:content-[""]',
        'hover:before:bg-border-info focus-visible:before:bg-border-info data-[dragging=true]:before:bg-border-info',
        // A wider area to take the pointer, 4px on each side of the line.
        'after:absolute after:inset-y-0 after:content-[""]',
        edge === 'right'
          ? 'before:-left-px after:-left-[5px] after:-right-1'
          : 'before:left-0 after:-left-1 after:-right-[5px]',
        className
      )}
    />
  );
}
