import type {
  AnnotationAnchor,
  AnnotationDraft,
  AnnotationRecord,
  QuadRect,
} from './annotationTypes';
import { type TextLayerText, readTextLayer } from './quoteAnchor';

/**
 * The live state of the annotation layer of one PDF pane.
 *
 * `PdfPane` draws many pages and keeps each page in a `memo`. The overlay of a page reads this
 * store with `useSyncExternalStore`, so a change of an annotation draws only the pages that it
 * is on, and the function that `PdfPane` gets (`renderPageOverlay`) never changes.
 */

/** Go to a place and show it for a moment. A new `requestId` shows it again. */
export interface PdfFlashRequest {
  requestId: number;
  /** An annotation of this document: its marks pulse. */
  annotationId?: string;
  /** A cited passage (a `patbeam://open` source chip): the page and the quote. */
  page?: number;
  quote?: string;
  prefix?: string;
  suffix?: string;
}

/** A selection or a drawn box that waits for "Comment" or "Ask the agent". */
export interface PendingSelection {
  page: number;
  anchor: AnnotationAnchor;
  cropDataUrl?: string;
  /** The box of the selection in PDF points: the menu goes above or below it. */
  bounds: QuadRect;
  /** `menu`: the two buttons. `comment`: the field for the first comment. */
  mode: 'menu' | 'comment';
}

export interface OverlayCallbacks {
  onOpenAnnotation?: (annotation: AnnotationRecord) => void;
  onComment?: (draft: AnnotationDraft, body: string) => void;
  onAskAgent?: (draft: AnnotationDraft) => void;
  onUseAsBasis?: (draft: AnnotationDraft) => void;
  onBoxModeChange?: (on: boolean) => void;
}

export interface OverlayInputs {
  document: string;
  sha256?: string;
  annotations: readonly AnnotationRecord[];
  activeAnnotationId: string | null;
  flash: PdfFlashRequest | null;
  boxMode: boolean;
}

/** An annotation with the number that its mark shows. */
export interface PageAnnotation {
  annotation: AnnotationRecord;
  number: number;
}

/** What the overlay of one page draws. The object stays the same while nothing of it changes. */
export interface PageSnapshot {
  items: readonly PageAnnotation[];
  /** It changes when the text layer of the page is built again. */
  textVersion: number;
  activeId: string | null;
  flash: PdfFlashRequest | null;
  pending: PendingSelection | null;
  boxMode: boolean;
  sha256: string | undefined;
  canAnnotate: boolean;
}

const NO_ITEMS: readonly PageAnnotation[] = [];
const NO_IDS: ReadonlySet<string> = new Set();

function sameItems(a: readonly PageAnnotation[], b: readonly PageAnnotation[]): boolean {
  if (a.length !== b.length) return false;
  for (let index = 0; index < a.length; index += 1) {
    if (a[index].annotation !== b[index].annotation || a[index].number !== b[index].number) {
      return false;
    }
  }
  return true;
}

function sameFlash(a: PdfFlashRequest, b: PdfFlashRequest): boolean {
  return (
    a.requestId === b.requestId &&
    a.annotationId === b.annotationId &&
    a.page === b.page &&
    a.quote === b.quote &&
    a.prefix === b.prefix &&
    a.suffix === b.suffix
  );
}

function sameSnapshot(a: PageSnapshot, b: PageSnapshot): boolean {
  return (
    a.items === b.items &&
    a.textVersion === b.textVersion &&
    a.activeId === b.activeId &&
    a.flash === b.flash &&
    a.pending === b.pending &&
    a.boxMode === b.boxMode &&
    a.sha256 === b.sha256 &&
    a.canAnnotate === b.canAnnotate
  );
}

export class AnnotationOverlayStore {
  callbacks: OverlayCallbacks = {};

