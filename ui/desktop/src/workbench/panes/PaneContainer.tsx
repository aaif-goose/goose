import {
  type CSSProperties,
  type Dispatch,
  type KeyboardEvent,
  type ReactNode,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
} from 'react';
import { FileText } from 'lucide-react';
import { cn } from '../../utils';
import type { DarklineOcrPageResult, DocxRedline, DocxReviewOutcome } from '../../matter/types';
import { DocxPane, type DocxHtml } from '../docx/DocxPane';
import { ReviewPane } from '../docx/ReviewPane';
import { PdfPane } from '../pdf/PdfPane';
import type { PDFDocumentProxy } from '../pdf/pdfDocument';
import type { PdfPageOverlayContext } from '../pdf/PdfPage';
import { ImagePane } from './kinds/ImagePane';
import { MarkdownPane } from './kinds/MarkdownPane';
import { PaneDivider, SPLIT_VARIABLE } from './PaneDivider';
import { paneActionForKey } from './paneKeys';
import {
  type OpenPane,
  type PaneAction,
  type PaneJump,
  type PaneTab,
  type PanesState,
  activeTabOf,
  paneActions,
} from './paneReducer';
import { deskClass } from './paneStyles';
import { TabStrip } from './TabStrip';

/**
 * How the panes read the files of the matter. Each path is relative to the matter folder, as in
 * a tab. The shell gives one object and keeps its identity stable (`useMemo`): a new object loads
 * every open document again.
 */
export interface PaneFileAccess {
  /**
   * A URL of a PDF that the main process serves (IPC `open-matter-file-url`). With range requests
   * the first page of a long file shows before the file is complete. Undefined, or a URL that
   * cannot be read: `loadBytes` is used.
   */
  pdfUrl?: (path: string) => string | undefined;
  /** The bytes of a file from IPC, as they are (a `Uint8Array`, no base64). */
  loadBytes?: (path: string) => Promise<Uint8Array>;
  /** Optional lazy local Darkline OCR for a single scanned PDF page. */
  ocrPdfPage?: (path: string, pageNumber: number) => Promise<DarklineOcrPageResult>;
  /**
   * The HTML that mammoth makes from a .docx (IPC `read-workspace-document`): the read-only
   * preview. It shows only when `loadDocxRedline` is absent.
   */
  loadDocxHtml: (path: string) => Promise<DocxHtml>;
  /** The tracked changes of a .docx (IPC `docx:read-redline`). With it, the review pane shows. */
  loadDocxRedline?: (path: string) => Promise<DocxRedline>;
  /** Accept and Reject of tracked changes, by their ids. Without them, the review only shows. */
  acceptDocxChanges?: (path: string, revisionIds: string[]) => Promise<DocxReviewOutcome>;
  rejectDocxChanges?: (path: string, revisionIds: string[]) => Promise<DocxReviewOutcome>;
  loadText: (path: string) => Promise<string>;
  /** A URL of an image: a file URL or a data URL. */
  loadImageSrc: (path: string) => Promise<string>;
  /** Opens the file in Word. Without it, the DOCX pane has no "Open in Word" button. */
  openInWord?: (path: string) => void;
}

/** What a custom tab (a view of the agent, a web page) gets when it is drawn. */
export interface CustomTabContext {
  paneIndex: number;
  isActivePane: boolean;
  /** True while the tab is not in front. The tab stays mounted, so it keeps its state. */
  hidden: boolean;
}

