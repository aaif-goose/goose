import {
  type CSSProperties,
  type ReactNode,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { CircleDot, MessageSquare, Quote, TriangleAlert } from 'lucide-react';
import { cn } from '../../utils';
import type { PdfPageOverlayContext } from '../pdf/PdfPage';
import {
  AnnotationOverlayStore,
  type OverlayCallbacks,
  type PageAnnotation,
  type PdfFlashRequest,
  type PendingSelection,
} from './annotationOverlayStore';
import { isOnOtherVersion } from './annotationOps';
import {
  type AnnotationDraft,
  type AnnotationRecord,
  type QuadRect,
  quadToRect,
  rectToQuad,
  unionOfQuads,
} from './annotationTypes';
import {
  type TextLayerText,
  type TextSegment,
  anchorFromSelection,
  cropCanvasRegionToPng,
  locateQuoteInSpans,
  measureSegmentsInTextLayer,
} from './quoteAnchor';
import './annotations.css';

// ───── The hook: what the shell gives to `PdfPane` ─────

export interface PdfAnnotationOverlayOptions {
  /** The path of the PDF of this pane, relative to the matter folder. */
  document: string;
  /**
   * The SHA-256 of the file as it is now. With it, an annotation of an older version is found
   * again by its quote, or shows "not found in this version". Without it, each passage is found
   * by its quote.
   */
  sha256?: string;
  /** The annotations of the matter, or only those of this document. Keep the list in its order. */
  annotations: readonly AnnotationRecord[];
  /** The annotation whose thread is open. Its mark is stronger. */
  activeAnnotationId?: string | null;
  /** Show a place for a moment: an annotation, or the passage of a source chip. */
  flash?: PdfFlashRequest | null;
  /** True: a drag on a page draws a figure box. Shift + drag draws one at each time. */
  boxMode?: boolean;
  /** The layer asks to end box mode: a box was drawn, or the person pressed Escape. */
  onBoxModeChange?: (on: boolean) => void;
  /** A click on a mark. Open its thread. */
  onOpenAnnotation?: (annotation: AnnotationRecord) => void;
  /** "Comment" with its text. Make the annotation with this first comment. */
  onComment?: (draft: AnnotationDraft, body: string) => void;
  /** "Ask the agent" on a selection or a box. Make the annotation, then fill the composer. */
  onAskAgent?: (draft: AnnotationDraft) => void;
  /** Given only while an addition waits for a passage: "Use as basis" then shows on a selection. */
  onUseAsBasis?: (draft: AnnotationDraft) => void;
}

export interface PdfAnnotationOverlayApi {
  /** For `PdfPane` `renderPageOverlay`. It never changes. */
  renderPageOverlay: (page: PdfPageOverlayContext) => ReactNode;
  /** For `PdfPane` `onPageTextReady`. It never changes. */
  onPageTextReady: (pageNumber: number, textLayer: HTMLElement) => void;
  /**
   * The PNG crop of a figure annotation from the page as it is drawn now, for "Ask the agent"
   * from the drawer. Null when its page is not drawn.
   */
  cropFigure: (annotation: AnnotationRecord) => string | null;
  store: AnnotationOverlayStore;
}

const PAGE_SELECTOR = '.pb-pdf-page';
const UI_CLASS = 'pb-anno-ui';
const UI_SELECTOR = `.${UI_CLASS}`;
const MIN_BOX_PIXELS = 10;
const FLASH_MS = 1700;
const NOTICE_MS = 5000;

function textLayerOf(node: Node | null): HTMLElement | null {
  const element = node instanceof Element ? node : (node?.parentElement ?? null);
  return element?.closest<HTMLElement>('.textLayer') ?? null;
}

function pageCanvasOf(pageElement: Element): HTMLCanvasElement | null {
  return pageElement.querySelector<HTMLCanvasElement>('.pb-pdf-canvas-host > canvas');
}

export function usePdfAnnotationOverlay(
  options: PdfAnnotationOverlayOptions
): PdfAnnotationOverlayApi {
  const [store] = useState(() => new AnnotationOverlayStore());
  const {
    document: documentPath,
    sha256,
    annotations,
    activeAnnotationId = null,
    flash = null,
    boxMode = false,
    onBoxModeChange,
    onOpenAnnotation,
    onComment,
    onAskAgent,
    onUseAsBasis,
  } = options;

  useLayoutEffect(() => {
    const callbacks: OverlayCallbacks = {
      onBoxModeChange,
      onOpenAnnotation,
      onComment,
      onAskAgent,
      onUseAsBasis,
    };
    store.callbacks = callbacks;
    store.setInputs({
      document: documentPath,
      sha256,
      annotations,
      activeAnnotationId,
      flash,
      boxMode,
    });
  });

  // One set of listeners for the pane: a text selection that ends on a page of this pane.
  useEffect(() => {
    const dropPassageMenu = () => {
      const pending = store.getPending();
      if (pending && pending.mode === 'menu' && pending.anchor.kind === 'passage') {
        store.setPending(null);
      }
    };

    const readSelection = () => {
      if (store.getPending()?.mode === 'comment') return;
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed || selection.rangeCount === 0) {
        dropPassageMenu();
        return;
      }
      const range = selection.getRangeAt(0);
      const layer = textLayerOf(range.startContainer) ?? textLayerOf(range.endContainer);
      const page = layer ? store.pageOfTextLayer(layer) : null;
      if (!layer || page === null) {
        dropPassageMenu();
        return;
      }
      if (!store.canAnnotate) return;
      const size = store.getPageSize(page);
      const pageElement = layer.closest(PAGE_SELECTOR);
      const pageText = store.getPageText(page);
      if (!size || !pageElement || !pageText) return;

      const scale = pageElement.getBoundingClientRect().width / size.width;
      const anchor = anchorFromSelection(range, layer, scale, pageText);
      const bounds = anchor ? unionOfQuads(anchor.quads) : null;
      if (!anchor || !bounds) {
        dropPassageMenu();
        return;
      }
      store.setPending({
        page,
        anchor: {
          kind: 'passage',
          page,
          quads: anchor.quads,
          quote: anchor.quote,
          prefix: anchor.prefix,
          suffix: anchor.suffix,
        },
        bounds,
        mode: 'menu',
      });
    };

    let timer = 0;
    const readSoon = () => {
      window.clearTimeout(timer);
      // The browser sets the final selection after the event.
      timer = window.setTimeout(readSelection, 0);
    };
    const onPointerUp = (event: Event) => {
      if (event.target instanceof Element && event.target.closest(UI_SELECTOR)) return;
      readSoon();
    };
    const onKeyUp = (event: KeyboardEvent) => {
      if (event.key === 'Shift' || event.shiftKey) readSoon();
    };
    const onSelectionChange = () => {
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed) dropPassageMenu();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (store.getPending()) store.setPending(null);
      else if (store.boxMode) store.callbacks.onBoxModeChange?.(false);
    };

    document.addEventListener('pointerup', onPointerUp, true);
    document.addEventListener('keyup', onKeyUp);
    document.addEventListener('keydown', onKeyDown);
    document.addEventListener('selectionchange', onSelectionChange);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener('pointerup', onPointerUp, true);
      document.removeEventListener('keyup', onKeyUp);
      document.removeEventListener('keydown', onKeyDown);
      document.removeEventListener('selectionchange', onSelectionChange);
    };
  }, [store]);

  const renderPageOverlay = useCallback(
    (page: PdfPageOverlayContext) => (
      <PdfAnnotationOverlay
        store={store}
        pageNumber={page.pageNumber}
        width={page.width}
        height={page.height}
      />
    ),
    [store]
  );

  const onPageTextReady = useCallback(
    (pageNumber: number, textLayer: HTMLElement) => store.notifyTextReady(pageNumber, textLayer),
    [store]
  );

  const cropFigure = useCallback(
    (annotation: AnnotationRecord) => {
      const rect = quadToRect(annotation.anchor.quads[0]);
      const page = annotation.anchor.page;
      const size = store.getPageSize(page);
      const pageElement = store.getPageElement(page);
      const canvas = pageElement ? pageCanvasOf(pageElement) : null;
      if (!rect || !size || !canvas) return null;
      return cropCanvasRegionToPng(canvas, rect, canvas.width / size.width);
    },
    [store]
  );

  return useMemo(
    () => ({ renderPageOverlay, onPageTextReady, cropFigure, store }),
    [renderPageOverlay, onPageTextReady, cropFigure, store]
  );
}