  private inputs: OverlayInputs = {
    document: '',
    annotations: [],
    activeAnnotationId: null,
    flash: null,
    boxMode: false,
  };
  private listeners = new Set<() => void>();
  private itemsByPage = new Map<number, readonly PageAnnotation[]>();
  private pageOfAnnotation = new Map<string, number>();
  private snapshots = new Map<number, PageSnapshot>();
  private textLayers = new Map<number, HTMLElement>();
  private pageOfLayer = new WeakMap<HTMLElement, number>();
  private pageTexts = new Map<number, TextLayerText>();
  private textVersions = new Map<number, number>();
  private pageSizes = new Map<number, { width: number; height: number }>();
  private missingByPage = new Map<number, readonly string[]>();
  private missing: ReadonlySet<string> = NO_IDS;
  private pending: PendingSelection | null = null;
  private finishedFlash = -1;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private emit(): void {
    for (const listener of this.listeners) listener();
  }

  // ───── From the shell ─────

  setInputs(inputs: OverlayInputs): void {
    const previous = this.inputs;
    // A flash with the same fields is the same flash, also when the shell made a new object.
    const next =
      inputs.flash && previous.flash && sameFlash(inputs.flash, previous.flash)
        ? { ...inputs, flash: previous.flash }
        : inputs;
    if (
      previous.document === next.document &&
      previous.sha256 === next.sha256 &&
      previous.annotations === next.annotations &&
      previous.activeAnnotationId === next.activeAnnotationId &&
      previous.flash === next.flash &&
      previous.boxMode === next.boxMode
    ) {
      return;
    }
    this.inputs = next;
    if (previous.annotations !== next.annotations || previous.document !== next.document) {
      this.indexAnnotations();
    }
    if (previous.document !== next.document) {
      this.pending = null;
      this.missingByPage.clear();
      this.missing = NO_IDS;
    }
    this.emit();
  }

  private indexAnnotations(): void {
    const { annotations, document } = this.inputs;
    const byPage = new Map<number, PageAnnotation[]>();
    this.pageOfAnnotation = new Map();
    let number = 0;
    for (const annotation of annotations) {
      if (annotation.document !== document) continue;
      number += 1;
      const page = annotation.anchor.page;
      this.pageOfAnnotation.set(annotation.id, page);
      const items = byPage.get(page);
      if (items) items.push({ annotation, number });
      else byPage.set(page, [{ annotation, number }]);
    }
    // A page whose annotations did not change keeps its list, so its overlay does not draw again.
    const next = new Map<number, readonly PageAnnotation[]>();
    for (const [page, items] of byPage) {
      const previous = this.itemsByPage.get(page);
      next.set(page, previous && sameItems(previous, items) ? previous : items);
    }
    this.itemsByPage = next;
  }

  get document(): string {
    return this.inputs.document;
  }

  get sha256(): string | undefined {
    return this.inputs.sha256;
  }

  get boxMode(): boolean {
    return this.inputs.boxMode;
  }

  get canAnnotate(): boolean {
    return Boolean(this.callbacks.onComment || this.callbacks.onAskAgent);
  }

  // ───── For the overlay of a page ─────

  getPageSnapshot(page: number): PageSnapshot {
    const { flash, activeAnnotationId } = this.inputs;
    const flashPage =
      flash && flash.requestId !== this.finishedFlash
        ? flash.annotationId
          ? this.pageOfAnnotation.get(flash.annotationId)
          : flash.page
        : undefined;
    const next: PageSnapshot = {
      items: this.itemsByPage.get(page) ?? NO_ITEMS,
      textVersion: this.textVersions.get(page) ?? 0,
      activeId:
        activeAnnotationId && this.pageOfAnnotation.get(activeAnnotationId) === page
          ? activeAnnotationId
          : null,
      flash: flashPage === page ? flash : null,
      pending: this.pending?.page === page ? this.pending : null,
      boxMode: this.inputs.boxMode,
      sha256: this.inputs.sha256,
      canAnnotate: this.canAnnotate,
    };
    const previous = this.snapshots.get(page);
    if (previous && sameSnapshot(previous, next)) return previous;
    this.snapshots.set(page, next);
    return next;
  }