export interface PaneContainerProps {
  state: PanesState;
  dispatch: Dispatch<PaneAction>;
  files: PaneFileAccess;
  /**
   * The revision of each file by its path (for example its modified time). A changed value loads
   * the document again: this is how a save in Word reaches the DOCX pane.
   */
  revisions?: Readonly<Record<string, string | number>>;
  /** Draws a tab of the kind `view` (M1-T4) or `web` (M1-T5). The tab stays mounted while open. */
  renderCustomTab?: (tab: PaneTab, context: CustomTabContext) => ReactNode;
  /** Content on top of each drawn PDF page: the annotation layer (M1-T3). Keep its identity stable. */
  renderPdfPageOverlay?: (tab: PaneTab, page: PdfPageOverlayContext) => ReactNode;
  /** Called when a PDF page's selectable text layer is ready (M1-T3). Keep its identity stable. */
  onPdfPageTextReady?: (tab: PaneTab, pageNumber: number, textLayer: HTMLElement) => void;
  /** Called when a PDF tab opened its file, and again after the file changed (the place link). */
  onPdfDocumentReady?: (tab: PaneTab, pdfDoc: PDFDocumentProxy) => void;
  /** Optional controls at the end of a PDF pane toolbar (e.g. Box mode & Annotations toggle). */
  renderPdfToolbarEnd?: (tab: PaneTab) => ReactNode;
  /** Optional controls at the right of a pane's tabs, for its tab in front (e.g. "History"). */
  renderTabStripTrailing?: (activeTab: PaneTab) => ReactNode;
  /** Content on the divider between two panes: the place-link arrows (`PlaceLink`). */
  dividerSlot?: ReactNode;
  /** The "+" of a tab strip, and the button of the empty state: opens the Files menu (⌘P). */
  onOpenFilesMenu?: () => void;
  /** Shown when no document is open. Default: a short text and an "Open a file" button. */
  emptyState?: ReactNode;
  /** Below this width (in pixels) one pane shows and the other is one tab away. */
  singlePaneBelow?: number;
  /**
   * The pane that fills the documents area for now (the zoom), or null. The other pane and the
   * divider stay mounted and hide: a PDF keeps its place, a view and a web page do not load again.
   */
  zoomedPaneIndex?: number | null;
  /** The zoom button of each pane. Absent: no button (a zoom would give a pane no more room). */
  onToggleZoomPane?: (paneIndex: number) => void;
  /**
   * True while the shell hides the documents area (the Agent panel is zoomed). Each tab gets
   * `hidden`, as a tab that is not in front: a PDF releases its canvases and keeps its place.
   */
  hidden?: boolean;
  className?: string;
}

const PAGE_REPORT_DELAY_MS = 400;

function CannotShow({ text }: { text: string }) {
  return (
    <div
      className={cn(
        'flex h-full items-center justify-center px-6 text-center text-xs text-text-secondary',
        deskClass
      )}
    >
      {text}
    </div>
  );
}

interface TabBodyProps {
  tab: PaneTab;
  hidden: boolean;
  jump: PaneJump | null;
  singlePaneView: boolean;
  files: PaneFileAccess;
  revisionKey: string | number | undefined;
  dispatch: Dispatch<PaneAction>;
  renderPdfPageOverlay?: (tab: PaneTab, page: PdfPageOverlayContext) => ReactNode;
  onPdfPageTextReady?: (tab: PaneTab, pageNumber: number, textLayer: HTMLElement) => void;
  onPdfDocumentReady?: (tab: PaneTab, pdfDoc: PDFDocumentProxy) => void;
  renderPdfToolbarEnd?: (tab: PaneTab) => ReactNode;
}