/** The ids of the annotations whose passage is not in this version of the file. For the drawer. */
export function useMissingAnnotationIds(store: AnnotationOverlayStore): ReadonlySet<string> {
  return useSyncExternalStore(store.subscribe, store.getMissingIds);
}

// ───── Where an annotation is on the page ─────

type Placement = { status: 'placed'; quads: number[][] } | { status: 'waiting' | 'missing' };

interface Mark extends PageAnnotation {
  placement: Placement;
}

function validQuads(quads: readonly number[][]): number[][] {
  const valid: number[][] = [];
  for (const quad of quads) {
    const rect = quadToRect(quad);
    if (rect) valid.push(rectToQuad(rect));
  }
  return valid;
}

function measure(
  pageText: TextLayerText,
  segments: readonly TextSegment[],
  pageWidth: number
): number[][] {
  const pageElement = pageText.layer.closest(PAGE_SELECTOR) ?? pageText.layer;
  const scale = pageElement.getBoundingClientRect().width / pageWidth;
  return measureSegmentsInTextLayer(pageText, segments, scale);
}

function placeAnnotation(
  annotation: AnnotationRecord,
  store: AnnotationOverlayStore,
  pageWidth: number
): Placement {
  const { anchor } = annotation;
  const stored = validQuads(anchor.quads);
  const quote = anchor.quote?.trim();

  // A box has no text: it stays at its place on the page.
  if (anchor.kind === 'figure' || !quote) {
    return stored.length > 0 ? { status: 'placed', quads: stored } : { status: 'missing' };
  }

  // The same version of the file: the place of the selection is still correct.
  const made = annotation.sha256 ?? anchor.sha256;
  const isSameVersion = Boolean(
    made && store.sha256 && !isOnOtherVersion(annotation, store.sha256)
  );
  if (isSameVersion && stored.length > 0) return { status: 'placed', quads: stored };

  // Another version, or a version that is not known: the quote decides. It never moves to
  // a place where the quote is not.
  const page = anchor.page;
  if (!store.isTextReady(page)) return { status: 'waiting' };
  const pageText = store.getPageText(page);
  if (!pageText) return { status: 'missing' };
  const location = locateQuoteInSpans(pageText.spans, {
    quote,
    prefix: anchor.prefix,
    suffix: anchor.suffix,
  });
  if (!location.found) return { status: 'missing' };
  const quads = measure(pageText, location.segments, pageWidth);
  if (quads.length > 0) return { status: 'placed', quads };
  return stored.length > 0 ? { status: 'placed', quads: stored } : { status: 'missing' };
}

