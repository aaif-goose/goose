import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { normalizeQuoteText } from '../annotations/quoteAnchor';
import { type PDFDocumentProxy, whenIdle } from '../pdf/pdfDocument';
import type { PaneFileAccess } from './PaneContainer';
import type { PlaceLinkSide } from './PlaceLink';
import { type PaneTab, type PanesState, activeTabOf } from './paneReducer';
import {
  type PdfTextItem,
  rawTextOfPdfItems,
  textOfDocxHtml,
  textOfRedline,
} from './placeLinkText';

/**
 * The text of the two tabs in front, for the place link.
 *
 * Nothing here runs while a pane scrolls. The page in front comes from the pane state, which a
 * PDF pane changes after the scroll stops. The text of a document is read one time for each
 * version of the file, in idle time, and the selection is read after it stops changing.
 */

interface DocumentText {
  pageTexts?: ReadonlyMap<number, string>;
  fullText?: string;
}

interface PdfText {
  pdfDoc: PDFDocumentProxy;
  text: DocumentText;
}

interface Selected {
  tabId: string;
  text: string;
}

export interface UsePlaceLinkDocumentsOptions {
  state: PanesState;
  files: PaneFileAccess;
  revisions?: Readonly<Record<string, string | number>>;
}

export interface PlaceLinkDocuments {
  left: PlaceLinkSide | null;
  right: PlaceLinkSide | null;
  /** Give it to `PaneContainer`: the PDF that a pane opened gives the text of its pages. */
  onPdfDocumentReady: (tab: PaneTab, pdfDoc: PDFDocumentProxy) => void;
}

const SELECTION_SETTLE_MS = 200;
const MAX_SELECTION_CHARS = 4000;
const PANE_TAB_SELECTOR = '[data-pane-tab]';
const BLOCK_SELECTOR = 'p, li, td, h1, h2, h3, h4, h5, h6, blockquote, pre';
const SCROLL_SETTLE_MS = 200;
/** A pane draws its document some time after its text is read. */
const MAX_READS_OF_SCREEN = 10;

function panelOf(tabId: string): HTMLElement | undefined {
  return Array.from(document.querySelectorAll<HTMLElement>(PANE_TAB_SELECTOR)).find(
    (element) => element.dataset.paneTab === tabId
  );
}

/** The text of a block as the resolver has it: no deleted words, and no controls of a change. */
function textOfBlock(block: HTMLElement): string {
  if (!block.querySelector('del, button, .select-none, .sr-only')) return block.textContent ?? '';
  const copy = block.cloneNode(true) as HTMLElement;
  for (const element of copy.querySelectorAll('del, button, .select-none, .sr-only')) {
    element.remove();
  }
  return copy.textContent ?? '';
}

/**
 * The paragraphs on the screen. The first one is the one that the person reads: the first that
 * starts in the upper half, else the one that fills it.
 */
export function visibleParagraphsOf(tabId: string): string[] {
  const panel = panelOf(tabId);
  const blocks = Array.from(panel?.querySelectorAll<HTMLElement>(BLOCK_SELECTOR) ?? []).filter(
    (block) => !block.querySelector(BLOCK_SELECTOR)
  );
  const scroller = blocks[0]?.closest<HTMLElement>('[role="region"]');
  if (!scroller) return [];
  const view = scroller.getBoundingClientRect();
  const shown = blocks
    .map((block) => ({ rect: block.getBoundingClientRect(), text: textOfBlock(block).trim() }))
    .filter(({ rect, text }) => text && rect.bottom > view.top && rect.top < view.bottom);
  const front = shown.findIndex(
    ({ rect }) => rect.top >= view.top && rect.top < view.top + view.height / 2
  );
  return shown.slice(Math.max(0, front)).map(({ text }) => text);
}

async function readPdfPageTexts(pdfDoc: PDFDocumentProxy): Promise<Map<number, string>> {
  const pages = new Map<number, string>();
  for (let pageNumber = 1; pageNumber <= pdfDoc.numPages; pageNumber += 1) {
    const page = await pdfDoc.getPage(pageNumber);
    const content = await page.getTextContent();
    const items = content.items.filter((item): item is typeof item & PdfTextItem => 'str' in item);
    pages.set(pageNumber, rawTextOfPdfItems(items));
    await whenIdle();
  }
  return pages;
}

async function readFileText(tab: PaneTab, path: string, files: PaneFileAccess): Promise<string> {
  if (tab.kind === 'docx') {
    return files.loadDocxRedline
      ? textOfRedline((await files.loadDocxRedline(path)).model)
      : textOfDocxHtml((await files.loadDocxHtml(path)).html);
  }
  return files.loadText(path);
}