function PdfTabBody({
  tab,
  path,
  hidden,
  jump,
  singlePaneView,
  files,
  revisionKey,
  dispatch,
  renderPdfPageOverlay,
  onPdfPageTextReady,
  onPdfDocumentReady,
  renderPdfToolbarEnd,
}: TabBodyProps & { path: string }) {
  const tabRef = useRef(tab);
  tabRef.current = tab;
  const tabId = tab.id;

  const fileUrl = files.pdfUrl?.(path);
  const loadBytes = useMemo(() => {
    const load = files.loadBytes;
    return load ? () => load(path) : undefined;
  }, [files, path]);
  const loadOcrPage = useMemo(() => {
    const ocr = files.ocrPdfPage;
    return ocr ? (pageNumber: number) => ocr(path, pageNumber) : undefined;
  }, [files, path]);

  // The page in front is part of the arrangement. Report it after the scroll stops, not on each page.
  const pageTimerRef = useRef<number | null>(null);
  const handlePageChange = useCallback(
    (page: number) => {
      if (pageTimerRef.current !== null) window.clearTimeout(pageTimerRef.current);
      pageTimerRef.current = window.setTimeout(() => {
        pageTimerRef.current = null;
        dispatch(paneActions.updateTab(tabId, { page }));
      }, PAGE_REPORT_DELAY_MS);
    },
    [dispatch, tabId]
  );
  useEffect(
    () => () => {
      if (pageTimerRef.current !== null) window.clearTimeout(pageTimerRef.current);
    },
    []
  );

  const handleFigures = useCallback(
    (page: number) => {
      // With one pane on screen there is no "beside": go to the drawings in this tab.
      if (singlePaneView) {
        dispatch(paneActions.jumpToPage(tabId, page));
        return;
      }
      const { kind, title } = tabRef.current;
      dispatch(paneActions.openBeside({ kind, title, path, page }));
    },
    [dispatch, singlePaneView, tabId, path]
  );

  const renderPageOverlay = useMemo(
    () =>
      renderPdfPageOverlay
        ? (page: PdfPageOverlayContext) => renderPdfPageOverlay(tabRef.current, page)
        : undefined,
    [renderPdfPageOverlay]
  );

  const handlePageTextReady = useMemo(
    () =>
      onPdfPageTextReady
        ? (pageNumber: number, textLayer: HTMLElement) =>
            onPdfPageTextReady(tabRef.current, pageNumber, textLayer)
        : undefined,
    [onPdfPageTextReady]
  );

  const handleDocumentReady = useMemo(
    () =>
      onPdfDocumentReady
        ? (pdfDoc: PDFDocumentProxy) => onPdfDocumentReady(tabRef.current, pdfDoc)
        : undefined,
    [onPdfDocumentReady]
  );

  if (!fileUrl && !loadBytes) return <CannotShow text="This PDF cannot show here." />;

  return (
    <PdfPane
      title={tab.title}
      fileUrl={fileUrl}
      loadBytes={loadBytes}
      revisionKey={revisionKey}
      hidden={hidden}
      initialPage={tab.page}
      jumpToPage={jump ? { page: jump.page, requestId: jump.seq } : undefined}
      onPageChange={handlePageChange}
      onOpenFiguresBeside={handleFigures}
      renderPageOverlay={renderPageOverlay}
      onPageTextReady={handlePageTextReady}
      loadOcrPage={loadOcrPage}
      onDocumentReady={handleDocumentReady}
      toolbarEnd={renderPdfToolbarEnd?.(tab)}
    />
  );
}

function DocxPreviewTabBody({ tab, path, files, revisionKey }: TabBodyProps & { path: string }) {
  const loadHtml = useCallback(() => files.loadDocxHtml(path), [files, path]);
  const openInWord = files.openInWord;
  const handleOpenInWord = useMemo(
    () => (openInWord ? () => openInWord(path) : undefined),
    [openInWord, path]
  );
  return (
    <DocxPane
      title={tab.title}
      loadHtml={loadHtml}
      revisionKey={revisionKey}
      onOpenInWord={handleOpenInWord}
    />
  );
}