type FlashView =
  | { found: true; quads: number[][]; ring: boolean }
  | { found: false }
  /** The text of the page is not in the DOM yet. */
  | null;

function placeFlash(
  flash: PdfFlashRequest | null,
  marks: readonly Mark[],
  store: AnnotationOverlayStore,
  pageNumber: number,
  pageWidth: number
): FlashView {
  if (!flash) return null;
  if (flash.annotationId) {
    const mark = marks.find((item) => item.annotation.id === flash.annotationId);
    if (!mark || mark.placement.status === 'waiting') return null;
    return mark.placement.status === 'placed'
      ? { found: true, quads: mark.placement.quads, ring: true }
      : { found: false };
  }
  const quote = flash.quote?.trim();
  if (!quote) return { found: true, quads: [], ring: false };
  if (!store.isTextReady(pageNumber)) return null;
  const pageText = store.getPageText(pageNumber);
  if (!pageText) return { found: false };
  const location = locateQuoteInSpans(pageText.spans, {
    quote,
    prefix: flash.prefix,
    suffix: flash.suffix,
  });
  if (location.found) {
    return { found: true, quads: measure(pageText, location.segments, pageWidth), ring: false };
  }
  // A source chip has a page and a quote only. When the quote is on the page more than once,
  // each of its places shows: the layer does not choose one.
  if (location.reason === 'ambiguous') {
    const quads = location.candidates.flatMap((segments) => measure(pageText, segments, pageWidth));
    return { found: true, quads, ring: false };
  }
  return { found: false };
}