function useSide(
  tab: PaneTab | null,
  text: DocumentText | undefined,
  selected: string | undefined,
  visible: readonly string[] | undefined
): PlaceLinkSide | null {
  const { id, path, title, kind, page } = tab ?? {};
  return useMemo(() => {
    if (!id || !path || !kind || title === undefined) return null;
    return {
      tabId: id,
      document: {
        path,
        title,
        kind,
        ...(kind === 'pdf' ? { page: page ?? 1 } : {}),
        ...(selected ? { activeText: selected } : {}),
        ...(visible?.length ? { visibleParagraphs: visible } : {}),
        ...text,
      },
    };
  }, [id, path, title, kind, page, text, selected, visible]);
}

export function usePlaceLinkDocuments({
  state,
  files,
  revisions,
}: UsePlaceLinkDocumentsOptions): PlaceLinkDocuments {
  const showsTwo = state.panes.length === 2 && !state.singlePaneView;
  const leftTab = showsTwo ? activeTabOf(state.panes[0]) : null;
  const rightTab = showsTwo ? activeTabOf(state.panes[1]) : null;

  // ───── PDF: the text of the pages, from the document that the pane opened ─────

  const [pdfDocs, setPdfDocs] = useState<ReadonlyMap<string, PDFDocumentProxy>>(new Map());
  const [pdfTexts, setPdfTexts] = useState<ReadonlyMap<string, PdfText>>(new Map());
  const readingRef = useRef(new WeakSet<PDFDocumentProxy>());

  const onPdfDocumentReady = useCallback((tab: PaneTab, pdfDoc: PDFDocumentProxy) => {
    setPdfDocs((previous) =>
      previous.get(tab.id) === pdfDoc ? previous : new Map(previous).set(tab.id, pdfDoc)
    );
  }, []);

  const leftPdf = leftTab?.kind === 'pdf' ? leftTab.id : undefined;
  const rightPdf = rightTab?.kind === 'pdf' ? rightTab.id : undefined;

  useEffect(() => {
    for (const tabId of [leftPdf, rightPdf]) {
      const pdfDoc = tabId ? pdfDocs.get(tabId) : undefined;
      if (!tabId || !pdfDoc || readingRef.current.has(pdfDoc)) continue;
      readingRef.current.add(pdfDoc);
      readPdfPageTexts(pdfDoc).then(
        (pageTexts) =>
          setPdfTexts((previous) => new Map(previous).set(tabId, { pdfDoc, text: { pageTexts } })),
        // The tab closed, or the file changed, while its pages were read: this text is of no use.
        () => undefined
      );
    }
  }, [leftPdf, rightPdf, pdfDocs]);

  // A closed tab keeps no text.
  useEffect(() => {
    const open = new Set(state.panes.flatMap((pane) => pane.tabs.map((tab) => tab.id)));
    const prune = <V>(previous: ReadonlyMap<string, V>): ReadonlyMap<string, V> =>
      [...previous.keys()].every((tabId) => open.has(tabId))
        ? previous
        : new Map([...previous].filter(([tabId]) => open.has(tabId)));
    setPdfDocs(prune);
    setPdfTexts(prune);
  }, [state.panes]);

  // ───── Word and Markdown: the text of the file, one time for each version ─────

  const [fileTexts, setFileTexts] = useState<Readonly<Record<string, DocumentText>>>({});
  const loadingRef = useRef(new Set<string>());

  useEffect(() => {
    setFileTexts({});
    loadingRef.current = new Set();
  }, [files]);

  const fileKeyOf = (tab: PaneTab | null): string | undefined =>
    tab?.path !== undefined && (tab.kind === 'docx' || tab.kind === 'markdown')
      ? `${tab.kind}:${tab.path}@${revisions?.[tab.path] ?? ''}`
      : undefined;
  const leftKey = fileKeyOf(leftTab);
  const rightKey = fileKeyOf(rightTab);
  const leftTabRef = useRef(leftTab);
  leftTabRef.current = leftTab;
  const rightTabRef = useRef(rightTab);
  rightTabRef.current = rightTab;

  useEffect(() => {
    const loading = loadingRef.current;
    const sides = [
      { key: leftKey, tab: leftTabRef.current },
      { key: rightKey, tab: rightTabRef.current },
    ];
    for (const { key, tab } of sides) {
      if (!key || !tab?.path || loading.has(key)) continue;
      loading.add(key);
      readFileText(tab, tab.path, files).then(
        (fullText) => {
          if (loadingRef.current !== loading) return;
          setFileTexts((previous) => ({ ...previous, [key]: { fullText } }));
        },
        // A file that cannot be read has no text: its arrows say "No linked place here".
        () => loading.delete(key)
      );
    }
  }, [leftKey, rightKey, files]);

  // ───── The selection in a pane ─────

  const [selected, setSelected] = useState<Selected | null>(null);

  useEffect(() => {
    if (!showsTwo) {
      setSelected(null);
      return undefined;
    }
    let timer: number | null = null;
    const read = () => {
      timer = null;
      const selection = document.getSelection();
      let next: Selected | null = null;
      if (selection && !selection.isCollapsed && selection.anchorNode) {
        const node = selection.anchorNode;
        const element = node instanceof Element ? node : node.parentElement;
        const tabId = element?.closest<HTMLElement>(PANE_TAB_SELECTOR)?.dataset.paneTab;
        const text = selection.toString().trim().slice(0, MAX_SELECTION_CHARS);
        if (tabId && text) next = { tabId, text };
      }
      setSelected((previous) =>
        previous?.tabId === next?.tabId && previous?.text === next?.text ? previous : next
      );
    };
    const handleChange = () => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(read, SELECTION_SETTLE_MS);
    };
    document.addEventListener('selectionchange', handleChange);
    return () => {
      document.removeEventListener('selectionchange', handleChange);
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [showsTwo]);

  // ───── The paragraphs on the screen, for a document with no pages ─────

  const [visible, setVisible] = useState<Readonly<Record<string, readonly string[]>>>({});
  const leftSheet = leftKey ? leftTab?.id : undefined;
  const rightSheet = rightKey ? rightTab?.id : undefined;

  useEffect(() => {
    const tabIds = [leftSheet, rightSheet].filter((tabId) => tabId !== undefined);
    if (tabIds.length === 0) return undefined;
    let timer: number | null = null;
    let reads = 0;
    const read = () => {
      timer = null;
      reads += 1;
      const next = tabIds.map((tabId) => [tabId, visibleParagraphsOf(tabId)] as const);
      setVisible((previous) =>
        next.every(([tabId, texts]) => previous[tabId]?.join('\n') === texts.join('\n'))
          ? previous
          : Object.fromEntries(next)
      );
      if (reads < MAX_READS_OF_SCREEN && next.some(([, texts]) => texts.length === 0)) schedule();
    };
    const schedule = () => {
      if (timer !== null) window.clearTimeout(timer);
      timer = window.setTimeout(read, SCROLL_SETTLE_MS);
    };
    schedule();
    // A scroll event does not go up, so the document takes it on its way down.
    document.addEventListener('scroll', schedule, true);
    window.addEventListener('resize', schedule);
    return () => {
      document.removeEventListener('scroll', schedule, true);
      window.removeEventListener('resize', schedule);
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [leftSheet, rightSheet, leftKey, rightKey, state.split]);

  const textOf = (tab: PaneTab | null, key: string | undefined): DocumentText | undefined => {
    if (!tab) return undefined;
    if (tab.kind !== 'pdf') return key ? fileTexts[key] : undefined;
    const read = pdfTexts.get(tab.id);
    return read && read.pdfDoc === pdfDocs.get(tab.id) ? read.text : undefined;
  };
  const selectedIn = (tab: PaneTab | null) =>
    tab && selected?.tabId === tab.id ? selected.text : undefined;

  const left = useSide(leftTab, textOf(leftTab, leftKey), selectedIn(leftTab), visible[leftTab?.id ?? '']);
  const right = useSide(rightTab, textOf(rightTab, rightKey), selectedIn(rightTab), visible[rightTab?.id ?? '']);

  return { left, right, onPdfDocumentReady };
}

/**
 * Shows a quote in a tab that has no pages (Word, Markdown): the paragraph with the quote comes
 * into view and shows for a moment. It changes nothing. A quote that the tab does not show gives
 * false, and the tab does not move. `context` is the quote with the text around it: it chooses
 * between paragraphs that have the same quote.
 */
export function showQuoteInPaneTab(
  tabId: string,
  quote: string | undefined,
  context?: string
): boolean {
  const needle = normalizeQuoteText(quote ?? '').slice(0, 40);
  if (!needle) return false;
  const panel = panelOf(tabId);
  if (!panel) return false;
  const textIn = (block: HTMLElement) => normalizeQuoteText(textOfBlock(block));
  const matches = Array.from(panel.querySelectorAll<HTMLElement>(BLOCK_SELECTOR)).filter((block) =>
    textIn(block).includes(needle)
  );
  if (matches.length === 0) return false;
  const around = normalizeQuoteText(context ?? '');
  const best =
    (around &&
      matches.find((match) => textIn(match).includes(around))) ||
    matches[0];
  // A paragraph in a table cell, not the cell.
  const block = matches.filter((match) => best.contains(match)).pop() ?? best;

  const calm = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
  block.scrollIntoView?.({ block: 'center', behavior: calm ? 'auto' : 'smooth' });
  if (typeof block.animate === 'function') {
    block.animate(
      [
        { backgroundColor: 'color-mix(in oklab, currentColor 16%, transparent)' },
        { backgroundColor: 'transparent' },
      ],
      { duration: 1600, easing: 'ease-out' }
    );
  }
  return true;
}