function DocxReviewTabBody({
  tab,
  path,
  files,
  revisionKey,
  loadDocxRedline,
}: TabBodyProps & { path: string; loadDocxRedline: (path: string) => Promise<DocxRedline> }) {
  const loadRedline = useCallback(() => loadDocxRedline(path), [loadDocxRedline, path]);
  const { acceptDocxChanges, rejectDocxChanges, openInWord } = files;
  const handleAccept = useMemo(
    () => (acceptDocxChanges ? (ids: string[]) => acceptDocxChanges(path, ids) : undefined),
    [acceptDocxChanges, path]
  );
  const handleReject = useMemo(
    () => (rejectDocxChanges ? (ids: string[]) => rejectDocxChanges(path, ids) : undefined),
    [rejectDocxChanges, path]
  );
  const handleOpenInWord = useMemo(
    () => (openInWord ? () => openInWord(path) : undefined),
    [openInWord, path]
  );
  return (
    <ReviewPane
      title={tab.title}
      documentPath={path}
      loadRedline={loadRedline}
      revisionKey={revisionKey}
      onAccept={handleAccept}
      onReject={handleReject}
      onOpenInWord={handleOpenInWord}
    />
  );
}

function DocxTabBody(props: TabBodyProps & { path: string }) {
  const { loadDocxRedline } = props.files;
  return loadDocxRedline ? (
    <DocxReviewTabBody {...props} loadDocxRedline={loadDocxRedline} />
  ) : (
    <DocxPreviewTabBody {...props} />
  );
}

function MarkdownTabBody({ tab, path, files, revisionKey }: TabBodyProps & { path: string }) {
  const loadText = useCallback(() => files.loadText(path), [files, path]);
  return (
    <MarkdownPane
      title={tab.title}
      loadText={loadText}
      revisionKey={revisionKey}
      plainText={!/\.(md|markdown)$/i.test(path)}
    />
  );
}

function ImageTabBody({ tab, path, files, revisionKey }: TabBodyProps & { path: string }) {
  const loadSrc = useCallback(() => files.loadImageSrc(path), [files, path]);
  return <ImagePane title={tab.title} loadSrc={loadSrc} revisionKey={revisionKey} />;
}

const FileTabBody = memo(function FileTabBody(props: TabBodyProps) {
  const { tab } = props;
  if (tab.path === undefined) return <CannotShow text="This tab has no file." />;
  switch (tab.kind) {
    case 'pdf':
      return <PdfTabBody {...props} path={tab.path} />;
    case 'docx':
      return <DocxTabBody {...props} path={tab.path} />;
    case 'markdown':
      return <MarkdownTabBody {...props} path={tab.path} />;
    case 'image':
      return <ImageTabBody {...props} path={tab.path} />;
    default:
      return <CannotShow text="This tab cannot show here." />;
  }
});

interface PaneViewProps {
  pane: OpenPane;
  paneIndex: number;
  paneCount: number;
  isActivePane: boolean;
  /** False for the pane that a narrow window does not show, and for the pane that a zoom hides. */
  isShown: boolean;
  /** True when this pane fills the documents area. */
  isZoomed: boolean;
  /** True when the zoom of the other pane hides this pane. */
  isHiddenByZoom: boolean;
  /** True while the shell hides the documents area. */
  isAreaHidden: boolean;
  otherPaneTitle: string | null;
  jump: PaneJump | null;
  singlePaneView: boolean;
  /** True for the first of two panes on screen: its width comes from the divider. */
  takesSplitWidth: boolean;
  files: PaneFileAccess;
  revisions: Readonly<Record<string, string | number>> | undefined;
  dispatch: Dispatch<PaneAction>;
  renderCustomTab: PaneContainerProps['renderCustomTab'];
  renderPdfPageOverlay: PaneContainerProps['renderPdfPageOverlay'];
  onPdfPageTextReady: PaneContainerProps['onPdfPageTextReady'];
  onPdfDocumentReady: PaneContainerProps['onPdfDocumentReady'];
  renderPdfToolbarEnd: PaneContainerProps['renderPdfToolbarEnd'];
  renderTabStripTrailing: PaneContainerProps['renderTabStripTrailing'];
  onOpenFilesMenu: (() => void) | undefined;
  onToggleZoomPane: PaneContainerProps['onToggleZoomPane'];
}