function quadStyle(quad: readonly number[]): CSSProperties {
  return {
    left: `calc(var(--pdf-scale) * ${quad[0]}px)`,
    top: `calc(var(--pdf-scale) * ${quad[1]}px)`,
    width: `calc(var(--pdf-scale) * ${quad[2]}px)`,
    height: `calc(var(--pdf-scale) * ${quad[3]}px)`,
  };
}

function pointStyle(x: number, y: number): CSSProperties {
  return {
    left: `calc(var(--pdf-scale) * ${x}px)`,
    top: `calc(var(--pdf-scale) * ${y}px)`,
  };
}

function markLabel({ annotation, number }: PageAnnotation): string {
  const what =
    annotation.anchor.kind === 'figure'
      ? 'figure box'
      : `"${(annotation.anchor.quote ?? '').slice(0, 80)}"`;
  const state = annotation.state === 'resolved' ? ', resolved' : '';
  return `Annotation ${number}${state}: ${what}. Open its thread`;
}

function containsPoint(quads: readonly number[][], x: number, y: number): boolean {
  return quads.some(
    (quad) => x >= quad[0] && x <= quad[0] + quad[2] && y >= quad[1] && y <= quad[1] + quad[3]
  );
}

// ───── The layer of one page ─────

interface PdfAnnotationOverlayProps {
  store: AnnotationOverlayStore;
  pageNumber: number;
  /** The size of the page in PDF points, as it shows. */
  width: number;
  height: number;
}