  setPageSize(page: number, width: number, height: number): void {
    this.pageSizes.set(page, { width, height });
  }

  getPageSize(page: number): { width: number; height: number } | null {
    return this.pageSizes.get(page) ?? null;
  }

  // ───── The text of the pages ─────

  /** From `PdfPane` `onPageTextReady`: the text of the page is in the DOM. */
  notifyTextReady(page: number, layer: HTMLElement): void {
    this.textLayers.set(page, layer);
    this.pageOfLayer.set(layer, page);
    this.pageTexts.delete(page);
    this.textVersions.set(page, (this.textVersions.get(page) ?? 0) + 1);
    this.emit();
  }

  /** The page of a text layer of this pane, or null for a layer of another pane. */
  pageOfTextLayer(layer: HTMLElement): number | null {
    return this.pageOfLayer.get(layer) ?? null;
  }

  /** True when the text layer of the page is complete (pdf.js ends it with `endOfContent`). */
  isTextReady(page: number): boolean {
    const layer = this.textLayers.get(page);
    return Boolean(
      layer?.isConnected && layer.lastElementChild?.classList.contains('endOfContent')
    );
  }

  /** The element of a page that is drawn, or null. */
  getPageElement(page: number): Element | null {
    const layer = this.textLayers.get(page);
    return layer?.isConnected ? layer.closest('.pb-pdf-page') : null;
  }

  /** The spans of a page, or null while its text is not in the DOM. */
  getPageText(page: number): TextLayerText | null {
    const layer = this.textLayers.get(page);
    if (!layer || !layer.isConnected) return null;
    const cached = this.pageTexts.get(page);
    // A page that left the window lost its spans: the list of that time is of no use.
    if (cached && cached.nodes.length > 0 && cached.nodes[0].isConnected) return cached;
    const read = readTextLayer(layer);
    if (read.nodes.length === 0) {
      this.pageTexts.delete(page);
      return null;
    }
    this.pageTexts.set(page, read);
    return read;
  }

  // ───── The selection that waits ─────

  getPending(): PendingSelection | null {
    return this.pending;
  }

  setPending(pending: PendingSelection | null): void {
    if (this.pending === pending) return;
    this.pending = pending;
    this.emit();
  }

  setPendingMode(mode: PendingSelection['mode']): void {
    if (!this.pending || this.pending.mode === mode) return;
    this.pending = { ...this.pending, mode };
    this.emit();
  }

  /** The draft of the selection that waits, with the document and its version. */
  draftOf(pending: PendingSelection): AnnotationDraft {
    const { document, sha256 } = this.inputs;
    return {
      anchor: { ...pending.anchor, document, ...(sha256 ? { sha256 } : {}) },
      ...(pending.cropDataUrl ? { cropDataUrl: pending.cropDataUrl } : {}),
    };
  }

  // ───── The flash ─────

  /** The flash was shown: it does not show again when its page comes back into the window. */
  finishFlash(requestId: number): void {
    if (this.finishedFlash === requestId) return;
    this.finishedFlash = requestId;
    this.emit();
  }

  // ───── Annotations whose passage is not in this version ─────

  reportMissing(page: number, ids: readonly string[]): void {
    const previous = this.missingByPage.get(page) ?? [];
    if (previous.length === ids.length && previous.every((id, index) => id === ids[index])) return;
    if (ids.length > 0) this.missingByPage.set(page, ids);
    else this.missingByPage.delete(page);
    const all = new Set<string>();
    for (const list of this.missingByPage.values()) for (const id of list) all.add(id);
    this.missing = all.size > 0 ? all : NO_IDS;
    this.emit();
  }

  getMissingIds = (): ReadonlySet<string> => this.missing;
}