const PaneView = memo(function PaneView({
  pane,
  paneIndex,
  paneCount,
  isActivePane,
  isShown,
  isZoomed,
  isHiddenByZoom,
  isAreaHidden,
  otherPaneTitle,
  jump,
  singlePaneView,
  takesSplitWidth,
  files,
  revisions,
  dispatch,
  renderCustomTab,
  renderPdfPageOverlay,
  onPdfPageTextReady,
  onPdfDocumentReady,
  renderPdfToolbarEnd,
  renderTabStripTrailing,
  onOpenFilesMenu,
  onToggleZoomPane,
}: PaneViewProps) {
  // A tab is mounted when it first comes in front, and then stays mounted while it is open:
  // a coming back to it finds its scroll place, its zoom and its loaded file.
  const mountedRef = useRef(new Set<string>());
  const mounted = mountedRef.current;
  mounted.add(pane.activeTabId);
  for (const id of mounted) {
    if (!pane.tabs.some((tab) => tab.id === id)) mounted.delete(id);
  }

  const selectTab = useCallback((id: string) => dispatch(paneActions.setActiveTab(id)), [dispatch]);
  const closeTab = useCallback((id: string) => dispatch(paneActions.closeTab(id)), [dispatch]);
  const moveTab = useCallback(
    (id: string) => dispatch(paneActions.moveTabToOtherPane(id)),
    [dispatch]
  );
  const swapPanes = useCallback(() => dispatch(paneActions.swapPanes()), [dispatch]);
  const tabsRef = useRef(pane.tabs);
  tabsRef.current = pane.tabs;
  const openBeside = useCallback(
    (id: string) => {
      const tab = tabsRef.current.find((candidate) => candidate.id === id);
      if (!tab) return;
      const { id: _id, ...input } = tab;
      dispatch(paneActions.openBeside(input));
    },
    [dispatch]
  );
  const otherPane = useMemo(
    () =>
      singlePaneView && otherPaneTitle !== null
        ? {
            label: otherPaneTitle,
            onShow: () => dispatch(paneActions.setActivePane(paneIndex === 0 ? 1 : 0)),
          }
        : undefined,
    [singlePaneView, otherPaneTitle, paneIndex, dispatch]
  );
  const toggleZoom = useMemo(
    () => (onToggleZoomPane ? () => onToggleZoomPane(paneIndex) : undefined),
    [onToggleZoomPane, paneIndex]
  );

  const canMove = paneCount === 2 || pane.tabs.length > 1;

  return (
    <section
      aria-label={`Pane ${paneIndex + 1}`}
      inert={!isShown}
      data-zoom-surface="document"
      data-pane-id={pane.id}
      style={{
        order: paneIndex * 2,
        flex: takesSplitWidth ? `0 0 calc(var(${SPLIT_VARIABLE}) * 100%)` : '1 1 0%',
      }}
      className={cn(
        'flex min-h-0 min-w-0 flex-col',
        isHiddenByZoom ? 'hidden' : !isShown && 'invisible absolute inset-0'
      )}
      onPointerDownCapture={
        isActivePane ? undefined : () => dispatch(paneActions.setActivePane(paneIndex))
      }
      onFocusCapture={
        isActivePane ? undefined : () => dispatch(paneActions.setActivePane(paneIndex))
      }
    >
      <TabStrip
        tabs={pane.tabs}
        activeTabId={pane.activeTabId}
        isActivePane={isActivePane}
        onSelectTab={selectTab}
        onCloseTab={closeTab}
        onOpenBeside={openBeside}
        onMoveToOtherPane={canMove ? moveTab : undefined}
        onSwapPanes={paneCount === 2 && !singlePaneView && !isZoomed ? swapPanes : undefined}
        onOpenFilesMenu={onOpenFilesMenu}
        otherPane={otherPane}
        trailing={renderTabStripTrailing?.(activeTabOf(pane))}
        isZoomed={isZoomed}
        onToggleZoom={toggleZoom}
      />
      <div className="relative min-h-0 flex-1">
        {pane.tabs.map((tab) => {
          if (!mounted.has(tab.id)) return null;
          const inFront = tab.id === pane.activeTabId;
          const hidden = !inFront || !isShown || isAreaHidden;
          const isFile = tab.kind !== 'view' && tab.kind !== 'web';
          return (
            <div
              key={tab.id}
              role="tabpanel"
              aria-label={tab.title}
              data-pane-tab={tab.id}
              data-pane-path={tab.path}
              inert={!inFront}
              className={cn('absolute inset-0 min-w-0', !inFront && 'invisible')}
            >
              {isFile ? (
                <FileTabBody
                  tab={tab}
                  hidden={hidden}
                  jump={jump?.tabId === tab.id ? jump : null}
                  singlePaneView={singlePaneView}
                  files={files}
                  revisionKey={tab.path !== undefined ? revisions?.[tab.path] : undefined}
                  dispatch={dispatch}
                  renderPdfPageOverlay={renderPdfPageOverlay}
                  onPdfPageTextReady={onPdfPageTextReady}
                  onPdfDocumentReady={onPdfDocumentReady}
                  renderPdfToolbarEnd={renderPdfToolbarEnd}
                />
              ) : (
                (renderCustomTab?.(tab, { paneIndex, isActivePane, hidden }) ?? (
                  <CannotShow text="This tab cannot show here." />
                ))
              )}
            </div>
          );
        })}
      </div>
    </section>
  );
});