function PdfAnnotationOverlayInner({
  store,
  pageNumber,
  width,
  height,
}: PdfAnnotationOverlayProps) {
  const rootRef = useRef<HTMLDivElement | null>(null);
  const drawBoxRef = useRef<HTMLDivElement | null>(null);
  const flashRef = useRef<HTMLElement | null>(null);
  const skipClickRef = useRef(false);

  const getSnapshot = useCallback(() => store.getPageSnapshot(pageNumber), [store, pageNumber]);
  const snapshot = useSyncExternalStore(store.subscribe, getSnapshot);
  const { items, textVersion, activeId, flash, pending, boxMode, sha256, canAnnotate } = snapshot;

  useLayoutEffect(() => {
    store.setPageSize(pageNumber, width, height);
  }, [store, pageNumber, width, height]);

  const marks = useMemo<Mark[]>(
    () =>
      items.map((item) => ({ ...item, placement: placeAnnotation(item.annotation, store, width) })),
    // `textVersion` and `sha256` are read through the store.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [items, store, width, textVersion, sha256]
  );
  const marksRef = useRef(marks);
  marksRef.current = marks;

  const flashView = useMemo(
    () => placeFlash(flash, marks, store, pageNumber, width),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [flash, marks, store, pageNumber, width, textVersion]
  );

  const missing = useMemo(
    () => marks.filter((mark) => mark.placement.status === 'missing'),
    [marks]
  );
  const isWaiting = marks.some((mark) => mark.placement.status === 'waiting');
  useEffect(() => {
    // A page whose text is not read yet keeps its last answer.
    if (isWaiting) return;
    store.reportMissing(
      pageNumber,
      missing.map((mark) => mark.annotation.id)
    );
  }, [store, pageNumber, missing, isWaiting]);

  // The flash: bring the place into view once, then end it.
  const flashId = flash?.requestId;
  const flashFound = flashView?.found;
  useEffect(() => {
    if (flashId === undefined || flashFound === undefined) return undefined;
    const target = flashRef.current;
    if (flashFound && target && typeof target.scrollIntoView === 'function') {
      target.scrollIntoView({ block: 'center', inline: 'nearest' });
    }
    const timer = window.setTimeout(
      () => store.finishFlash(flashId),
      flashFound ? FLASH_MS : NOTICE_MS
    );
    return () => window.clearTimeout(timer);
  }, [store, flashId, flashFound]);

  // A click on a passage opens its thread. The quads let the pointer through, so that the text
  // of an annotated passage stays selectable.
  useEffect(() => {
    const pageElement = rootRef.current?.closest<HTMLElement>(PAGE_SELECTOR);
    if (!pageElement) return undefined;
    const onClick = (event: MouseEvent) => {
      if (event.defaultPrevented || event.button !== 0 || event.shiftKey) return;
      if (skipClickRef.current) return;
      if (event.target instanceof Element && event.target.closest(UI_SELECTOR)) return;
      const selection = window.getSelection();
      if (selection && !selection.isCollapsed) return;
      const rect = pageElement.getBoundingClientRect();
      if (rect.width <= 0) return;
      const scale = rect.width / width;
      const x = (event.clientX - rect.left) / scale;
      const y = (event.clientY - rect.top) / scale;
      const hits = marksRef.current.filter(
        (mark) =>
          mark.annotation.anchor.kind === 'passage' &&
          mark.placement.status === 'placed' &&
          containsPoint(mark.placement.quads, x, y)
      );
      const hit = hits.find((mark) => mark.annotation.state === 'open') ?? hits[0];
      if (hit) store.callbacks.onOpenAnnotation?.(hit.annotation);
    };
    pageElement.addEventListener('click', onClick);
    return () => pageElement.removeEventListener('click', onClick);
  }, [store, width]);

  // A figure box: Shift + drag, or a drag in box mode. The box follows the pointer with style
  // writes on one element; React draws nothing until the pointer goes up.
  useEffect(() => {
    const pageElement = rootRef.current?.closest<HTMLElement>(PAGE_SELECTOR);
    const box = drawBoxRef.current;
    if (!pageElement || !box) return undefined;

    let drag: { pointerId: number; startX: number; startY: number } | null = null;

    const place = (event: globalThis.PointerEvent) => {
      const rect = pageElement.getBoundingClientRect();
      const clampX = (value: number) => Math.min(rect.width, Math.max(0, value - rect.left));
      const clampY = (value: number) => Math.min(rect.height, Math.max(0, value - rect.top));
      const x0 = clampX(drag?.startX ?? event.clientX);
      const y0 = clampY(drag?.startY ?? event.clientY);
      const x1 = clampX(event.clientX);
      const y1 = clampY(event.clientY);
      const area = {
        x: Math.min(x0, x1),
        y: Math.min(y0, y1),
        width: Math.abs(x1 - x0),
        height: Math.abs(y1 - y0),
        pageWidth: rect.width,
      };
      box.style.left = `${area.x}px`;
      box.style.top = `${area.y}px`;
      box.style.width = `${area.width}px`;
      box.style.height = `${area.height}px`;
      return area;
    };

    const end = () => {
      if (drag && pageElement.hasPointerCapture(drag.pointerId)) {
        pageElement.releasePointerCapture(drag.pointerId);
      }
      drag = null;
      box.style.display = 'none';
      pageElement.removeEventListener('pointermove', onPointerMove);
      pageElement.removeEventListener('pointerup', onPointerUp);
      pageElement.removeEventListener('pointercancel', end);
      document.removeEventListener('keydown', onKeyDown, true);
    };

    const onPointerMove = (event: globalThis.PointerEvent) => {
      if (drag && event.pointerId === drag.pointerId) place(event);
    };

    const onPointerUp = (event: globalThis.PointerEvent) => {
      if (!drag || event.pointerId !== drag.pointerId) return;
      const area = place(event);
      end();
      // The click that follows this drag is not a click on a mark.
      skipClickRef.current = true;
      window.setTimeout(() => {
        skipClickRef.current = false;
      }, 0);
      if (area.width < MIN_BOX_PIXELS || area.height < MIN_BOX_PIXELS || area.pageWidth <= 0) {
        return;
      }
      const scale = area.pageWidth / width;
      const bounds: QuadRect = {
        x: area.x / scale,
        y: area.y / scale,
        width: area.width / scale,
        height: area.height / scale,
      };
      const canvas = pageCanvasOf(pageElement);
      const crop = canvas ? cropCanvasRegionToPng(canvas, bounds, canvas.width / width) : null;
      store.setPending({
        page: pageNumber,
        anchor: { kind: 'figure', page: pageNumber, quads: [rectToQuad(bounds)] },
        ...(crop ? { cropDataUrl: crop } : {}),
        bounds,
        mode: 'menu',
      });
      if (store.boxMode) store.callbacks.onBoxModeChange?.(false);
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.stopPropagation();
      end();
    };

    const onPointerDown = (event: globalThis.PointerEvent) => {
      if (drag || event.button !== 0 || !event.isPrimary) return;
      if (!(store.boxMode || event.shiftKey) || !store.canAnnotate) return;
      if (event.target instanceof Element && event.target.closest(UI_SELECTOR)) return;
      drag = { pointerId: event.pointerId, startX: event.clientX, startY: event.clientY };
      // The drag draws a box. It does not reach the text layer, so no text is selected.
      event.stopPropagation();
      pageElement.setPointerCapture(event.pointerId);
      window.getSelection()?.removeAllRanges();
      store.setPending(null);
      box.style.display = 'block';
      place(event);
      pageElement.addEventListener('pointermove', onPointerMove);
      pageElement.addEventListener('pointerup', onPointerUp);
      pageElement.addEventListener('pointercancel', end);
      document.addEventListener('keydown', onKeyDown, true);
    };

    const onMouseDown = (event: MouseEvent) => {
      if (drag) event.preventDefault();
    };

    pageElement.addEventListener('pointerdown', onPointerDown, true);
    pageElement.addEventListener('mousedown', onMouseDown, true);
    return () => {
      end();
      pageElement.removeEventListener('pointerdown', onPointerDown, true);
      pageElement.removeEventListener('mousedown', onMouseDown, true);
    };
  }, [store, pageNumber, width]);

  const openAnnotation = (annotation: AnnotationRecord) =>
    store.callbacks.onOpenAnnotation?.(annotation);

  const flashKey = flash ? `flash-${flash.requestId}` : 'flash';
  const showsNotice = missing.length > 0 || flashView?.found === false;
  const noticeText =
    missing.length > 1
      ? `${missing.length} passages not found in this version`
      : 'Passage not found in this version';

  return (
    <div
      ref={rootRef}
      className="pb-anno-root"
      data-box-mode={boxMode && canAnnotate ? 'true' : undefined}
    >
      {showsNotice && (
        <div className="pb-anno-notice-row">
          {missing.length > 0 ? (
            <button
              type="button"
              className={cn('pb-anno-notice', UI_CLASS)}
              onClick={() => openAnnotation(missing[0].annotation)}
              title="The file changed. The text of this annotation is not on this page. Open its thread"
            >
              <TriangleAlert className="size-3 flex-none" aria-hidden="true" />
              <span>{noticeText}</span>
            </button>
          ) : (
            <div className="pb-anno-notice" role="status">
              <TriangleAlert className="size-3 flex-none" aria-hidden="true" />
              <span>{noticeText}</span>
            </div>
          )}
        </div>
      )}

      {marks.map((mark) => {
        if (mark.placement.status !== 'placed') return null;
        const { annotation, number } = mark;
        const { quads } = mark.placement;
        const isActive = annotation.id === activeId;
        if (annotation.anchor.kind === 'figure') {
          return (
            <button
              key={annotation.id}
              type="button"
              className={cn('pb-anno-box', UI_CLASS)}
              style={quadStyle(quads[0])}
              data-state={annotation.state}
              data-active={isActive}
              aria-label={markLabel(mark)}
              onClick={() => openAnnotation(annotation)}
            >
              <span className="pb-anno-pin" data-state={annotation.state} aria-hidden="true">
                {number}
              </span>
            </button>
          );
        }
        return (
          <MarkQuads
            key={annotation.id}
            mark={mark}
            quads={quads}
            isActive={isActive}
            onOpen={openAnnotation}
          />
        );
      })}

      {flashView?.found &&
        flashView.quads.map((quad, index) => (
          <span
            key={`${flashKey}-${index}`}
            ref={index === 0 ? flashRef : undefined}
            className={flashView.ring ? 'pb-anno-ring' : 'pb-anno-flash'}
            style={quadStyle(quad)}
          />
        ))}

      {pending && pending.anchor.kind === 'figure' && (
        <div
          className="pb-anno-box"
          data-state="draft"
          style={quadStyle(pending.anchor.quads[0])}
        />
      )}
      {pending &&
        pending.anchor.kind === 'passage' &&
        pending.mode === 'comment' &&
        pending.anchor.quads.map((quad, index) => (
          <span key={index} className="pb-anno-quad" data-state="draft" style={quadStyle(quad)} />
        ))}

      <div
        ref={drawBoxRef}
        className="pb-anno-box"
        data-state="draft"
        style={{ display: 'none' }}
      />

      {pending && <SelectionMenu store={store} pending={pending} />}
    </div>
  );
}

