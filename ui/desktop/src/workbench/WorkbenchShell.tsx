import React, {
  type ReactNode,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
} from 'react';
import { IpcRendererEvent } from 'electron';
import { useLocation, useNavigate, useSearchParams } from 'react-router';
import {
  ArrowLeft,
  FileCheck,
  FilePlus2,
  FileText,
  Files,
  FolderOpen,
  History,
  PanelLeft,
  PanelRight,
} from 'lucide-react';
import {
  basisTableDocx,
  shouldTrackInHistory,
  type BasisItem,
  type BasisPlace,
  type BasisPlacePart,
  type BasisTable,
  type WorkbenchLayout,
} from '@patbeam/craft';
import type { HistoryVersion } from '../history/historyTypes';
import type { UserInput } from '../types/message';
import type { LiveVoiceController } from '../liveVoice/useLiveVoice';
import type { ChatInputAttachment } from '../components/ChatInput';
import type { SourceChip } from '../components/workspace/extractMentionedFiles';
import type {
  MatterElectronAPI,
  MatterImportResult,
  MatterImportSkipReason,
} from '../matter/types';
import { AppEvents } from '../constants/events';
import { toastError, toastSuccess } from '../toasts';
import { listMcpApps } from '../acp/mcp-apps';
import { listTools } from '../acp/permissions';
import {
  acpGetSessionListItem,
  acpListRecentSessions,
  acpRenameSession,
  type SessionListItem,
} from '../acp/sessions';
import { formatAcpError } from '../acp/errors';
import { isRetiredGooseChatApp } from '../utils/retiredApps';
import { cn } from '../utils';
import { useWorkbenchMatter } from './state/useWorkbenchMatter';
import { useMatterAnnotations } from './state/useMatterAnnotations';
import { MatterJobSelector } from './top-bar/MatterJobSelector';
import { ConfirmMatterDialog } from './top-bar/ConfirmMatterDialog';
import {
  WORKBENCH_CONTROL_PATHS,
  WORKBENCH_CONTROL_TITLES,
  WorkbenchRail,
  type WorkbenchControlSection,
} from './rail/WorkbenchRail';
import {
  WorkbenchControlProvider,
  type WorkbenchControlContextValue,
} from './WorkbenchControlContext';
import { AgentPanel, type ActiveWorkbenchSession } from './agent/AgentPanel';
import {
  CHAT_SIDEBAR_BOUNDS,
  CHAT_SIDEBAR_WIDTH_VARIABLE,
  ChatSidebar,
  sessionMetaFromListItem,
  useChatSidebarState,
  type ChatSessionMeta,
} from './sidebar';
import {
  DEFAULT_SPLIT,
  PANEL_BOUNDS,
  PANEL_WIDTH_VARIABLES,
  PaneContainer,
  PanelResizeHandle,
  PlaceLink,
  type CustomTabContext,
  type PaneFileAccess,
  type PaneTab,
  type PlaceLinkTarget,
  activePaneOf,
  activeTabOf,
  initialWorkbenchPanesState,
  paneActions,
  restoreArrangement,
  serializeArrangement,
  showQuoteInPaneTab,
  tabForFile,
  usePanelWidths,
  usePlaceLinkDocuments,
  useWorkbenchZoom,
  workbenchPanesReducer,
  zoomActions,
} from './panes';
import { deskClass, iconButtonClass, pillButtonClass } from './panes/paneStyles';
import { HistoryCompareView, HistoryPanel, type HistoryCompareKind } from './history';
import {
  MakeFilingPair,
  type FilingBaselineVersion,
  type FilingPdfVerifyInput,
  type FilingPdfVerifyOutcome,
  type MakeFilingPairOutcome,
  type SigningGateBlocker,
  type SigningGateState,
} from './filing';
import { SignButton, isPatLeapSigningAvailable } from './signing';
import type { PdfPageOverlayContext } from './pdf/PdfPage';
import { PdfAnnotationTools } from './pdf/PdfAnnotationTools';
import {
  AnnotationDrawer,
  type AnnotationDraft,
  type AnnotationRecord,
  type PdfAnnotationOverlayApi,
  type PdfFlashRequest,
  formatAskAgentPrompt,
  useMissingAnnotationIds,
  usePdfAnnotationOverlay,
} from './annotations';
import { FilesMenu, type FilesMenuFile, type FilesMenuView, useFilesMenuShortcut } from './files';
import {
  PATBEAM_VIEW_OPEN_LINK_EVENT,
  ViewTab,
  ViewsMenuButton,
  classifyAppLink,
  inferExtensionFromResourceUri,
  viewDescriptorFromGooseApp,
  type AgentViewDescriptor,
  type PatbeamOpenTarget,
  type PatbeamViewOpenLinkDetail,
} from './views';
import {
  askAgentAboutBasis,
  BasisContext,
  type BasisChoosing,
  type BasisContextValue,
  passagesOfPlaces,
  useBasisAi,
  useMatterBasis,
} from './basis';
import { DEFAULT_PATLEAP_URL, WebPane, normalizeWebUrl } from './web';

export interface WorkbenchShellProps {
  activeSessions: ActiveWorkbenchSession[];
  setActiveSessions?: (sessions: ActiveWorkbenchSession[]) => void;
  liveVoice: LiveVoiceController;
  /**
   * The control view in front of the workbench (MCP & Extensions, Skills, Playbooks,
   * Scheduler or Settings), or `null`. The workbench stays mounted behind it: open tabs, scroll places and streaming chats
   * do not reload when the attorney comes back.
   */
  controlSection?: WorkbenchControlSection | null;
  /** The real Goose view of `controlSection` (the route outlet). */
  controlContent?: ReactNode;
}

interface HistoryTarget {
  path: string;
  title: string;
  /** How "Compare with now" reads the file; null when it cannot compare this kind yet. */
  compareKind: HistoryCompareKind | null;
}

interface FilingTarget {
  path: string;
  title: string;
}

function historyCompareKindOf(tab: PaneTab): HistoryCompareKind | null {
  if (tab.kind === 'pdf') return 'pdf';
  if (tab.kind === 'markdown') return 'text';
  if (tab.kind === 'docx') return 'docx';
  return null;
}

/**
 * A drawer beside the documents (History, Annotations, Filing pair). Below `lg` it lies over the
 * documents; from `lg` it takes its own column, at most half of the documents area.
 */
const drawerClass =
  'absolute inset-y-0 right-0 z-30 flex w-[var(--workbench-drawer-width,300px)] max-w-[88%] flex-none border-l border-border-secondary bg-background-primary shadow-lg lg:static lg:z-auto lg:max-w-[max(260px,50%)] lg:shadow-none';

const LAYOUT_OPTIONS: Array<{ id: WorkbenchLayout; label: string; hideOnNarrow?: boolean }> = [
  { id: 'agent', label: 'Agent' },
  { id: 'both', label: 'Both', hideOnNarrow: true },
  { id: 'documents', label: 'Documents' },
];

function buildClientMatterFileUrl(baseUrl: string, relativePath: string): string {
  const encoded = relativePath
    .split('/')
    .filter(Boolean)
    .map((segment) => encodeURIComponent(segment))
    .join('/');
  return `${baseUrl.replace(/\/+$/, '')}/${encoded}`;
}

function toMatterRelativePath(filePath: string, matterFolder: string): string | null {
  const cleanedPath = filePath.replace(/\\/g, '/').trim();
  if (!cleanedPath) {
    return null;
  }

  const cleanedFolder = matterFolder.replace(/\\/g, '/').replace(/\/+$/, '');
  let relative = cleanedPath;

  if (cleanedFolder && cleanedPath.startsWith(`${cleanedFolder}/`)) {
    relative = cleanedPath.slice(cleanedFolder.length + 1);
  } else if (/^([a-zA-Z]:\/|\/)/.test(cleanedPath)) {
    return null;
  }

  relative = relative
    .replace(/^(?:\.\/)+/, '')
    .replace(/\/+/g, '/')
    .replace(/\/+$/, '');

  if (!relative) {
    return null;
  }

  const segments = relative.split('/');
  if (segments.some((segment) => !segment || segment === '.' || segment === '..')) {
    return null;
  }
  if (segments[0].toLowerCase() === '.patbeam') {
    return null;
  }

  return relative;
}

function formatFileSize(sizeBytes: number): string {
  if (sizeBytes < 1024) return `${sizeBytes} B`;
  if (sizeBytes < 1024 * 1024) return `${Math.round(sizeBytes / 1024)} KB`;
  return `${(sizeBytes / (1024 * 1024)).toFixed(1)} MB`;
}

const SKIP_REASON_TEXT: Record<MatterImportSkipReason, string> = {
  'invalid-path': 'has no path on this computer',
  'not-found': 'was not found',
  duplicate: 'was chosen two times',
  directory: 'is a folder',
  'not-a-file': 'is not a file',
  'inside-patbeam': 'is PatBeam data',
  'hidden-file': 'is a hidden file',
  'too-many': 'is over the limit of one import',
  'copy-failed': 'could not be copied',
};

function describeSkippedImports(result: MatterImportResult): string | null {
  const reported = result.skipped.filter((item) => item.reason !== 'duplicate');
  if (reported.length === 0) {
    return null;
  }
  const lines = reported.slice(0, 3).map((item) => {
    const name = item.sourcePath.split(/[\\/]/).pop() || item.sourcePath;
    return `${name} ${SKIP_REASON_TEXT[item.reason]}.`;
  });
  if (reported.length > 3) {
    lines.push(`And ${reported.length - 3} more.`);
  }
  return lines.join(' ');
}

const DOCUMENT_TO_OPEN_RE = /\.(pdf|docx)$/i;

function isFileDrag(event: React.DragEvent): boolean {
  return Array.from(event.dataTransfer?.types ?? []).includes('Files');
}

/** The chat body and the composer take dropped files as chat attachments: we leave those drops alone. */
function isOverChatDropZone(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest('[data-drop-zone="true"]') !== null;
}

function showBasisError(message: string): void {
  toastError({ title: 'The basis check could not save this', msg: message });
}

interface PdfFlashTarget {
  document: string;
  tabId?: string;
  request: PdfFlashRequest;
}

interface PdfTabAnnotationBridgeProps {
  tabId: string;
  document: string;
  sha256?: string;
  annotations: readonly AnnotationRecord[];
  activeAnnotationId: string | null;
  flash: PdfFlashRequest | null;
  boxMode: boolean;
  onBoxModeChange: (on: boolean) => void;
  onOpenAnnotation: (tabId: string, annotation: AnnotationRecord) => void;
  onComment: (draft: AnnotationDraft, body: string) => void;
  onAskAgent: (draft: AnnotationDraft) => void;
  onUseAsBasis?: (draft: AnnotationDraft) => void;
  onRegister: (tabId: string, api: PdfAnnotationOverlayApi | null) => void;
  onMissingIdsChange: (tabId: string, missingIds: ReadonlySet<string>) => void;
}

/**
 * Headless per-PDF-tab bridge owning one `AnnotationOverlayStore` so multiple open PDFs
 * (including split views of the same PDF) keep independent page/text-layer registries while
 * giving `PaneContainer` 100%-stable overlay & text-ready callbacks.
 */
const PdfTabAnnotationBridge = memo(function PdfTabAnnotationBridge({
  tabId,
  document,
  sha256,
  annotations,
  activeAnnotationId,
  flash,
  boxMode,
  onBoxModeChange,
  onOpenAnnotation,
  onComment,
  onAskAgent,
  onUseAsBasis,
  onRegister,
  onMissingIdsChange,
}: PdfTabAnnotationBridgeProps) {
  const handleOpenAnnotation = useCallback(
    (annotation: AnnotationRecord) => onOpenAnnotation(tabId, annotation),
    [onOpenAnnotation, tabId]
  );

  const api = usePdfAnnotationOverlay({
    document,
    sha256,
    annotations,
    activeAnnotationId,
    flash,
    boxMode,
    onBoxModeChange,
    onOpenAnnotation: handleOpenAnnotation,
    onComment,
    onAskAgent,
    onUseAsBasis,
  });

  const missingIds = useMissingAnnotationIds(api.store);

  useLayoutEffect(() => {
    onRegister(tabId, api);
    return () => onRegister(tabId, null);
  }, [tabId, api, onRegister]);

  useEffect(() => {
    onMissingIdsChange(tabId, missingIds);
  }, [tabId, missingIds, onMissingIdsChange]);

  return null;
});

/**
 * The calm craft PatBeam Workbench shell (M1-T1).
 *
 * Frame:
 * - 44px top bar (`Matter › Job`, layout segmented toggle `Agent / Both / Documents`)
 * - 44px left rail (Agent, Matters, Web, MCP & Extensions, Skills, Playbooks, Scheduler, Theme, Keys,
 *   Settings)
 * - Main workspace: Agent panel (home or side panel) + Document panes area
 * - Control views (MCP, Skills, Playbooks, Scheduler, Settings) open on top of the workspace, beside the
 *   same rail. The workspace stays mounted (hidden), so nothing reloads on the way back.
 */