/**
 * The documents beside the agent: one or two panes with tabs and a divider.
 * It holds no state of its own: `state` comes from `paneReducer` and each act is a `dispatch`.
 */
export function PaneContainer({
  state,
  dispatch,
  files,
  revisions,
  renderCustomTab,
  renderPdfPageOverlay,
  onPdfPageTextReady,
  onPdfDocumentReady,
  renderPdfToolbarEnd,
  renderTabStripTrailing,
  dividerSlot,
  onOpenFilesMenu,
  emptyState,
  singlePaneBelow = 640,
  zoomedPaneIndex = null,
  onToggleZoomPane,
  hidden = false,
  className,
}: PaneContainerProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const stateRef = useRef(state);
  stateRef.current = state;

  useLayoutEffect(() => {
    const container = containerRef.current;
    if (!container) return undefined;
    let wasSingle: boolean | null = null;
    let rafId: number | null = null;
    const observer = new ResizeObserver(([entry]) => {
      const width = entry.contentRect.width;
      if (width === 0) return;
      const single = width < singlePaneBelow;
      if (single === wasSingle) return;
      wasSingle = single;
      if (rafId !== null) window.cancelAnimationFrame(rafId);
      rafId = window.requestAnimationFrame(() => {
        rafId = null;
        dispatch(paneActions.setSinglePaneView(single));
      });
    });
    observer.observe(container);
    return () => {
      if (rafId !== null) window.cancelAnimationFrame(rafId);
      observer.disconnect();
    };
  }, [dispatch, singlePaneBelow]);

  const handleKeyDown = useCallback(
    (event: KeyboardEvent<HTMLDivElement>) => {
      const action = paneActionForKey(event, stateRef.current);
      if (!action) return;
      event.preventDefault();
      dispatch(action);
    },
    [dispatch]
  );

  const saveSplit = useCallback(
    (split: number) => dispatch(paneActions.setSplit(split)),
    [dispatch]
  );

  // The DOM order of the panes never changes (it follows their ids). "Swap panes" changes the CSS
  // order only: a moved DOM node would lose its scroll place, and a web view would load again.
  const panesInDomOrder = useMemo(
    () => [...state.panes].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)),
    [state.panes]
  );

  if (state.panes.length === 0) {
    return (
      <div ref={containerRef} className={cn('flex min-h-0 min-w-0 flex-1', className)}>
        {emptyState ?? (
          <section
            aria-label="Documents"
            className={cn(
              'flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center px-6 text-center',
              deskClass
            )}
          >
            <div className="mb-3 flex h-10 w-10 items-center justify-center rounded-xl border border-border-secondary bg-background-primary text-text-tertiary">
              <FileText className="h-4 w-4" />
            </div>
            <h2 className="text-sm font-medium text-text-primary">No documents open</h2>
            <p className="mt-1 max-w-xs text-xs leading-relaxed text-text-secondary">
              Documents open here, side by side, while you work with the agent.
            </p>
            {onOpenFilesMenu && (
              <button
                type="button"
                onClick={onOpenFilesMenu}
                className="mt-4 inline-flex items-center gap-2 rounded-full border border-border-primary bg-background-primary px-3 py-1.5 text-xs font-medium text-text-primary transition-colors hover:bg-background-tertiary"
              >
                Open a file
                <kbd className="font-sans text-text-tertiary">⌘P</kbd>
              </button>
            )}
          </section>
        )}
      </div>
    );
  }

  const paneCount = state.panes.length;
  const zoomedPane = zoomedPaneIndex === null ? null : (state.panes[zoomedPaneIndex] ?? null);
  // The divider stays mounted during a zoom, with the place link in it. It only hides.
  const hasDivider = paneCount === 2 && !state.singlePaneView;
  const showsTwo = hasDivider && zoomedPane === null;

  return (
    <div
      ref={containerRef}
      onKeyDown={handleKeyDown}
      style={{ [SPLIT_VARIABLE]: state.split } as CSSProperties}
      className={cn(
        'relative flex min-h-0 min-w-0 flex-1 overflow-hidden',
        'data-[resizing=true]:select-none data-[resizing=true]:[&_iframe]:pointer-events-none data-[resizing=true]:[&_webview]:pointer-events-none',
        className
      )}
    >
      {panesInDomOrder.map((pane) => {
        const paneIndex = state.panes.indexOf(pane);
        const isActivePane = paneIndex === state.activePaneIndex;
        const isZoomed = pane === zoomedPane;
        const isHiddenByZoom = zoomedPane !== null && !isZoomed;
        const isShown = zoomedPane ? isZoomed : showsTwo || paneCount === 1 || isActivePane;
        const other = paneCount === 2 ? state.panes[paneIndex === 0 ? 1 : 0] : null;
        return (
          <PaneView
            key={pane.id}
            pane={pane}
            paneIndex={paneIndex}
            paneCount={paneCount}
            isActivePane={isActivePane}
            isShown={isShown}
            isZoomed={isZoomed}
            isHiddenByZoom={isHiddenByZoom}
            isAreaHidden={hidden}
            otherPaneTitle={other ? activeTabOf(other).title : null}
            jump={state.jump}
            singlePaneView={state.singlePaneView}
            takesSplitWidth={showsTwo && paneIndex === 0}
            files={files}
            revisions={revisions}
            dispatch={dispatch}
            renderCustomTab={renderCustomTab}
            renderPdfPageOverlay={renderPdfPageOverlay}
            onPdfPageTextReady={onPdfPageTextReady}
            onPdfDocumentReady={onPdfDocumentReady}
            renderPdfToolbarEnd={renderPdfToolbarEnd}
            renderTabStripTrailing={renderTabStripTrailing}
            onOpenFilesMenu={onOpenFilesMenu}
            onToggleZoomPane={onToggleZoomPane}
          />
        );
      })}
      {hasDivider && (
        <div className={cn('flex flex-none', zoomedPane && 'hidden')} style={{ order: 1 }}>
          <PaneDivider split={state.split} containerRef={containerRef} onSplitChange={saveSplit}>
            {dividerSlot}
          </PaneDivider>
        </div>
      )}
    </div>
  );
}