/**
 * The layer of one PDF page: the marks of its annotations, the flash of a cited place, the menu
 * on a selection and the drawing of a figure box. `usePdfAnnotationOverlay` renders it.
 */
export const PdfAnnotationOverlay = memo(PdfAnnotationOverlayInner);

const MarkQuads = memo(function MarkQuads({
  mark,
  quads,
  isActive,
  onOpen,
}: {
  mark: Mark;
  quads: number[][];
  isActive: boolean;
  onOpen: (annotation: AnnotationRecord) => void;
}) {
  const { annotation, number } = mark;
  return (
    <>
      {quads.map((quad, index) => (
        <span
          key={index}
          className="pb-anno-quad"
          style={quadStyle(quad)}
          data-state={annotation.state}
          data-active={isActive}
        />
      ))}
      <button
        type="button"
        className={cn('pb-anno-pin', UI_CLASS)}
        style={pointStyle(quads[0][0], quads[0][1])}
        data-state={annotation.state}
        aria-label={markLabel(mark)}
        onClick={() => onOpen(annotation)}
      >
        {number}
      </button>
    </>
  );
});

// ───── The menu on a selection: "Comment" or "Ask the agent" ─────

const menuButtonClass =
  'inline-flex h-6 items-center gap-1.5 whitespace-nowrap rounded-full pl-[7px] pr-[9px] text-xs font-medium text-text-secondary transition-colors duration-150 hover:bg-background-tertiary hover:text-text-primary focus-visible:bg-background-tertiary focus-visible:text-text-primary focus-visible:outline-none';