export const WorkbenchShell: React.FC<WorkbenchShellProps> = ({
  activeSessions,
  liveVoice,
  controlSection = null,
  controlContent = null,
}) => {
  const navigate = useNavigate();
  const location = useLocation();
  const [searchParams] = useSearchParams();
  const workbench = useWorkbenchMatter();

  const isMac = (window?.electron?.platform || 'darwin') === 'darwin';
  const [isFullScreen, setIsFullScreen] = useState(false);

  useEffect(() => {
    if (!isMac || typeof window.electron?.getIsFullScreen !== 'function') {
      return undefined;
    }
    window.electron
      .getIsFullScreen()
      .then(setIsFullScreen)
      .catch(() => {});
    const handler = (_event: IpcRendererEvent, ...args: unknown[]) => {
      setIsFullScreen(Boolean(args[0]));
    };
    return window.electron.on('fullscreen-change', handler);
  }, [isMac]);

  // Honor incoming `/pair?resumeSessionId=...` deep links when a matter/job is active
  const resumeSessionId = searchParams.get('resumeSessionId') ?? undefined;
  const routeState =
    (location.state as { initialMessage?: UserInput; noAutoSubmit?: boolean } | null) ?? null;

  useEffect(() => {
    if (!resumeSessionId) {
      return;
    }
    if (!activeSessions.some((s) => s.sessionId === resumeSessionId)) {
      window.dispatchEvent(
        new CustomEvent(AppEvents.ADD_ACTIVE_SESSION, {
          detail: {
            sessionId: resumeSessionId,
            initialMessage: routeState?.initialMessage,
            noAutoSubmit: routeState?.noAutoSubmit,
          },
        })
      );
    }
  }, [resumeSessionId, activeSessions, routeState?.initialMessage, routeState?.noAutoSubmit]);

  const { arrangement, updateArrangement } = workbench;
  const [{ panes: panesState, zoom: zoomState }, dispatchPanes] = useReducer(
    workbenchPanesReducer,
    initialWorkbenchPanesState
  );
  const isControlView = controlSection !== null;
  const isAgentVisible = !arrangement.agentHidden && arrangement.layout !== 'documents';
  const showDocumentsArea =
    arrangement.layout === 'both' || arrangement.layout === 'documents' || arrangement.agentHidden;
  const isSidePanel = arrangement.layout === 'both' && !arrangement.agentHidden;

  // The zoom (⌘ ⇧ Enter) hides the other surfaces with CSS. It never changes what is mounted, and
  // it is not part of the saved arrangement.
  const zoom = useWorkbenchZoom({
    zoom: zoomState,
    panes: panesState,
    dispatch: dispatchPanes,
    agentShown: isAgentVisible,
    documentsShown: showDocumentsArea,
    shortcutEnabled: !isControlView,
  });
  const isDocumentZoomed = zoom.zoomedPaneIndex !== null;
  // A zoomed document pane covers an Agent panel that the layout shows.
  const zoomCoversAgent = isDocumentZoomed && isAgentVisible;
  const [filesMenuOpen, setFilesMenuOpen] = useState(false);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [historyTarget, setHistoryTarget] = useState<HistoryTarget | null>(null);
  const [historyCompare, setHistoryCompare] = useState<HistoryVersion | null>(null);
  const [filingTarget, setFilingTarget] = useState<FilingTarget | null>(null);
  const [filingVersions, setFilingVersions] = useState<FilingBaselineVersion[]>([]);
  const [filingGate, setFilingGate] = useState<SigningGateState>({ allowed: false, blockers: [] });
  const [patleapSigningAvailable, setPatleapSigningAvailable] = useState(false);
  const [boxMode, setBoxMode] = useState(false);
  const [activeAnnotationId, setActiveAnnotationId] = useState<string | null>(null);
  const [pdfFlash, setPdfFlash] = useState<PdfFlashTarget | null>(null);
  const [missingIdsByTab, setMissingIdsByTab] = useState<Record<string, ReadonlySet<string>>>({});
  const [pendingComposerAttachment, setPendingComposerAttachment] =
    useState<ChatInputAttachment | null>(null);
  const [viewMetaByUri, setViewMetaByUri] = useState<Record<string, AgentViewDescriptor>>({});
  const [availableViews, setAvailableViews] = useState<AgentViewDescriptor[]>([]);
  const [keptViewNames, setKeptViewNames] = useState<ReadonlySet<string>>(() => new Set());

  const shellRef = useRef<HTMLDivElement>(null);
  const mainRef = useRef<HTMLElement>(null);
  const documentsAreaRef = useRef<HTMLDivElement>(null);
  const [panelWidths, setPanelWidth] = usePanelWidths();
  const chatSidebar = useChatSidebarState();
  const [sessionMetaById, setSessionMetaById] = useState<Record<string, ChatSessionMeta>>({});
  const attemptedChatMetaIdsRef = useRef<Set<string>>(new Set());
  const panelWidthStyle = useMemo(
    () =>
      ({
        [CHAT_SIDEBAR_WIDTH_VARIABLE]: `${chatSidebar.width}px`,
        [PANEL_WIDTH_VARIABLES.agent]: `${panelWidths.agent}px`,
        [PANEL_WIDTH_VARIABLES.drawer]: `${panelWidths.drawer}px`,
      }) as React.CSSProperties,
    [chatSidebar.width, panelWidths]
  );
  const flashSeqRef = useRef(0);
  const composerAttachmentSeqRef = useRef(0);
  const pdfOverlayApisRef = useRef(new Map<string, PdfAnnotationOverlayApi>());
  const darklineOcrUnavailableRef = useRef(false);

  const activeChatId = workbench.activeJobState.activeChatId;

  const allMatterChatIds = useMemo(() => {
    const ids = new Set<string>();
    for (const jobState of Object.values(workbench.jobStates)) {
      for (const chatId of jobState.chats) {
        ids.add(chatId);
      }
    }
    for (const chatId of workbench.activeJobState.chats) {
      ids.add(chatId);
    }
    return Array.from(ids);
  }, [workbench.jobStates, workbench.activeJobState.chats]);

  useEffect(() => {
    if (allMatterChatIds.length === 0) {
      return;
    }
    let mounted = true;
    const missingIds = allMatterChatIds.filter((id) => !attemptedChatMetaIdsRef.current.has(id));
    if (missingIds.length === 0) {
      return;
    }
    for (const id of missingIds) {
      attemptedChatMetaIdsRef.current.add(id);
    }

    const loadMeta = async () => {
      try {
        const recent = await acpListRecentSessions(100);
        const byId = new Map<string, SessionListItem>(recent.map((item) => [item.id, item]));
        const nextMeta: Record<string, ChatSessionMeta> = {};

        for (const id of missingIds) {
          const matched = byId.get(id);
          if (matched) {
            nextMeta[id] = sessionMetaFromListItem(matched);
          } else {
            try {
              const info = await acpGetSessionListItem(id);
              nextMeta[id] = sessionMetaFromListItem(info);
            } catch {
              // Session may not be loaded yet
            }
          }
        }

        if (mounted && Object.keys(nextMeta).length > 0) {
          setSessionMetaById((prev) => ({ ...prev, ...nextMeta }));
        }
      } catch {
        for (const id of missingIds) {
          attemptedChatMetaIdsRef.current.delete(id);
        }
      }
    };

    void loadMeta();
    return () => {
      mounted = false;
    };
  }, [allMatterChatIds]);

  const sessionTitlesById = useMemo(() => {
    const titles: Record<string, string> = {};
    for (const [id, meta] of Object.entries(sessionMetaById)) {
      if (meta.title) {
        titles[id] = meta.title;
      }
    }
    return titles;
  }, [sessionMetaById]);

  const handleSessionTitleChange = useCallback((sessionId: string, title: string) => {
    setSessionMetaById((prev) => {
      const existing = prev[sessionId];
      if (existing?.title === title) {
        return prev;
      }
      return {
        ...prev,
        [sessionId]: {
          ...existing,
          title,
          updatedAt: existing?.updatedAt ?? new Date().toISOString(),
        },
      };
    });
  }, []);

  const availableViewsByUri = useMemo(
    () => new Map(availableViews.map((view) => [view.resourceUri, view])),
    [availableViews]
  );

  const refreshAvailableViews = useCallback(async (sessionId?: string) => {
    if (typeof window.electron?.getAcpUrl !== 'function') {
      return;
    }
    try {
      const apps = await listMcpApps(sessionId);
      const nextViews = apps
        .filter((app) => Boolean(app.uri) && !isRetiredGooseChatApp(app))
        .map((app) => viewDescriptorFromGooseApp(app, sessionId));
      setAvailableViews(nextViews);
      if (nextViews.length > 0) {
        setViewMetaByUri((prev) => {
          let changed = false;
          const next = { ...prev };
          for (const view of nextViews) {
            const existing = next[view.resourceUri];
            if (existing && view.cachedHtml && existing.cachedHtml !== view.cachedHtml) {
              next[view.resourceUri] = { ...existing, cachedHtml: view.cachedHtml };
              changed = true;
            }
          }
          return changed ? next : prev;
        });
      }
    } catch {
      // ACP may not be connected yet; ignore silently
    }
  }, []);

  useEffect(() => {
    if (!workbench.matter) {
      setAvailableViews([]);
      return;
    }
    void refreshAvailableViews(activeChatId);
  }, [workbench.matter, activeChatId, refreshAvailableViews]);

  useEffect(() => {
    if (filesMenuOpen && workbench.matter) {
      void refreshAvailableViews(activeChatId);
    }
  }, [filesMenuOpen, workbench.matter, activeChatId, refreshAvailableViews]);

  useEffect(() => {
    const handlePlatformEvent = (event: Event) => {
      const detail = (event as CustomEvent<{ extension?: string; sessionId?: string }>).detail;
      if (detail?.extension === 'apps') {
        void refreshAvailableViews(detail.sessionId || activeChatId);
      }
    };
    window.addEventListener('platform-event', handlePlatformEvent);
    return () => window.removeEventListener('platform-event', handlePlatformEvent);
  }, [activeChatId, refreshAvailableViews]);

  // Reset transient annotation UI state when switching matters
  useEffect(() => {
    setDrawerOpen(false);
    setHistoryTarget(null);
    setHistoryCompare(null);
    setFilingTarget(null);
    setFilingVersions([]);
    setFilingGate({ allowed: false, blockers: [] });
    setPatleapSigningAvailable(false);
    setBoxMode(false);
    setActiveAnnotationId(null);
    setPdfFlash(null);
    setMissingIdsByTab({});
  }, [workbench.folderPath]);

  const openPdfTabs = useMemo(
    () =>
      panesState.panes
        .flatMap((pane) => pane.tabs)
        .filter(
          (tab): tab is PaneTab & { path: string } => tab.kind === 'pdf' && Boolean(tab.path)
        ),
    [panesState.panes]
  );

  const openPdfPaths = useMemo(() => openPdfTabs.map((tab) => tab.path), [openPdfTabs]);

  const activePdfTab = useMemo(() => {
    const activePane = activePaneOf(panesState);
    if (activePane) {
      const front = activeTabOf(activePane);
      if (front.kind === 'pdf' && front.path) {
        return front as PaneTab & { path: string };
      }
    }
    for (const pane of panesState.panes) {
      const front = activeTabOf(pane);
      if (front.kind === 'pdf' && front.path) {
        return front as PaneTab & { path: string };
      }
    }
    return null;
  }, [panesState]);

  const matterAnnotations = useMatterAnnotations({
    folderPath: workbench.folderPath,
    openPdfPaths,
    fileRevisions: workbench.fileRevisions,
  });
  const {
    annotations,
    sha256ByPath,
    createAnnotation: createMatterAnnotation,
    replyAnnotation: replyMatterAnnotation,
    resolveAnnotation: resolveMatterAnnotation,
    reopenAnnotation: reopenMatterAnnotation,
  } = matterAnnotations;

  const currentJobKey =
    workbench.folderPath && workbench.activeJobId
      ? `${workbench.folderPath}::${workbench.activeJobId}`
      : null;

  const arrangementRef = useRef(arrangement);
  arrangementRef.current = arrangement;
  const matterFilesRef = useRef(workbench.matterFiles);
  matterFilesRef.current = workbench.matterFiles;
  const filesLoadedRef = useRef(workbench.filesLoaded);
  filesLoadedRef.current = workbench.filesLoaded;
  const fileRevisionsRef = useRef(workbench.fileRevisions);
  fileRevisionsRef.current = workbench.fileRevisions;
  const currentJobKeyRef = useRef(currentJobKey);
  currentJobKeyRef.current = currentJobKey;
  const hydratedJobKeyRef = useRef<string | null>(null);

  // Restore saved panes and divider split when switching matters or jobs
  useEffect(() => {
    if (!currentJobKey) {
      hydratedJobKeyRef.current = null;
      dispatchPanes(paneActions.restore([]));
      dispatchPanes(paneActions.setSplit(DEFAULT_SPLIT));
      return;
    }
    if (hydratedJobKeyRef.current === currentJobKey) {
      return;
    }
    hydratedJobKeyRef.current = currentJobKey;

    const saved = arrangementRef.current;
    const restored = restoreArrangement(saved.panes, {
      existingPaths: filesLoadedRef.current
        ? matterFilesRef.current.map((file) => file.path)
        : undefined,
    });
    dispatchPanes(paneActions.restore(serializeArrangement(restored)));
    dispatchPanes(paneActions.setSplit(saved.split ?? DEFAULT_SPLIT));
  }, [currentJobKey]);

  // Silently prune tabs whose underlying files were deleted from disk
  useEffect(() => {
    if (!workbench.filesLoaded || !currentJobKey) {
      return;
    }
    dispatchPanes(paneActions.pruneMissingFiles(workbench.matterFiles.map((file) => file.path)));
  }, [workbench.filesLoaded, workbench.matterFiles, currentJobKey]);

  const serializedPanes = useMemo(() => serializeArrangement(panesState), [panesState]);

  // Persist panes and divider split per job whenever the user changes them
  useEffect(() => {
    const activeKey = currentJobKeyRef.current;
    if (!activeKey || hydratedJobKeyRef.current !== activeKey) {
      return;
    }
    const saved = arrangementRef.current;
    const savedSplit = saved.split ?? DEFAULT_SPLIT;
    const panesUnchanged = JSON.stringify(serializedPanes) === JSON.stringify(saved.panes);
    const splitUnchanged = Math.abs(panesState.split - savedSplit) < 1e-6;

    if (panesUnchanged && splitUnchanged) {
      return;
    }

    updateArrangement((prev) => ({
      ...prev,
      panes: serializedPanes,
      split: panesState.split,
    }));
  }, [serializedPanes, panesState.split, updateArrangement]);

  const paneFileAccess = useMemo<PaneFileAccess>(() => {
    const folderPath = workbench.folderPath;
    const fileBaseUrl = workbench.fileBaseUrl;
    const matterApi = window.electron?.matter;

    return {
      pdfUrl: (relativePath) => {
        if (!fileBaseUrl) {
          return undefined;
        }
        return buildClientMatterFileUrl(fileBaseUrl, relativePath);
      },
      loadBytes: async (relativePath) => {
        if (!folderPath || !matterApi) {
          throw new Error('Matter file access is unavailable');
        }
        const bytes = await matterApi.readFileBytes(folderPath, relativePath);
        return bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
      },
      loadDocxHtml: async (relativePath) => {
        if (!folderPath || !matterApi) {
          throw new Error('Matter file access is unavailable');
        }
        return matterApi.readDocxHtml(folderPath, relativePath);
      },
      // The review calls name no folder: the main process uses the matter that this window has open.
      ...(folderPath && matterApi
        ? {
            loadDocxRedline: (relativePath: string) => matterApi.readDocxRedline(relativePath),
            acceptDocxChanges: (relativePath: string, revisionIds: string[]) =>
              matterApi.acceptDocxChanges(relativePath, revisionIds),
            rejectDocxChanges: (relativePath: string, revisionIds: string[]) =>
              matterApi.rejectDocxChanges(relativePath, revisionIds),
            ...(typeof matterApi.ocrPdfPage === 'function'
              ? {
                  ocrPdfPage: async (relativePath: string, pageNumber: number) => {
                    if (darklineOcrUnavailableRef.current) {
                      return { available: false, fallbackReason: 'not-installed' } as const;
                    }
                    const result = await matterApi.ocrPdfPage(relativePath, pageNumber);
                    if (!result.available && result.fallbackReason === 'not-installed') {
                      darklineOcrUnavailableRef.current = true;
                    }
                    return result;
                  },
                }
              : {}),
          }
        : {}),
      loadText: async (relativePath) => {
        if (!folderPath || !matterApi) {
          throw new Error('Matter file access is unavailable');
        }
        return matterApi.readTextFile(folderPath, relativePath);
      },
      loadImageSrc: async (relativePath) => {
        if (!folderPath || !matterApi) {
          throw new Error('Matter file access is unavailable');
        }
        const url = await matterApi.getFileUrl(folderPath, relativePath);
        const rev = fileRevisionsRef.current[relativePath];
        return rev !== undefined ? `${url}?v=${encodeURIComponent(String(rev))}` : url;
      },
      openInWord:
        folderPath && matterApi
          ? (relativePath) => {
              void matterApi.openInExternalApp(folderPath, relativePath);
            }
          : undefined,
    };
  }, [workbench.folderPath, workbench.fileBaseUrl]);

  // The place link: the two arrows on the divider between two panes.
  const placeLink = usePlaceLinkDocuments({
    state: panesState,
    files: paneFileAccess,
    revisions: workbench.fileRevisions,
  });

  const handleShowLinkedPlace = useCallback((tabId: string, link: PlaceLinkTarget) => {
    // Only a PDF has pages: its annotation layer shows the place. A sheet shows its paragraph.
    if (link.page === undefined) {
      showQuoteInPaneTab(
        tabId,
        link.quote,
        `${link.prefix ?? ''}${link.quote ?? ''}${link.suffix ?? ''}`
      );
      return;
    }
    const requestId = ++flashSeqRef.current;
    setPdfFlash({
      document: link.path,
      tabId,
      request: link.annotationId
        ? { requestId, annotationId: link.annotationId }
        : {
            requestId,
            page: link.page,
            ...(link.quote ? { quote: link.quote } : {}),
            ...(link.prefix ? { prefix: link.prefix } : {}),
            ...(link.suffix ? { suffix: link.suffix } : {}),
          },
    });
  }, []);

  const openMatterFile = useCallback(
    (filePath: string, options?: { beside?: boolean; page?: number }) => {
      const folder = workbench.folderPath;
      if (!folder) {
        return;
      }
      const relativePath = toMatterRelativePath(filePath, folder);
      if (!relativePath) {
        return;
      }
      const matched = workbench.matterFiles.find((entry) => entry.path === relativePath);
      const tab = tabForFile({
        path: relativePath,
        name: matched?.name,
        page: options?.page,
      });

      if (!tab) {
        if (window.electron?.matter?.openInExternalApp) {
          void window.electron.matter.openInExternalApp(folder, relativePath);
        }
        return;
      }

      dispatchPanes(options?.beside ? paneActions.openBeside(tab) : paneActions.openTab(tab));

      const isNarrowViewport = typeof window !== 'undefined' && window.innerWidth < 768;
      updateArrangement((prev) => {
        if (isNarrowViewport) {
          return prev.layout !== 'documents' || !prev.agentHidden
            ? { ...prev, layout: 'documents', agentHidden: true }
            : prev;
        }
        return prev.layout === 'agent' && !prev.agentHidden
          ? { ...prev, layout: 'both', agentHidden: false }
          : prev;
      });
    },
    [workbench.folderPath, workbench.matterFiles, updateArrangement]
  );

  const toggleFilesMenu = useCallback(() => {
    if (!workbench.matter || !workbench.activeJob || isControlView) {
      return;
    }
    setFilesMenuOpen((prev) => !prev);
  }, [workbench.matter, workbench.activeJob, isControlView]);

  const registerPdfOverlayApi = useCallback(
    (tabId: string, api: PdfAnnotationOverlayApi | null) => {
      if (api) {
        pdfOverlayApisRef.current.set(tabId, api);
      } else {
        pdfOverlayApisRef.current.delete(tabId);
        setMissingIdsByTab((prev) => {
          if (!(tabId in prev)) return prev;
          const next = { ...prev };
          delete next[tabId];
          return next;
        });
      }
    },
    []
  );

  const handleMissingIdsChange = useCallback((tabId: string, missingIds: ReadonlySet<string>) => {
    setMissingIdsByTab((prev) =>
      prev[tabId] === missingIds ? prev : { ...prev, [tabId]: missingIds }
    );
  }, []);

  const renderPdfPageOverlay = useCallback(
    (tab: PaneTab, page: PdfPageOverlayContext) =>
      pdfOverlayApisRef.current.get(tab.id)?.renderPageOverlay(page) ?? null,
    []
  );

  const handlePdfPageTextReady = useCallback(
    (tab: PaneTab, pageNumber: number, textLayer: HTMLElement) => {
      pdfOverlayApisRef.current.get(tab.id)?.onPageTextReady(pageNumber, textLayer);
    },
    []
  );

  const revealAgentPanel = useCallback(() => {
    dispatchPanes(zoomActions.clear());
    const isNarrowViewport = typeof window !== 'undefined' && window.innerWidth < 768;
    updateArrangement((prev) => {
      if (isNarrowViewport) {
        return prev.layout !== 'agent' || prev.agentHidden
          ? { ...prev, layout: 'agent', agentHidden: false }
          : prev;
      }
      if (prev.agentHidden || prev.layout === 'documents') {
        return { ...prev, layout: 'both', agentHidden: false };
      }
      return prev;
    });
  }, [updateArrangement]);

  // Once for each address: the user can then go to another chat while the address stays the same.
  const openedResumeSessionRef = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!resumeSessionId) {
      openedResumeSessionRef.current = undefined;
      return;
    }
    if (
      !workbench.matter ||
      !workbench.activeJob ||
      openedResumeSessionRef.current === resumeSessionId
    ) {
      return;
    }
    openedResumeSessionRef.current = resumeSessionId;
    if (workbench.activeJobState.activeChatId !== resumeSessionId) {
      void workbench.recordJobChat(resumeSessionId);
    }
    revealAgentPanel();
  }, [resumeSessionId, workbench, revealAgentPanel]);

  const sendAnnotationToAgent = useCallback(
    (annotation: AnnotationRecord, options?: { cropDataUrl?: string; question?: string }) => {
      const prompt = formatAskAgentPrompt({
        annotationId: annotation.id,
        document: annotation.document,
        page: annotation.anchor.page,
        kind: annotation.anchor.kind,
        quote: annotation.anchor.quote,
        cropDataUrl: options?.cropDataUrl,
      });
      revealAgentPanel();
      setPendingComposerAttachment({
        id: ++composerAttachmentSeqRef.current,
        quote: prompt.appendQuote,
        ...(options?.question ? { text: options.question } : {}),
        ...(prompt.image ? { imageDataUrl: prompt.image.dataUrl } : {}),
      });
    },
    [revealAgentPanel]
  );

  const handleOpenAnnotationFromPage = useCallback(
    (tabId: string, annotation: AnnotationRecord) => {
      dispatchPanes(paneActions.setActiveTab(tabId));
      setActiveAnnotationId(annotation.id);
      setDrawerOpen(true);
    },
    []
  );

  const handleDraftComment = useCallback(
    (draft: AnnotationDraft, body: string) => {
      const documentPath = draft.anchor.document;
      if (!documentPath) return;
      void createMatterAnnotation({
        document: documentPath,
        anchor: draft.anchor,
        body,
        jobId: workbench.activeJobId ?? undefined,
      }).then((created) => {
        if (created) {
          setActiveAnnotationId(created.id);
        }
      });
    },
    [createMatterAnnotation, workbench.activeJobId]
  );

  const handleDraftAskAgent = useCallback(
    (draft: AnnotationDraft) => {
      const documentPath = draft.anchor.document;
      if (!documentPath) return;
      void createMatterAnnotation({
        document: documentPath,
        anchor: draft.anchor,
        jobId: workbench.activeJobId ?? undefined,
      }).then((created) => {
        if (!created) return;
        setActiveAnnotationId(created.id);
        sendAnnotationToAgent(created, { cropDataUrl: draft.cropDataUrl });
      });
    },
    [createMatterAnnotation, workbench.activeJobId, sendAnnotationToAgent]
  );

  const handleJumpToAnnotation = useCallback(
    (annotation: AnnotationRecord) => {
      const requestId = ++flashSeqRef.current;
      if (activePdfTab && activePdfTab.path === annotation.document) {
        dispatchPanes(paneActions.jumpToPage(activePdfTab.id, annotation.anchor.page));
        setPdfFlash({
          document: annotation.document,
          tabId: activePdfTab.id,
          request: { requestId, annotationId: annotation.id },
        });
        return;
      }
      openMatterFile(annotation.document, { page: annotation.anchor.page });
      setPdfFlash({
        document: annotation.document,
        request: { requestId, annotationId: annotation.id },
      });
    },
    [activePdfTab, openMatterFile]
  );

  const handleDrawerReply = useCallback(
    (annotation: AnnotationRecord, body: string) => {
      void replyMatterAnnotation(annotation.id, body);
    },
    [replyMatterAnnotation]
  );

  const handleDrawerResolve = useCallback(
    (annotation: AnnotationRecord) => {
      void resolveMatterAnnotation(annotation.id);
    },
    [resolveMatterAnnotation]
  );

  const handleDrawerReopen = useCallback(
    (annotation: AnnotationRecord) => {
      void reopenMatterAnnotation(annotation.id);
    },
    [reopenMatterAnnotation]
  );

  const handleDrawerAskAgent = useCallback(
    (annotation: AnnotationRecord, question?: string) => {
      let cropDataUrl: string | undefined;
      if (annotation.anchor.kind === 'figure') {
        const activeCrop = activePdfTab
          ? pdfOverlayApisRef.current.get(activePdfTab.id)?.cropFigure(annotation)
          : null;
        if (activeCrop) {
          cropDataUrl = activeCrop;
        } else {
          for (const tab of openPdfTabs) {
            if (tab.path !== annotation.document) continue;
            const cropped = pdfOverlayApisRef.current.get(tab.id)?.cropFigure(annotation);
            if (cropped) {
              cropDataUrl = cropped;
              break;
            }
          }
        }
      }
      sendAnnotationToAgent(annotation, { cropDataUrl, question });
    },
    [activePdfTab, openPdfTabs, sendAnnotationToAgent]
  );

  const handleOpenPassageTarget = useCallback(
    (
      target: Pick<PatbeamOpenTarget, 'doc' | 'page' | 'quote' | 'anchor'> &
        Pick<PdfFlashRequest, 'prefix' | 'suffix'>,
      options: { beside: boolean; fromPaneIndex?: number }
    ) => {
      const folder = workbench.folderPath;
      if (!folder) return;
      const relativePath = toMatterRelativePath(target.doc, folder);
      if (!relativePath) return;

      if (options.fromPaneIndex !== undefined) {
        dispatchPanes(paneActions.setActivePane(options.fromPaneIndex));
      }

      const linkedAnnotation = target.anchor
        ? annotations.find((item) => item.id === target.anchor)
        : undefined;
      const targetPage = target.page ?? linkedAnnotation?.anchor.page;

      openMatterFile(relativePath, { beside: options.beside, page: targetPage });

      const requestId = ++flashSeqRef.current;
      if (linkedAnnotation) {
        setActiveAnnotationId(linkedAnnotation.id);
        setPdfFlash({
          document: relativePath,
          request: { requestId, annotationId: linkedAnnotation.id },
        });
      } else if (targetPage !== undefined || target.quote) {
        setPdfFlash({
          document: relativePath,
          request: {
            requestId,
            ...(targetPage !== undefined ? { page: targetPage } : {}),
            ...(target.quote
              ? { quote: target.quote, prefix: target.prefix, suffix: target.suffix }
              : {}),
          },
        });
      }
    },
    [workbench.folderPath, annotations, openMatterFile]
  );

  // ───── The basis check ─────

  const matterBasis = useMatterBasis(workbench.folderPath, window.electron?.matter, showBasisError);
  const { source: basisSource, saveChoice, removeChoice, saveAnswer, markSource } = matterBasis;
  const basisAi = useBasisAi(workbench.folderPath, saveAnswer);
  const basisSourcePath = basisSource?.document;
  const [basisChoosing, setBasisChoosing] = useState<BasisChoosing | null>(null);
  useEffect(() => setBasisChoosing(null), [currentJobKey, basisSourcePath]);

  const panesStateRef = useRef(panesState);
  panesStateRef.current = panesState;
  const wordPlaceTimerRef = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (wordPlaceTimerRef.current !== null) window.clearInterval(wordPlaceTimerRef.current);
    },
    []
  );

  const showBasisPlace = useCallback(
    (part: BasisPlacePart) => {
      if (!basisSourcePath) return;
      handleOpenPassageTarget(
        { ...part, doc: basisSourcePath, page: part.sheet },
        { beside: true }
      );
      if (wordPlaceTimerRef.current !== null) window.clearInterval(wordPlaceTimerRef.current);
      if (part.sheet !== undefined) return;
      // A Word file has no pages for the annotation layer, and its tab can still be loading.
      const context = `${part.prefix ?? ''}${part.quote}${part.suffix ?? ''}`;
      let triesLeft = 30;
      wordPlaceTimerRef.current = window.setInterval(() => {
        triesLeft -= 1;
        const tab = panesStateRef.current.panes
          .map((pane) => activeTabOf(pane))
          .find((candidate) => candidate.path === basisSourcePath);
        if ((tab && showQuoteInPaneTab(tab.id, part.quote, context)) || triesLeft === 0) {
          if (wordPlaceTimerRef.current !== null) window.clearInterval(wordPlaceTimerRef.current);
          wordPlaceTimerRef.current = null;
        }
      }, 100);
    },
    [basisSourcePath, handleOpenPassageTarget]
  );

  const chooseBasisQuote = useCallback(
    (quote: string, sheet?: number) => {
      if (!basisChoosing || !basisSource) return;
      setBasisChoosing(null);
      void saveChoice({
        ...basisChoosing,
        sha256: basisSource.sha256,
        quote,
        ...(sheet === undefined ? {} : { sheet }),
      });
    },
    [basisChoosing, basisSource, saveChoice]
  );
  const chooseBasisPlaces = useCallback(
    (choosing: BasisChoosing, places: readonly BasisPlace[]) => {
      if (!basisSource || places.length === 0) return;
      setBasisChoosing(null);
      void saveChoice({
        ...choosing,
        sha256: basisSource.sha256,
        ...passagesOfPlaces(places),
      });
    },
    [basisSource, saveChoice]
  );
  const handleUseAsBasis = useCallback(
    (draft: AnnotationDraft) => {
      if (draft.anchor.quote) chooseBasisQuote(draft.anchor.quote, draft.anchor.page);
    },
    [chooseBasisQuote]
  );

  const { activeJobId: basisJobId, addJobDocument: addDocumentToJob } = workbench;
  const makeBasisTable = useCallback(
    async (claimsPath: string, table: BasisTable): Promise<boolean> => {
      const matter = window.electron?.matter;
      if (!matter || !basisSourcePath) return false;
      const nameOf = (file: string) => file.split('/').pop() ?? file;
      try {
        const docx = basisTableDocx(table, {
          sourceName: nameOf(basisSourcePath),
          claimsName: nameOf(claimsPath),
        });
        const tablePath = await matter.writeBasisTable(claimsPath, docx);
        if (basisJobId) await addDocumentToJob(basisJobId, tablePath);
        openMatterFile(tablePath, { beside: true });
        return true;
      } catch (error) {
        showBasisError(error instanceof Error ? error.message : String(error));
        return false;
      }
    },
    [basisSourcePath, basisJobId, addDocumentToJob, openMatterFile]
  );
  const askAgentAboutBasisRow = useCallback(
    (document: string, item: BasisItem) => {
      if (!basisSourcePath) return;
      revealAgentPanel();
      setPendingComposerAttachment({
        id: ++composerAttachmentSeqRef.current,
        ...askAgentAboutBasis(document, basisSourcePath, item),
      });
    },
    [basisSourcePath, revealAgentPanel]
  );

  const handleMarkAsFiled = useCallback(
    (path: string | null) => void markSource(path),
    [markSource]
  );

  const activePaneTabs = panesState.panes.map((pane) => activeTabOf(pane));
  const basisCandidateTab =
    activePaneTabs.find(
      (tab, index) => index !== panesState.activePaneIndex && tab.kind === 'pdf'
    ) ?? activePaneTabs.find((tab) => tab.kind === 'pdf');
  const basisCandidatePath = basisCandidateTab?.path;
  const basisCandidateName = basisCandidateTab?.title;

  const basisContext = useMemo<BasisContextValue | null>(() => {
    if (!workbench.folderPath || !window.electron?.matter?.readBasis) return null;
    return {
      source: basisSource,
      sourceName: basisSourcePath?.split('/').pop() ?? '',
      sourceRevision: basisSourcePath ? workbench.fileRevisions[basisSourcePath] : undefined,
      choices: matterBasis.choices,
      answers: matterBasis.answers,
      ai: basisAi,
      files: paneFileAccess,
      history: window.electron.matter,
      candidate:
        basisCandidatePath && basisCandidatePath !== basisSourcePath
          ? { path: basisCandidatePath, name: basisCandidateName ?? basisCandidatePath }
          : null,
      choosing: basisChoosing,
      refresh: matterBasis.refresh,
      markSource: (path) => void markSource(path),
      chooseFile: () => setFilesMenuOpen(true),
      showPlace: showBasisPlace,
      startChoosing: (choosing) => {
        if (!basisSourcePath) return;
        setBasisChoosing(choosing);
        openMatterFile(basisSourcePath, { beside: true });
      },
      cancelChoosing: () => setBasisChoosing(null),
      chooseQuote: chooseBasisQuote,
      choosePlaces: chooseBasisPlaces,
      removeChoice: ({ document, key }) => void removeChoice(document, key),
      makeTable: makeBasisTable,
      askAgent: askAgentAboutBasisRow,
    };
  }, [
    workbench.folderPath,
    workbench.fileRevisions,
    basisSource,
    basisSourcePath,
    matterBasis.choices,
    matterBasis.answers,
    basisAi,
    matterBasis.refresh,
    paneFileAccess,
    basisCandidatePath,
    basisCandidateName,
    basisChoosing,
    markSource,
    removeChoice,
    showBasisPlace,
    chooseBasisQuote,
    chooseBasisPlaces,
    makeBasisTable,
    askAgentAboutBasisRow,
    openMatterFile,
  ]);

  const handleOpenSourceChip = useCallback(
    (chip: SourceChip, options: { beside: boolean }) => {
      handleOpenPassageTarget(chip, options);
    },
    [handleOpenPassageTarget]
  );

  const handleViewAskAgent = useCallback(
    (prompt: string) => {
      revealAgentPanel();
      setPendingComposerAttachment({
        id: ++composerAttachmentSeqRef.current,
        text: prompt,
      });
    },
    [revealAgentPanel]
  );

  const openViewTab = useCallback(
    (view: AgentViewDescriptor, options?: { beside?: boolean; autoOpen?: boolean }) => {
      const known = availableViewsByUri.get(view.resourceUri);
      const merged: AgentViewDescriptor = {
        ...known,
        ...view,
        cachedHtml: view.cachedHtml ?? known?.cachedHtml,
        sessionId: view.sessionId ?? activeChatId ?? known?.sessionId ?? null,
      };

      setViewMetaByUri((prev) => ({
        ...prev,
        [merged.resourceUri]: {
          ...prev[merged.resourceUri],
          ...merged,
        },
      }));

      const tab = {
        kind: 'view' as const,
        url: merged.resourceUri,
        title: merged.title,
      };
      dispatchPanes(options?.beside ? paneActions.openBeside(tab) : paneActions.openTab(tab));

      const isNarrowViewport = typeof window !== 'undefined' && window.innerWidth < 768;
      updateArrangement((prev) => {
        if (isNarrowViewport) {
          if (options?.autoOpen) {
            return prev;
          }
          return prev.layout !== 'documents' || !prev.agentHidden
            ? { ...prev, layout: 'documents', agentHidden: true }
            : prev;
        }
        return prev.layout === 'agent' && !prev.agentHidden
          ? { ...prev, layout: 'both', agentHidden: false }
          : prev;
      });

      if (merged.extensionName === 'apps' && !merged.cachedHtml) {
        void refreshAvailableViews(merged.sessionId ?? activeChatId);
      }
    },
    [availableViewsByUri, activeChatId, updateArrangement, refreshAvailableViews]
  );

  const handleOpenWebTab = useCallback(() => {
    if (!workbench.matter || !workbench.activeJob) {
      return;
    }

    dispatchPanes(
      paneActions.openTab({
        kind: 'web',
        url: DEFAULT_PATLEAP_URL,
        title: 'PatLeap',
      })
    );

    const isNarrowViewport = typeof window !== 'undefined' && window.innerWidth < 768;
    updateArrangement((prev) => {
      if (isNarrowViewport) {
        return prev.layout !== 'documents' || !prev.agentHidden
          ? { ...prev, layout: 'documents', agentHidden: true }
          : prev;
      }
      return prev.layout === 'agent' && !prev.agentHidden
        ? { ...prev, layout: 'both', agentHidden: false }
        : prev;
    });
  }, [workbench.matter, workbench.activeJob, updateArrangement]);

  useEffect(() => {
    const api = window.electron?.matter;
    if (!api?.listKeptViews) return;
    let active = true;
    void api
      .listKeptViews()
      .then((names) => {
        if (active) setKeptViewNames(new Set(names));
      })
      .catch(() => undefined);
    return () => {
      active = false;
    };
  }, [workbench.folderPath]);

  const handleKeepView = useCallback(async (appName: string) => {
    const api = window.electron?.matter;
    if (!api?.keepView) return;
    await api.keepView(appName);
    setKeptViewNames((prev) => {
      if (prev.has(appName)) return prev;
      const next = new Set(prev);
      next.add(appName);
      return next;
    });
  }, []);

  const handlePopOutView = useCallback(
    async (
      uri: string,
      fallback: {
        name: string;
        extensionName: string;
        cachedHtml?: string;
        sessionId?: string | null;
      }
    ) => {
      if (typeof window.electron?.launchApp !== 'function') return;
      const existing = viewMetaByUri[uri]?.gooseApp ?? availableViewsByUri.get(uri)?.gooseApp;
      if (existing) {
        await window.electron.launchApp(existing);
        return;
      }
      try {
        const apps = await listMcpApps(fallback.sessionId ?? undefined);
        const found = apps.find((candidate) => candidate.uri === uri);
        if (found) {
          await window.electron.launchApp(found);
          return;
        }
      } catch {
        // Fall through to descriptor fallback below.
      }
      await window.electron.launchApp({
        uri,
        name: fallback.name,
        mimeType: 'text/html;profile=mcp-app',
        text: fallback.cachedHtml ?? null,
        mcpServers: [fallback.extensionName],
      });
    },
    [viewMetaByUri, availableViewsByUri]
  );

  const renderCustomTab = useCallback(
    (tab: PaneTab, context: CustomTabContext) => {
      if (tab.kind === 'web') {
        return (
          <WebPane
            initialUrl={tab.url}
            onUrlChange={(url) => {
              const normalized = normalizeWebUrl(url);
              if (normalized.ok) {
                dispatchPanes(paneActions.updateTab(tab.id, { url: normalized.url }));
              }
            }}
            onTitleChange={(title) => dispatchPanes(paneActions.updateTab(tab.id, { title }))}
          />
        );
      }
      if (tab.kind !== 'view' || !tab.url) {
        return null;
      }
      const meta = viewMetaByUri[tab.url] ?? availableViewsByUri.get(tab.url);
      const extensionName = meta?.extensionName ?? inferExtensionFromResourceUri(tab.url);
      const sessionId = meta?.sessionId ?? activeChatId ?? null;
      const appName = tab.url.startsWith('ui://apps/') ? tab.url.slice('ui://apps/'.length) : null;
      const isKeepableApp =
        appName !== null &&
        appName.length > 0 &&
        appName !== 'clock' &&
        !appName.includes('/') &&
        !appName.includes('\\');
      const isKept = isKeepableApp ? keptViewNames.has(appName) : false;
      return (
        <ViewTab
          resourceUri={tab.url}
          extensionName={extensionName}
          sessionId={sessionId}
          toolName={meta?.toolName}
          toolInput={meta?.toolInput}
          toolOutput={meta?.toolOutput}
          cachedHtml={meta?.cachedHtml}
          title={meta?.title ?? tab.title}
          isKept={isKeepableApp ? isKept : undefined}
          onKeep={
            isKeepableApp && !isKept && workbench.folderPath
              ? () => handleKeepView(appName)
              : undefined
          }
          onPopOut={
            appName && typeof window.electron?.launchApp === 'function'
              ? () =>
                  handlePopOutView(tab.url!, {
                    name: appName,
                    extensionName,
                    cachedHtml: meta?.cachedHtml,
                    sessionId,
                  })
              : undefined
          }
          onOpenPassage={(target) =>
            handleOpenPassageTarget(target, { beside: true, fromPaneIndex: context.paneIndex })
          }
          onAskAgent={handleViewAskAgent}
        />
      );
    },
    [
      viewMetaByUri,
      availableViewsByUri,
      activeChatId,
      keptViewNames,
      workbench.folderPath,
      handleKeepView,
      handlePopOutView,
      handleOpenPassageTarget,
      handleViewAskAgent,
    ]
  );

  // Fallback listener for `patbeam://open?...` clicks from inline MCP Apps inside chat
  // (clicks inside a `ViewTab` are already handled and `preventDefault()`ed by `ViewTab`).
  useEffect(() => {
    const el = shellRef.current;
    if (!el) return undefined;

    const handleViewOpenLink = (event: Event) => {
      if (event.defaultPrevented) return;
      const customEvent = event as CustomEvent<PatbeamViewOpenLinkDetail>;
      const rawUrl = customEvent.detail?.url;
      if (typeof rawUrl !== 'string') return;
      const classified = classifyAppLink(rawUrl);
      if (classified.kind === 'patbeam-open') {
        event.preventDefault();
        handleOpenPassageTarget(classified.target, { beside: false });
      }
    };

    el.addEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, handleViewOpenLink);
    return () => el.removeEventListener(PATBEAM_VIEW_OPEN_LINK_EVENT, handleViewOpenLink);
  }, [handleOpenPassageTarget]);

  const openAnnotationCountByDoc = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const annotation of annotations) {
      if (annotation.state === 'open') {
        counts[annotation.document] = (counts[annotation.document] ?? 0) + 1;
      }
    }
    return counts;
  }, [annotations]);

  const renderPdfToolbarEnd = useCallback(
    (tab: PaneTab) => {
      if (!tab.path) return null;
      const openCount = openAnnotationCountByDoc[tab.path] ?? 0;
      const isDrawerTarget = drawerOpen && activePdfTab?.id === tab.id;
      return (
        <PdfAnnotationTools
          boxMode={boxMode}
          onToggleBoxMode={() => setBoxMode((prev) => !prev)}
          annotationsOpen={isDrawerTarget}
          openCount={openCount}
          onToggleAnnotations={() => {
            if (isDrawerTarget) {
              setDrawerOpen(false);
              return;
            }
            dispatchPanes(paneActions.setActiveTab(tab.id));
            setDrawerOpen(true);
          }}
        />
      );
    },
    [openAnnotationCountByDoc, drawerOpen, activePdfTab?.id, boxMode]
  );

  // One drawer at a time beside the documents: annotations, history, or filing pair.
  useEffect(() => {
    if (drawerOpen) {
      setHistoryTarget(null);
      setHistoryCompare(null);
      setFilingTarget(null);
    }
  }, [drawerOpen]);

  const historyApi = window.electron?.matter;
  const hasMatter = Boolean(workbench.matter);

  const filingDocRevision = filingTarget ? workbench.fileRevisions[filingTarget.path] : undefined;

  // Keep filing baseline versions and live byte-level gate synchronized with disk and History.
  useEffect(() => {
    if (!filingTarget || !historyApi) {
      return undefined;
    }
    let current = true;
    const targetPath = filingTarget.path;
    const reloadFilingState = async () => {
      try {
        const [versions, gate] = await Promise.all([
          historyApi.listFileHistory(targetPath),
          historyApi.checkFilingGate([targetPath]),
        ]);
        if (!current) return;
        setFilingVersions(
          versions.map((version) => ({
            id: version.id,
            label: version.label,
            timestamp: version.timestamp,
            ...(version.kind === 'filing-pair' ? { isFiled: true } : {}),
          }))
        );
        setFilingGate(gate);
      } catch {
        if (!current) return;
        // Fail closed when the byte-level gate cannot be verified.
        setFilingGate({ allowed: false, blockers: [] });
      }
    };

    void reloadFilingState();
    const unsubscribe = historyApi.onHistoryChanged(() => {
      void reloadFilingState();
    });
    return () => {
      current = false;
      unsubscribe();
    };
  }, [filingTarget, historyApi, filingDocRevision]);

  // Ticket 8 invariant: "Sign in PatLeap" stays hidden unless the active session advertises F56.
  useEffect(() => {
    if (!filingTarget || !activeChatId || typeof window.electron?.getAcpUrl !== 'function') {
      setPatleapSigningAvailable(false);
      return undefined;
    }
    let current = true;
    void listTools(activeChatId)
      .then((tools) => {
        if (!current) return;
        setPatleapSigningAvailable(isPatLeapSigningAvailable(tools.map((tool) => tool.name)));
      })
      .catch(() => {
        if (current) setPatleapSigningAvailable(false);
      });
    return () => {
      current = false;
    };
  }, [filingTarget, activeChatId]);

  const renderTabStripTrailing = useCallback(
    (tab: PaneTab) => {
      if (!hasMatter || !historyApi || !tab.path || !shouldTrackInHistory(tab.path, 0).track) {
        return null;
      }
      const tabPath = tab.path;
      const isTarget = historyTarget?.path === tabPath;
      const isDocx = tab.kind === 'docx';
      const isFilingTarget = filingTarget?.path === tabPath;
      return (
        <div className="flex flex-none items-center gap-1">
          {tabPath === basisSourcePath && (
            <span
              className="flex-none rounded-full border border-border-secondary px-1.5 text-[11px] leading-4 text-text-secondary"
              title="The basis check compares the claims with this file"
            >
              As filed
            </span>
          )}
          {isDocx && (
            <button
              type="button"
              className={cn(
                pillButtonClass,
                'h-6 px-2',
                isFilingTarget && 'bg-background-tertiary text-text-primary'
              )}
              aria-pressed={isFilingTarget}
              aria-label="Make filing pair for this document"
              title="Make filing pair (clean and marked-up copies)"
              data-testid="document-filing-pair-button"
              onClick={() => {
                if (isFilingTarget) {
                  setFilingTarget(null);
                  return;
                }
                setDrawerOpen(false);
                setHistoryTarget(null);
                setHistoryCompare(null);
                setFilingVersions([]);
                setFilingGate({ allowed: false, blockers: [] });
                setFilingTarget({ path: tabPath, title: tab.title });
              }}
            >
              <FileCheck className="size-3.5 text-text-tertiary" aria-hidden="true" />
              <span className="@max-[420px]:hidden">Filing pair</span>
            </button>
          )}
          <button
            type="button"
            className={cn(iconButtonClass, isTarget && 'bg-background-tertiary text-text-primary')}
            aria-pressed={isTarget}
            aria-label="History of this document"
            title="History — kept on this computer"
            data-testid="document-history-button"
            onClick={() => {
              setHistoryCompare(null);
              if (isTarget) {
                setHistoryTarget(null);
                return;
              }
              setDrawerOpen(false);
              setFilingTarget(null);
              setHistoryTarget({
                path: tabPath,
                title: tab.title,
                compareKind: historyCompareKindOf(tab),
              });
            }}
          >
            <History className="size-3.5" />
          </button>
        </div>
      );
    },
    [hasMatter, historyApi, historyTarget?.path, filingTarget?.path, basisSourcePath]
  );

  const handleMakeFilingPair = useCallback(
    async (baselineVersionId: string): Promise<MakeFilingPairOutcome> => {
      if (!filingTarget || !historyApi) {
        return { ok: false, message: 'Open a matter before making a filing pair.' };
      }
      const outcome = await historyApi.makeFilingPair(filingTarget.path, baselineVersionId);
      if (!outcome.ok && outcome.blockers && outcome.blockers.length > 0) {
        setFilingGate({ allowed: false, blockers: outcome.blockers });
      }
      return outcome;
    },
    [filingTarget, historyApi]
  );

  const handleJumpToFilingBlocker = useCallback(
    (blocker: SigningGateBlocker) => {
      openMatterFile(blocker.path, { beside: false });
    },
    [openMatterFile]
  );

  const handleVerifyFilingPdfs = useCallback(
    async (input: FilingPdfVerifyInput): Promise<FilingPdfVerifyOutcome> => {
      if (!historyApi) {
        throw new Error('Open a matter before verifying PDFs.');
      }
      const folderPath = workbench.folderPath;
      const resolveMatterPdfRel = (
        file: File | undefined,
        rawPath: string | undefined
      ): string | undefined => {
        if (!folderPath) return undefined;
        if (file && typeof window.electron?.getPathForFile === 'function') {
          try {
            const diskPath = window.electron.getPathForFile(file);
            if (diskPath) {
              const rel = toMatterRelativePath(diskPath, folderPath);
              if (rel) return rel;
            }
          } catch {
            // Fall through to rawPath check.
          }
        }
        if (rawPath) {
          return toMatterRelativePath(rawPath, folderPath) ?? undefined;
        }
        return undefined;
      };

      const cleanPdfBytes = input.cleanPdfFile
        ? new Uint8Array(await input.cleanPdfFile.arrayBuffer())
        : undefined;
      const markedUpPdfBytes = input.markedUpPdfFile
        ? new Uint8Array(await input.markedUpPdfFile.arrayBuffer())
        : undefined;
      const cleanPdfPath = resolveMatterPdfRel(input.cleanPdfFile, input.cleanPdfPath);
      const markedUpPdfPath = resolveMatterPdfRel(input.markedUpPdfFile, input.markedUpPdfPath);

      return historyApi.verifyFilingPdfs({
        cleanDocxPath: input.cleanDocxPath,
        markedUpDocxPath: input.markedUpDocxPath,
        ...(cleanPdfPath ? { cleanPdfPath } : {}),
        ...(markedUpPdfPath ? { markedUpPdfPath } : {}),
        ...(cleanPdfBytes ? { cleanPdfBytes } : {}),
        ...(markedUpPdfBytes ? { markedUpPdfBytes } : {}),
      });
    },
    [historyApi, workbench.folderPath]
  );

  const handleCreateSignatureProposal = useCallback(async () => {
    if (!filingTarget || !historyApi) {
      throw new Error('Open a matter before requesting a signature.');
    }
    // Re-check byte-level gate directly on disk before proposing a signature request.
    const liveGate = await historyApi.checkFilingGate([filingTarget.path]);
    setFilingGate(liveGate);
    if (!liveGate.allowed || liveGate.blockers.length > 0) {
      throw new Error('Accept or reject all staged changes before requesting a signature.');
    }
    handleViewAskAgent(
      `Prepare a PatLeap signature request proposal (create_signature_request) for "${filingTarget.path}" after confirming all filing copies are ready.`
    );
  }, [filingTarget, historyApi, handleViewAskAgent]);

  const historyCompareLoaders = useMemo(() => {
    if (!historyCompare || !historyTarget || !historyApi) return null;
    const { path } = historyTarget;
    const versionId = historyCompare.id;
    const loadCurrent = paneFileAccess.loadBytes;
    if (!loadCurrent) return null;
    return {
      loadVersion: () => historyApi.readFileVersion(versionId, path),
      loadCurrent: () => loadCurrent(path),
      ...(historyTarget.compareKind === 'pdf' && typeof historyApi.diffPdfVersion === 'function'
        ? {
            diffPdfVersion: (id: string, relativePath: string) =>
              historyApi.diffPdfVersion(id, relativePath),
          }
        : {}),
    };
  }, [historyCompare, historyTarget, historyApi, paneFileAccess]);

  const handleHistoryRestored = useCallback((label: string) => {
    toastSuccess({ title: label, msg: 'The file as it was before is kept in History.' });
  }, []);

  const closeHistory = useCallback(() => {
    setHistoryTarget(null);
    setHistoryCompare(null);
  }, []);

  const handleComposerAttachmentConsumed = useCallback(() => {
    setPendingComposerAttachment(null);
  }, []);

  useFilesMenuShortcut(toggleFilesMenu);

  const filesMenuItems = useMemo<FilesMenuFile[]>(() => {
    const jobDocSet = new Set(workbench.activeJob?.documents ?? []);
    return workbench.matterFiles.map((entry) => {
      const lastSlash = entry.path.lastIndexOf('/');
      const folder = lastSlash > 0 ? entry.path.slice(0, lastSlash) : '';
      const sizeLabel = formatFileSize(entry.sizeBytes);
      return {
        path: entry.path,
        name: entry.name,
        kind: entry.kind,
        inJob: jobDocSet.has(entry.path),
        detail: folder ? `${folder} · ${sizeLabel}` : sizeLabel,
      };
    });
  }, [workbench.matterFiles, workbench.activeJob?.documents]);

  const filesMenuViews = useMemo<FilesMenuView[]>(
    () =>
      availableViews.map((view) => ({
        uri: view.resourceUri,
        name: view.title,
        detail: view.description || view.resourceUri,
      })),
    [availableViews]
  );

  const handleFilesMenuOpenView = useCallback(
    (item: FilesMenuView, options?: { beside?: boolean }) => {
      const view = availableViewsByUri.get(item.uri);
      if (!view) return;
      openViewTab(view, { beside: options?.beside, autoOpen: false });
    },
    [availableViewsByUri, openViewTab]
  );

  const handleOpenFilesMenu = useCallback(() => {
    if (workbench.matter && workbench.activeJob) {
      setFilesMenuOpen(true);
    }
  }, [workbench.matter, workbench.activeJob]);

  const handleFilesMenuOpen = useCallback(
    (file: FilesMenuFile) => {
      openMatterFile(file.path, { beside: false });
    },
    [openMatterFile]
  );

  const handleFilesMenuOpenBeside = useCallback(
    (file: FilesMenuFile) => {
      openMatterFile(file.path, { beside: true });
    },
    [openMatterFile]
  );

  const { activeJobId, addJobDocument, removeJobDocument } = workbench;

  const handleAddFileToJob = useCallback(
    (file: FilesMenuFile) => {
      if (activeJobId) {
        void addJobDocument(activeJobId, file.path);
      }
    },
    [activeJobId, addJobDocument]
  );

  const handleRemoveFileFromJob = useCallback(
    (file: FilesMenuFile) => {
      if (activeJobId) {
        void removeJobDocument(activeJobId, file.path);
      }
    },
    [activeJobId, removeJobDocument]
  );

  // --- Add files from the computer (button, Files menu, or drop from Finder / Explorer) ---
  const [addingFiles, setAddingFiles] = useState(false);
  const addingFilesRef = useRef(false);
  const activeJobTitle = workbench.activeJob?.title;

  const reportImportResult = useCallback(
    (result: MatterImportResult, options?: { openFirst?: boolean }) => {
      if (result.canceled) {
        return;
      }
      const { added } = result;
      if (added.length > 0) {
        const copiedCount = added.filter((file) => file.copied).length;
        const where =
          copiedCount > 0 ? 'Copied into the matter folder' : 'Already in the matter folder';
        const linked =
          activeJobTitle && !result.jobLinkError ? ` and linked to ${activeJobTitle}` : '';
        toastSuccess({
          title: added.length === 1 ? `${added[0].name} added` : `${added.length} files added`,
          msg: `${where}${linked}.`,
        });
        if (options?.openFirst) {
          const firstDocument = added.find((file) => DOCUMENT_TO_OPEN_RE.test(file.path));
          if (firstDocument) {
            openMatterFile(firstDocument.path, { beside: false });
          }
        }
      }
      if (result.jobLinkError) {
        toastError({
          title: 'Files added, but not linked to the job',
          msg: result.jobLinkError,
        });
      }
      const skippedText = describeSkippedImports(result);
      if (skippedText) {
        const count = result.skipped.filter((item) => item.reason !== 'duplicate').length;
        toastError({
          title: count === 1 ? '1 file not added' : `${count} files not added`,
          msg: skippedText,
        });
      }
    },
    [activeJobTitle, openMatterFile]
  );

  const runImport = useCallback(
    async (
      run: (
        folderPath: string,
        api: MatterElectronAPI,
        jobId: string | undefined
      ) => Promise<MatterImportResult>,
      options?: { openFirst?: boolean }
    ) => {
      const folderPath = workbench.folderPath;
      const api = window.electron?.matter;
      if (!folderPath || !api || !workbench.matter || addingFilesRef.current) {
        return;
      }
      addingFilesRef.current = true;
      setAddingFiles(true);
      try {
        const result = await run(folderPath, api, activeJobId ?? undefined);
        reportImportResult(result, options);
      } catch (error) {
        toastError({
          title: "Couldn't add the files",
          msg: error instanceof Error ? error.message : String(error),
        });
      } finally {
        addingFilesRef.current = false;
        setAddingFiles(false);
      }
    },
    [workbench.folderPath, workbench.matter, activeJobId, reportImportResult]
  );

  /** The "Add files" buttons of the agent panel and the empty documents area. */
  const handleAddFiles = useCallback(() => {
    void runImport((folderPath, api, jobId) => api.pickAndImportFiles(folderPath, jobId), {
      openFirst: true,
    });
  }, [runImport]);

  /** In the Files menu the new files show in the list, so nothing opens. */
  const handleAddFilesFromMenu = useCallback(() => {
    void runImport((folderPath, api, jobId) => api.pickAndImportFiles(folderPath, jobId), {
      openFirst: false,
    });
  }, [runImport]);

  const importDroppedFiles = useCallback(
    (files: File[]) => {
      void runImport((folderPath, api, jobId) => api.importFiles(folderPath, files, jobId), {
        openFirst: true,
      });
    },
    [runImport]
  );

  const [fileDragActive, setFileDragActive] = useState(false);
  const fileDragDepthRef = useRef(0);
  const canDropFiles = Boolean(
    workbench.matter && workbench.folderPath && workbench.activeJob && !isControlView
  );

  useEffect(() => {
    if (!canDropFiles) {
      fileDragDepthRef.current = 0;
      setFileDragActive(false);
    }
  }, [canDropFiles]);

  const handleShellDragEnter = useCallback(
    (event: React.DragEvent<HTMLDivElement>) => {
      if (!canDropFiles || !isFileDrag(event)) return;
      fileDragDepthRef.current += 1;
      setFileDragActive(!isOverChatDropZone(event.target));
    },
    [canDropFiles]
  );

  const handleShellDragOver = useCallback(
    (event: React.DragEvent<HTMLDivElement>) => {
      if (!canDropFiles || !isFileDrag(event)) return;
      if (isOverChatDropZone(event.target)) {
        setFileDragActive(false);
        return;
      }
      event.preventDefault();
      event.dataTransfer.dropEffect = 'copy';
      setFileDragActive(true);
    },
    [canDropFiles]
  );

  const handleShellDragLeave = useCallback((event: React.DragEvent<HTMLDivElement>) => {
    if (!isFileDrag(event)) return;
    fileDragDepthRef.current = Math.max(0, fileDragDepthRef.current - 1);
    if (fileDragDepthRef.current === 0) {
      setFileDragActive(false);
    }
  }, []);

  const handleShellDrop = useCallback(
    (event: React.DragEvent<HTMLDivElement>) => {
      fileDragDepthRef.current = 0;
      setFileDragActive(false);
      if (!canDropFiles || event.defaultPrevented || isOverChatDropZone(event.target)) return;
      const files = Array.from(event.dataTransfer?.files ?? []);
      if (files.length === 0) return;
      event.preventDefault();
      importDroppedFiles(files);
    },
    [canDropFiles, importDroppedFiles]
  );

  const setLayout = useCallback(
    (nextLayout: WorkbenchLayout) => {
      dispatchPanes(zoomActions.clear());
      updateArrangement((prev) => ({
        ...prev,
        layout: nextLayout,
        agentHidden: nextLayout === 'documents',
      }));
    },
    [updateArrangement]
  );

  const toggleAgentHidden = useCallback(() => {
    dispatchPanes(zoomActions.clear());
    // The panel is in the layout, below a zoomed document pane: the end of the zoom shows it.
    if (zoomCoversAgent) return;
    updateArrangement((prev) => {
      const nextHidden = !prev.agentHidden;
      if (nextHidden) {
        return {
          ...prev,
          agentHidden: true,
          layout: prev.layout === 'agent' ? 'documents' : prev.layout,
        };
      }
      return {
        ...prev,
        agentHidden: false,
        layout: prev.layout === 'documents' ? 'both' : prev.layout,
      };
    });
  }, [updateArrangement, zoomCoversAgent]);

  const swapAgentSide = useCallback(() => {
    updateArrangement((prev) => ({
      ...prev,
      agentSide: prev.agentSide === 'left' ? 'right' : 'left',
    }));
  }, [updateArrangement]);

  const focusAgent = useCallback(() => {
    dispatchPanes(zoomActions.clear());
    updateArrangement((prev) => ({
      ...prev,
      agentHidden: false,
      layout: prev.layout === 'documents' ? 'agent' : prev.layout,
    }));
  }, [updateArrangement]);

  const toggleChatSidebar = useCallback(() => {
    if (!chatSidebar.open && zoom.zoom !== null) {
      dispatchPanes(zoomActions.clear());
    }
    chatSidebar.toggleOpen();
  }, [chatSidebar, zoom.zoom]);

  const handleSidebarSelectChat = useCallback(
    (jobId: string, chatId: string) => {
      void workbench.selectJobChat(chatId, jobId);
      if (!isAgentVisible || zoomCoversAgent) {
        focusAgent();
      }
      if (typeof window !== 'undefined' && window.innerWidth < 930) {
        chatSidebar.setOpen(false);
      }
    },
    [workbench.selectJobChat, isAgentVisible, zoomCoversAgent, focusAgent, chatSidebar]
  );

  const handleSidebarNewChat = useCallback(
    (jobId: string) => {
      void workbench.selectJobChat(undefined, jobId);
      focusAgent();
      if (typeof window !== 'undefined' && window.innerWidth < 930) {
        chatSidebar.setOpen(false);
      }
    },
    [workbench.selectJobChat, focusAgent, chatSidebar]
  );

  const handleSidebarRenameChat = useCallback(async (chatId: string, newTitle: string) => {
    const trimmed = newTitle.trim();
    if (!trimmed) return;
    setSessionMetaById((prev) => ({
      ...prev,
      [chatId]: { ...prev[chatId], title: trimmed },
    }));
    try {
      await acpRenameSession(chatId, trimmed);
    } catch (error) {
      toastError({ title: "Couldn't rename chat", msg: formatAcpError(error) });
    }
  }, []);

  const handleSidebarRemoveChat = useCallback(
    async (jobId: string, chatId: string) => {
      await workbench.removeJobChat(chatId, jobId);
    },
    [workbench.removeJobChat]
  );

  // Keyboard shortcuts: ⌘\ (Ctrl+\) toggles Agent panel; ⌘B (Ctrl+B) toggles chat sidebar
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (isControlView) {
        return;
      }
      const modifier = isMac ? event.metaKey : event.ctrlKey;
      if (modifier && !event.shiftKey && !event.altKey && event.key === '\\') {
        event.preventDefault();
        toggleAgentHidden();
        return;
      }
      if (
        modifier &&
        !event.shiftKey &&
        !event.altKey &&
        event.key.toLowerCase() === 'b' &&
        workbench.matter &&
        workbench.activeJob
      ) {
        if (event.target instanceof HTMLElement && event.target.isContentEditable) {
          return;
        }
        event.preventDefault();
        toggleChatSidebar();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [
    isMac,
    isControlView,
    toggleAgentHidden,
    toggleChatSidebar,
    workbench.matter,
    workbench.activeJob,
  ]);

  const handleOpenSettings = useCallback(
    (section?: string) => {
      if (section) {
        navigate(`/settings?section=${encodeURIComponent(section)}`);
      } else {
        navigate('/settings');
      }
    },
    [navigate]
  );

  const handleOpenControl = useCallback(
    (section: WorkbenchControlSection) => {
      navigate(WORKBENCH_CONTROL_PATHS[section]);
    },
    [navigate]
  );

  const handleBackToWorkbench = useCallback(() => {
    navigate('/');
  }, [navigate]);

  /** A workbench act from the rail (Agent, Web, Matters) also closes the control view in front. */
  const leaveControlView = useCallback(() => {
    if (isControlView) {
      navigate('/');
    }
  }, [isControlView, navigate]);

  const handleRailFocusAgent = useCallback(() => {
    leaveControlView();
    focusAgent();
  }, [leaveControlView, focusAgent]);

  const handleRailOpenWebTab = useCallback(() => {
    leaveControlView();
    handleOpenWebTab();
  }, [leaveControlView, handleOpenWebTab]);

  const { chooseFolderAndOpen, openFolderPath, recordJobChat } = workbench;
  const hasActiveMatterJob = Boolean(workbench.matter && workbench.activeJob);

  const handleControlSessionCreated = useCallback(
    async (sessionId: string, _recipeTitle: string, initialMessage?: UserInput) => {
      window.dispatchEvent(
        new CustomEvent(AppEvents.ADD_ACTIVE_SESSION, {
          detail: {
            sessionId,
            initialMessage,
          },
        })
      );
      await recordJobChat(sessionId);
      focusAgent();
      navigate('/');
    },
    [recordJobChat, focusAgent, navigate]
  );

  const workbenchControlValue = useMemo<WorkbenchControlContextValue>(
    () => ({
      workingDir: workbench.folderPath ?? undefined,
      onSessionCreated: hasActiveMatterJob ? handleControlSessionCreated : undefined,
    }),
    [workbench.folderPath, hasActiveMatterJob, handleControlSessionCreated]
  );

  const handleRailChooseFolder = useCallback(() => {
    leaveControlView();
    void chooseFolderAndOpen();
  }, [leaveControlView, chooseFolderAndOpen]);

  const handleRailOpenFolderPath = useCallback(
    (target: string) => {
      leaveControlView();
      void openFolderPath(target);
    },
    [leaveControlView, openFolderPath]
  );

  const matterFileCount = workbench.matterFiles.length;

  const documentsEmptyState = useMemo(
    () => (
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
          {matterFileCount === 0
            ? 'This matter folder has no files yet. Add the PDFs, Word files and prior art, or drop them here.'
            : 'Documents open here, side by side, while you work with the agent.'}
        </p>
        <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
          {matterFileCount > 0 && (
            <button
              type="button"
              onClick={handleOpenFilesMenu}
              className="inline-flex items-center gap-2 rounded-full border border-border-primary bg-background-primary px-3 py-1.5 text-xs font-medium text-text-primary transition-colors hover:bg-background-tertiary"
            >
              Open a file
              <kbd className="font-sans text-text-tertiary">{isMac ? '⌘P' : 'Ctrl+P'}</kbd>
            </button>
          )}
          <button
            type="button"
            onClick={handleAddFiles}
            disabled={addingFiles}
            data-testid="documents-empty-add-files"
            className="inline-flex items-center gap-1.5 rounded-full border border-border-primary bg-background-primary px-3 py-1.5 text-xs font-medium text-text-primary transition-colors hover:bg-background-tertiary disabled:pointer-events-none disabled:opacity-50"
          >
            <FilePlus2 className="h-3.5 w-3.5 text-text-tertiary" />
            {addingFiles ? 'Adding files…' : 'Add files…'}
          </button>
        </div>
      </section>
    ),
    [matterFileCount, handleOpenFilesMenu, handleAddFiles, addingFiles, isMac]
  );

  const hasActiveWebTab =
    showDocumentsArea &&
    !zoom.agentZoomed &&
    panesState.panes.some((pane) => activeTabOf(pane).kind === 'web');

  const isDrawerShown = Boolean(
    (filingTarget && historyApi) || (historyTarget && historyApi) || (drawerOpen && activePdfTab)
  );

  // The macOS window buttons start 20px from the left (`trafficLightPosition` in `main.ts`) and end
  // near 72px. 92px gives them the same clear space on the right as on the left.
  const topBarLeftPadding = isMac && !isFullScreen ? 'pl-[92px]' : 'pl-3';

  return (
    <div
      ref={shellRef}
      className="relative flex h-full w-full min-w-0 flex-col overflow-x-hidden bg-background-primary text-text-primary"
      data-testid="workbench-shell"
      data-control-section={controlSection ?? undefined}
      onDragEnter={handleShellDragEnter}
      onDragOver={handleShellDragOver}
      onDragLeave={handleShellDragLeave}
      onDrop={handleShellDrop}
    >
      {/* 44px Top bar */}
      <header
        className={cn(
          'relative z-[60] flex h-[44px] w-full flex-none items-center gap-2 border-b border-border-secondary bg-background-primary pr-3 min-w-0',
          topBarLeftPadding
        )}
        style={{ WebkitAppRegion: 'drag' } as React.CSSProperties}
      >
        {isControlView && (
          <div className="no-drag flex min-w-0 items-center gap-1">
            <button
              type="button"
              onClick={handleBackToWorkbench}
              title="Back to the open matter, job, chat and documents"
              data-testid="control-back-button"
              className="-ml-1 inline-flex h-7 flex-none items-center gap-1.5 rounded-full px-2.5 text-xs font-medium text-text-secondary transition-colors hover:bg-background-secondary hover:text-text-primary"
            >
              <ArrowLeft className="h-3.5 w-3.5" />
              <span>Back to workbench</span>
            </button>
            <span aria-hidden="true" className="text-xs text-text-tertiary">
              /
            </span>
            <h1
              className="truncate px-1 text-[13px] font-medium text-text-primary"
              data-testid="control-view-title"
            >
              {controlSection ? WORKBENCH_CONTROL_TITLES[controlSection] : null}
            </h1>
          </div>
        )}

        <div className={cn('flex min-w-0 items-center gap-1', isControlView && 'hidden')}>
          {workbench.matter && workbench.activeJob && (
            <button
              type="button"
              onClick={toggleChatSidebar}
              aria-label="Toggle chat sidebar"
              aria-pressed={chatSidebar.open && zoom.zoom === null}
              title={isMac ? 'Toggle chat sidebar (⌘B)' : 'Toggle chat sidebar (Ctrl+B)'}
              data-testid="toggle-chat-sidebar-button"
              className={cn(
                'no-drag flex h-7 w-7 flex-none items-center justify-center rounded-full transition-colors',
                chatSidebar.open && zoom.zoom === null
                  ? 'bg-background-tertiary text-text-primary'
                  : 'text-text-tertiary hover:bg-background-tertiary hover:text-text-primary'
              )}
            >
              <PanelLeft className="h-3.5 w-3.5" />
            </button>
          )}
          <MatterJobSelector
            matter={workbench.matter}
            folderPath={workbench.folderPath}
            jobs={workbench.jobs}
            activeJob={workbench.activeJob}
            jobStates={workbench.jobStates}
            recentMatters={workbench.recentMatters}
            discoveredFolders={workbench.discoveredFolders}
            onChooseFolder={() => void workbench.chooseFolderAndOpen()}
            onOpenFolderPath={(target) => void workbench.openFolderPath(target)}
            onSelectJob={(jobId) => void workbench.selectJob(jobId)}
            onCreateJob={workbench.createJob}
            onRenameJob={workbench.renameJob}
            onUpdateJobState={workbench.updateJobState}
          />
        </div>

        <div className="min-w-0 flex-1" />

        {isControlView && workbench.matter && workbench.activeJob && (
          <span
            className="hidden min-w-0 truncate text-xs text-text-tertiary sm:block"
            title="Kept open behind this view"
          >
            {workbench.matter.name} · {workbench.activeJob.title}
          </span>
        )}

        {/* Views + Files button + Layout segmented control + agent side controls */}
        {!isControlView && workbench.matter && workbench.activeJob && (
          <div className="no-drag flex flex-none items-center gap-1.5">
            <ViewsMenuButton views={availableViews} onOpenView={openViewTab} />
            <button
              type="button"
              onClick={handleOpenFilesMenu}
              title={`Files (${isMac ? '⌘P' : 'Ctrl+P'})`}
              aria-label="Files"
              data-testid="files-menu-button"
              className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border-secondary bg-background-primary px-2.5 text-xs font-medium text-text-secondary transition-colors hover:bg-background-secondary hover:text-text-primary"
            >
              <Files className="h-3.5 w-3.5 text-text-tertiary" />
              <span>Files</span>
              <kbd className="font-sans text-[11px] text-text-tertiary">
                {isMac ? '⌘P' : 'Ctrl+P'}
              </kbd>
            </button>

            <div
              role="group"
              aria-label="Layout"
              className="inline-flex items-center rounded-full bg-background-secondary p-0.5 border border-border-secondary"
            >
              {LAYOUT_OPTIONS.map((option) => {
                const isPressed =
                  option.id === 'documents'
                    ? arrangement.layout === 'documents' || arrangement.agentHidden
                    : arrangement.layout === option.id && !arrangement.agentHidden;

                return (
                  <button
                    key={option.id}
                    type="button"
                    aria-pressed={isPressed}
                    onClick={() => setLayout(option.id)}
                    className={cn(
                      'h-6 rounded-full px-2.5 text-xs font-medium transition-colors',
                      option.hideOnNarrow && 'hidden md:inline-flex md:items-center',
                      isPressed
                        ? 'bg-background-primary text-text-primary shadow-xs'
                        : 'text-text-tertiary hover:text-text-primary'
                    )}
                    data-testid={`layout-${option.id}`}
                  >
                    {option.label}
                  </button>
                );
              })}
            </div>

            {arrangement.layout === 'both' && !arrangement.agentHidden && (
              <button
                type="button"
                onClick={swapAgentSide}
                title={
                  arrangement.agentSide === 'left'
                    ? 'Move agent panel to right'
                    : 'Move agent panel to left'
                }
                aria-label="Swap agent panel side"
                className="hidden h-7 w-7 items-center justify-center rounded-full text-text-tertiary transition-colors hover:bg-background-tertiary hover:text-text-primary md:inline-flex"
                data-testid="swap-agent-side-button"
              >
                {arrangement.agentSide === 'left' ? (
                  <PanelRight className="h-3.5 w-3.5" />
                ) : (
                  <PanelLeft className="h-3.5 w-3.5" />
                )}
              </button>
            )}
          </div>
        )}
      </header>

      {/* Main row: 44px left rail + workspace */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-row">
        <WorkbenchRail
          isAgentVisible={isAgentVisible && !zoomCoversAgent}
          hasActiveWebTab={hasActiveWebTab}
          activeFolderPath={workbench.folderPath}
          recentMatters={workbench.recentMatters}
          discoveredFolders={workbench.discoveredFolders}
          onFocusAgent={handleRailFocusAgent}
          onOpenWebTab={handleRailOpenWebTab}
          onChooseFolder={handleRailChooseFolder}
          onOpenFolderPath={handleRailOpenFolderPath}
          onOpenSettings={handleOpenSettings}
          activeControl={controlSection}
          onOpenControl={handleOpenControl}
        />

        <div className="relative flex min-h-0 min-w-0 flex-1">
          {/* The workspace stays mounted under a control view: `invisible` (not `hidden`) keeps its
              layout, so PDF pages, scroll places, web views and streaming chats stay as they are. */}
          <main
            ref={mainRef}
            style={panelWidthStyle}
            className={cn(
              'flex min-h-0 min-w-0 flex-1 flex-row overflow-hidden',
              'data-[resizing=true]:select-none data-[resizing=true]:[&_iframe]:pointer-events-none data-[resizing=true]:[&_webview]:pointer-events-none',
              isControlView && 'invisible'
            )}
            aria-hidden={isControlView || undefined}
            inert={isControlView}
            data-testid="workbench-main"
          >
            {workbench.isLoading ? (
              <div className="flex flex-1 items-center justify-center text-xs text-text-tertiary">
                Loading matter…
              </div>
            ) : !workbench.matter || !workbench.folderPath || !workbench.activeJob ? (
              <div className="flex min-h-0 min-w-0 flex-1 flex-col items-center justify-center px-6 py-10">
                <div className="w-full max-w-md text-center">
                  <h1 className="text-lg font-semibold tracking-tight text-text-primary">
                    {resumeSessionId ? 'Open a matter to see this chat' : 'Open a matter folder'}
                  </h1>
                  <p className="mt-1.5 text-xs leading-relaxed text-text-secondary">
                    {resumeSessionId
                      ? 'A chat opens in the Agent panel of a matter, and is added to its open job.'
                      : 'Choose any folder on your computer or shared drive. Your files stay in place.'}
                  </p>

                  <button
                    type="button"
                    onClick={() => void workbench.chooseFolderAndOpen()}
                    className="mt-5 inline-flex items-center gap-2 rounded-full bg-background-inverse px-4 py-2 text-xs font-medium text-text-inverse hover:opacity-90 transition-opacity"
                    data-testid="empty-open-folder-button"
                  >
                    <FolderOpen className="h-3.5 w-3.5" />
                    <span>Open folder…</span>
                  </button>

                  {workbench.recentMatters.length > 0 && (
                    <div className="mt-7 text-left">
                      <div className="mb-2 text-[11px] font-medium text-text-tertiary">
                        Recent matters
                      </div>
                      <div className="space-y-1">
                        {workbench.recentMatters.slice(0, 6).map((entry) => (
                          <button
                            key={entry.folderPath}
                            type="button"
                            onClick={() => void workbench.openFolderPath(entry.folderPath)}
                            className="flex w-full items-center gap-2.5 rounded-lg border border-border-secondary bg-background-primary px-3 py-2 text-left transition-colors hover:bg-background-secondary"
                          >
                            <FolderOpen className="h-3.5 w-3.5 flex-none text-text-tertiary" />
                            <span className="min-w-0 flex-1">
                              <span className="block truncate text-[13px] font-medium text-text-primary">
                                {entry.name}
                              </span>
                              <span className="block truncate text-[11px] text-text-tertiary">
                                {entry.folderPath}
                              </span>
                            </span>
                          </button>
                        ))}
                      </div>
                    </div>
                  )}

                  {workbench.error && (
                    <p className="mt-4 text-xs text-text-danger" role="alert">
                      {workbench.error}
                    </p>
                  )}
                </div>
              </div>
            ) : (
              <>
                <ChatSidebar
                  matterName={workbench.matter.name}
                  jobs={workbench.jobs}
                  activeJobId={workbench.activeJobId}
                  activeChatId={activeChatId}
                  jobStates={workbench.jobStates}
                  sessionMetaById={sessionMetaById}
                  open={chatSidebar.open}
                  hidden={zoom.zoom !== null}
                  onClose={() => chatSidebar.setOpen(false)}
                  onSelectChat={handleSidebarSelectChat}
                  onNewChat={handleSidebarNewChat}
                  onRenameChat={handleSidebarRenameChat}
                  onRemoveChat={handleSidebarRemoveChat}
                  onCreateJob={workbench.createJob}
                />

                {chatSidebar.open && (
                  <PanelResizeHandle
                    label="Width of the chat sidebar"
                    edge="right"
                    width={chatSidebar.width}
                    bounds={CHAT_SIDEBAR_BOUNDS}
                    variable={CHAT_SIDEBAR_WIDTH_VARIABLE}
                    containerRef={mainRef}
                    getAvailableWidth={() => mainRef.current?.clientWidth}
                    onWidthChange={chatSidebar.setWidth}
                    onCollapse={() => chatSidebar.setOpen(false)}
                    className={zoom.zoom === null ? 'hidden md:block' : 'hidden'}
                  />
                )}

                {isAgentVisible && (
                  <AgentPanel
                    matter={workbench.matter}
                    matterFolder={workbench.folderPath}
                    job={workbench.activeJob}
                    jobState={workbench.activeJobState}
                    matterFiles={workbench.matterFiles}
                    isSidePanel={isSidePanel}
                    agentSide={arrangement.agentSide}
                    activeSessions={activeSessions}
                    liveVoice={liveVoice}
                    onRecordJobChat={workbench.recordJobChat}
                    onSelectJobChat={workbench.selectJobChat}
                    onRenameJob={workbench.renameJob}
                    onSwapSide={swapAgentSide}
                    onHidePanel={toggleAgentHidden}
                    onOpenDocument={openMatterFile}
                    onOpenSourceChip={handleOpenSourceChip}
                    onOpenView={openViewTab}
                    onOpenFilesMenu={handleOpenFilesMenu}
                    onAddFiles={handleAddFiles}
                    addingFiles={addingFiles}
                    appendAttachment={pendingComposerAttachment}
                    onAppendAttachmentConsumed={handleComposerAttachmentConsumed}
                    zoomed={zoom.agentZoomed}
                    hidden={zoomCoversAgent}
                    onToggleZoom={zoom.canZoomAgent ? zoom.toggleAgentZoom : undefined}
                    chatSidebarOpen={chatSidebar.open && zoom.zoom === null}
                    externalSessionTitles={sessionTitlesById}
                    onSessionTitleChange={handleSessionTitleChange}
                  />
                )}

                {isSidePanel && (
                  <PanelResizeHandle
                    label="Width of the Agent panel"
                    edge={arrangement.agentSide === 'right' ? 'left' : 'right'}
                    width={panelWidths.agent}
                    bounds={PANEL_BOUNDS.agent}
                    variable={PANEL_WIDTH_VARIABLES.agent}
                    containerRef={mainRef}
                    getAvailableWidth={() => mainRef.current?.clientWidth}
                    onWidthChange={(width) => setPanelWidth('agent', width)}
                    className={cn(
                      zoom.zoom === null ? 'hidden md:block' : 'hidden',
                      arrangement.agentSide === 'right' && 'order-2'
                    )}
                  />
                )}

                {showDocumentsArea && (
                  <div
                    ref={documentsAreaRef}
                    data-testid="workbench-documents"
                    className={cn(
                      'relative min-h-0 min-w-0 flex-1 flex-row overflow-hidden',
                      zoom.agentZoomed
                        ? 'hidden'
                        : isSidePanel && !isDocumentZoomed
                          ? 'hidden md:flex'
                          : 'flex'
                    )}
                  >
                    {openPdfTabs.map((tab) => (
                      <PdfTabAnnotationBridge
                        key={tab.id}
                        tabId={tab.id}
                        document={tab.path}
                        sha256={sha256ByPath[tab.path]}
                        annotations={annotations}
                        activeAnnotationId={activeAnnotationId}
                        flash={
                          pdfFlash &&
                          pdfFlash.document === tab.path &&
                          (!pdfFlash.tabId || pdfFlash.tabId === tab.id)
                            ? pdfFlash.request
                            : null
                        }
                        boxMode={boxMode}
                        onBoxModeChange={setBoxMode}
                        onOpenAnnotation={handleOpenAnnotationFromPage}
                        onComment={handleDraftComment}
                        onAskAgent={handleDraftAskAgent}
                        onUseAsBasis={
                          basisChoosing && tab.path === basisSourcePath
                            ? handleUseAsBasis
                            : undefined
                        }
                        onRegister={registerPdfOverlayApi}
                        onMissingIdsChange={handleMissingIdsChange}
                      />
                    ))}
                    <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
                      <BasisContext.Provider value={basisContext}>
                        <PaneContainer
                          state={panesState}
                          dispatch={dispatchPanes}
                          files={paneFileAccess}
                          revisions={workbench.fileRevisions}
                          renderCustomTab={renderCustomTab}
                          renderPdfPageOverlay={renderPdfPageOverlay}
                          onPdfPageTextReady={handlePdfPageTextReady}
                          onPdfDocumentReady={placeLink.onPdfDocumentReady}
                          dividerSlot={
                            panesState.panes.length === 2 ? (
                              <PlaceLink
                                left={placeLink.left}
                                right={placeLink.right}
                                annotations={annotations}
                                dispatch={dispatchPanes}
                                onShowPlace={handleShowLinkedPlace}
                              />
                            ) : undefined
                          }
                          renderPdfToolbarEnd={renderPdfToolbarEnd}
                          renderTabStripTrailing={renderTabStripTrailing}
                          onOpenFilesMenu={handleOpenFilesMenu}
                          emptyState={documentsEmptyState}
                          hidden={zoom.agentZoomed}
                          zoomedPaneIndex={zoom.zoomedPaneIndex}
                          onToggleZoomPane={
                            zoom.canZoomDocuments ? zoom.toggleDocumentZoom : undefined
                          }
                        />
                      </BasisContext.Provider>
                      {historyTarget?.compareKind && historyCompare && historyCompareLoaders && (
                        <HistoryCompareView
                          className="absolute inset-0 z-20"
                          documentLabel={historyTarget.title}
                          documentPath={historyTarget.path}
                          kind={historyTarget.compareKind}
                          version={historyCompare}
                          loadVersion={historyCompareLoaders.loadVersion}
                          loadCurrent={historyCompareLoaders.loadCurrent}
                          diffPdfVersion={historyCompareLoaders.diffPdfVersion}
                          onClose={() => setHistoryCompare(null)}
                        />
                      )}
                    </div>
                    {isDrawerShown && (
                      <PanelResizeHandle
                        label="Width of the side drawer"
                        edge="left"
                        width={panelWidths.drawer}
                        bounds={PANEL_BOUNDS.drawer}
                        variable={PANEL_WIDTH_VARIABLES.drawer}
                        containerRef={mainRef}
                        getAvailableWidth={() => documentsAreaRef.current?.clientWidth}
                        onWidthChange={(width) => setPanelWidth('drawer', width)}
                        className="hidden lg:block"
                      />
                    )}
                    {filingTarget && historyApi && (
                      <div className={drawerClass}>
                        <MakeFilingPair
                          documentPath={filingTarget.path}
                          documentLabel={filingTarget.title}
                          versions={filingVersions}
                          gate={filingGate}
                          onJumpToBlocker={handleJumpToFilingBlocker}
                          onMakePair={handleMakeFilingPair}
                          onOpenInWord={paneFileAccess.openInWord}
                          onVerifyPdfs={handleVerifyFilingPdfs}
                          signSlot={
                            <SignButton
                              patleapSigningAvailable={patleapSigningAvailable}
                              gateResult={filingGate}
                              documentLabel={filingTarget.title}
                              onJumpToBlocker={handleJumpToFilingBlocker}
                              onCreateSignatureProposal={handleCreateSignatureProposal}
                            />
                          }
                          onClose={() => setFilingTarget(null)}
                        />
                      </div>
                    )}
                    {historyTarget && historyApi && (
                      <div className={drawerClass}>
                        <HistoryPanel
                          document={historyTarget.path}
                          documentLabel={historyTarget.title}
                          api={historyApi}
                          canCompare={historyTarget.compareKind !== null}
                          onCompare={setHistoryCompare}
                          onRestored={handleHistoryRestored}
                          onClose={closeHistory}
                        />
                      </div>
                    )}
                    {drawerOpen && activePdfTab && (
                      <div className={drawerClass}>
                        <AnnotationDrawer
                          document={activePdfTab.path}
                          documentLabel={activePdfTab.title}
                          annotations={annotations}
                          activeAnnotationId={activeAnnotationId}
                          onActiveAnnotationChange={setActiveAnnotationId}
                          onJumpToAnnotation={handleJumpToAnnotation}
                          onReply={handleDrawerReply}
                          onAskAgent={handleDrawerAskAgent}
                          onResolve={handleDrawerResolve}
                          onReopen={handleDrawerReopen}
                          currentSha256={sha256ByPath[activePdfTab.path]}
                          missingAnnotationIds={missingIdsByTab[activePdfTab.id]}
                          onClose={() => setDrawerOpen(false)}
                        />
                      </div>
                    )}
                  </div>
                )}
              </>
            )}
          </main>

          {isControlView && (
            <section
              aria-label={controlSection ? WORKBENCH_CONTROL_TITLES[controlSection] : undefined}
              data-testid="workbench-control-view"
              data-section={controlSection ?? undefined}
              className="absolute inset-0 z-10 flex min-h-0 min-w-0 flex-col overflow-hidden bg-background-primary [&>.h-dvh]:h-full [&>.h-dvh>div]:pt-0 [&>.h-screen]:h-full"
            >
              <WorkbenchControlProvider value={workbenchControlValue}>
                {controlContent}
              </WorkbenchControlProvider>
            </section>
          )}
        </div>
      </div>

      {fileDragActive && workbench.matter && workbench.activeJob && (
        <div
          aria-hidden="true"
          data-testid="workbench-file-drop-overlay"
          className="pointer-events-none absolute inset-x-2 bottom-2 top-[52px] z-[90] flex items-center justify-center rounded-xl border border-dashed border-border-primary bg-background-primary/80"
        >
          <div className="flex max-w-sm flex-col items-center px-6 text-center">
            <FilePlus2 className="h-5 w-5 text-text-secondary" />
            <p className="mt-2 text-[13px] font-medium text-text-primary">
              Drop to add to {workbench.matter.name}
            </p>
            <p className="mt-0.5 text-xs leading-relaxed text-text-tertiary">
              The files are copied into the matter folder and linked to {workbench.activeJob.title}.
              No file is overwritten.
            </p>
          </div>
        </div>
      )}

      {workbench.matter && workbench.activeJob && (
        <FilesMenu
          open={filesMenuOpen}
          onOpenChange={setFilesMenuOpen}
          files={filesMenuItems}
          views={filesMenuViews}
          onOpen={handleFilesMenuOpen}
          onOpenBeside={handleFilesMenuOpenBeside}
          onOpenView={handleFilesMenuOpenView}
          onAddToJob={handleAddFileToJob}
          onRemoveFromJob={handleRemoveFileFromJob}
          filedPath={basisSourcePath}
          onMarkAsFiled={basisContext ? handleMarkAsFiled : undefined}
          onAddFiles={handleAddFilesFromMenu}
          addingFiles={addingFiles}
        />
      )}

      <ConfirmMatterDialog
        pending={workbench.pendingFolder}
        onConfirm={workbench.confirmInitMatter}
        onCancel={workbench.cancelInitMatter}
      />
    </div>
  );
};