const menuSurfaceClass =
  'border-[0.5px] border-border-primary bg-background-primary shadow-[0_10px_30px_rgb(0_0_0/0.11),0_2px_6px_rgb(0_0_0/0.06)]';

function SelectionMenu({
  store,
  pending,
}: {
  store: AnnotationOverlayStore;
  pending: PendingSelection;
}) {
  const menuRef = useRef<HTMLDivElement | null>(null);
  const textRef = useRef<HTMLTextAreaElement | null>(null);
  const { bounds, mode } = pending;
  const { onComment, onAskAgent, onUseAsBasis } = store.callbacks;

  const close = useCallback(() => {
    store.setPending(null);
    window.getSelection()?.removeAllRanges();
  }, [store]);

  const saveComment = useCallback(() => {
    const body = textRef.current?.value.trim() ?? '';
    const current = store.getPending();
    if (body && current) store.callbacks.onComment?.(store.draftOf(current), body);
    close();
  }, [store, close]);

  const askAgent = () => {
    store.callbacks.onAskAgent?.(store.draftOf(pending));
    close();
  };

  // Above the selection; below it when the top of the pane is too near. Then keep the menu
  // inside the page and the pane. The place is in PDF points, so it follows a scroll and a zoom.
  useLayoutEffect(() => {
    const menu = menuRef.current;
    const pageElement = menu?.closest(PAGE_SELECTOR);
    if (!menu || !pageElement) return;
    menu.style.setProperty('--pb-anno-shift', '0px');
    menu.dataset.placement = 'above';

    const page = pageElement.getBoundingClientRect();
    const pane = pageElement.closest('.pb-pdf-scroller')?.getBoundingClientRect();
    if (pane && menu.getBoundingClientRect().top < pane.top + 4) menu.dataset.placement = 'below';

    const rect = menu.getBoundingClientRect();
    const left = Math.max(page.left, pane?.left ?? page.left) + 4;
    const right = Math.min(page.right, pane?.right ?? page.right) - 4;
    let shift = 0;
    if (rect.right > right) shift = right - rect.right;
    if (rect.left + shift < left) shift = left - rect.left;
    if (shift !== 0) menu.style.setProperty('--pb-anno-shift', `${Math.round(shift)}px`);
  }, [bounds, mode]);

  useEffect(() => {
    if (mode === 'comment') textRef.current?.focus({ preventScroll: true });
  }, [mode]);

  // A pointer outside: a box that waits goes away, and a comment with text is saved (the
  // mockup: a comment with no text is not kept).
  useEffect(() => {
    const onPointerDown = (event: Event) => {
      if (event.target instanceof Node && menuRef.current?.contains(event.target)) return;
      if (mode === 'comment') saveComment();
      else if (pending.anchor.kind === 'figure') store.setPending(null);
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    return () => document.removeEventListener('pointerdown', onPointerDown, true);
  }, [store, mode, pending.anchor.kind, saveComment]);

  const style = {
    ...pointStyle(bounds.x + bounds.width / 2, bounds.y),
    '--pb-anno-below': `calc(var(--pdf-scale) * ${bounds.height}px)`,
  } as CSSProperties;

  if (mode === 'comment') {
    return (
      <div
        ref={menuRef}
        className={cn(
          'pb-anno-menu pb-anno-ui w-[280px] max-w-[calc(100vw-24px)] rounded-xl p-1.5',
          menuSurfaceClass
        )}
        style={style}
        role="group"
        aria-label="Comment on the selection"
      >
        <textarea
          ref={textRef}
          rows={2}
          placeholder="Write a comment"
          aria-label="Comment"
          className="block max-h-[120px] min-h-[38px] w-full resize-none bg-transparent px-1.5 py-1 text-[13px] leading-[19px] text-text-primary outline-none [field-sizing:content] placeholder:text-text-tertiary"
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              saveComment();
            } else if (event.key === 'Escape') {
              event.preventDefault();
              event.stopPropagation();
              close();
            }
          }}
        />
        <div className="flex items-center gap-1.5 px-0.5 pt-1">
          <span className="min-w-0 flex-1 truncate pl-1 text-[11px] text-text-tertiary">
            Enter saves it
          </span>
          <button type="button" className={cn(menuButtonClass, 'px-2.5')} onClick={close}>
            Cancel
          </button>
          <button
            type="button"
            className="inline-flex h-6 items-center rounded-full bg-background-inverse px-2.5 text-xs font-medium text-text-inverse transition-opacity duration-150 hover:opacity-90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary"
            onClick={saveComment}
          >
            Save
          </button>
        </div>
      </div>
    );
  }

  return (
    <div
      ref={menuRef}
      className={cn('pb-anno-menu pb-anno-ui flex gap-0.5 rounded-full p-[3px]', menuSurfaceClass)}
      style={style}
      role="group"
      aria-label={pending.anchor.kind === 'figure' ? 'The box' : 'The selected text'}
      // The selection stays while the pointer is on the menu.
      onMouseDown={(event) => event.preventDefault()}
    >
      {onUseAsBasis && pending.anchor.kind === 'passage' && (
        <button
          type="button"
          className={cn(menuButtonClass, 'text-text-primary')}
          onClick={() => {
            onUseAsBasis(store.draftOf(pending));
            close();
          }}
        >
          <Quote className="size-3.5 text-text-info" aria-hidden="true" />
          Use as basis
        </button>
      )}
      {onComment && (
        <button
          type="button"
          className={menuButtonClass}
          onClick={() => store.setPendingMode('comment')}
        >
          <MessageSquare className="size-3.5 text-text-tertiary" aria-hidden="true" />
          Comment
        </button>
      )}
      {onAskAgent && (
        <button type="button" className={menuButtonClass} onClick={askAgent}>
          <CircleDot className="size-3.5 text-text-info" aria-hidden="true" />
          Ask the agent
        </button>
      )}
    </div>
  );
}
