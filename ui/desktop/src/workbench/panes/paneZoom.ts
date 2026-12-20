import type { PaneKeyEvent } from './paneKeys';
import {
  type PaneAction,
  type PanesState,
  activePaneOf,
  initialPanesState,
  paneActions,
  paneReducer,
} from './paneReducer';

/**
 * The surface that fills the workspace for now: the Agent panel or one document pane. The other
 * surfaces stay mounted and hide, so a chat, a PDF, a view and a web page keep their state.
 *
 * The zoom is not part of the saved arrangement: the app opens in the saved split.
 * A document pane is named by its id, not by its index: the index changes when the other pane
 * closes or when the panes swap, and the zoom must not go to a different pane then.
 */
export type ZoomTarget = 'agent' | { kind: 'document'; paneId: string };
export type ZoomedPane = ZoomTarget | null;

export interface WorkbenchPanesState {
  panes: PanesState;
  zoom: ZoomedPane;
}

export type ZoomAction = { type: 'toggleZoom'; target: ZoomTarget } | { type: 'clearZoom' };

export const zoomActions = {
  /** Zooms the surface. When a surface is zoomed already, this goes back to the split. */
  toggle: (target: ZoomTarget): ZoomAction => ({ type: 'toggleZoom', target }),
  clear: (): ZoomAction => ({ type: 'clearZoom' }),
};

export const initialWorkbenchPanesState: WorkbenchPanesState = {
  panes: initialPanesState,
  zoom: null,
};

/** The pane actions that put a document in front of the person. */
const SHOWS_A_DOCUMENT: ReadonlySet<PaneAction['type']> = new Set([
  'openTab',
  'openBeside',
  'setActiveTab',
  'setActivePane',
  'jumpToPage',
  'moveTabToOtherPane',
]);

/**
 * The zoom after a pane action. The zoom ends when it would hide what the action shows:
 * - "Open beside" always ends it: the person asked for two documents side by side.
 * - A zoomed Agent panel ends when a document opens or comes in front.
 * - A zoomed document pane ends when it closes, or when the person goes to the other pane.
 * - Other panes (a job or a matter change) end it too.
 */
export function zoomAfterPaneAction(
  zoom: ZoomedPane,
  action: PaneAction,
  next: PanesState
): ZoomedPane {
  if (zoom === null) return null;
  if (action.type === 'restore' || action.type === 'openBeside') return null;
  if (zoom === 'agent') return SHOWS_A_DOCUMENT.has(action.type) ? null : zoom;
  return activePaneOf(next)?.id === zoom.paneId ? zoom : null;
}

function toggleZoom(state: WorkbenchPanesState, target: ZoomTarget): WorkbenchPanesState {
  if (state.zoom !== null) return { ...state, zoom: null };
  if (target === 'agent') return { ...state, zoom: target };
  const paneIndex = state.panes.panes.findIndex((pane) => pane.id === target.paneId);
  if (paneIndex === -1) return state;
  return {
    panes: paneReducer(state.panes, paneActions.setActivePane(paneIndex)),
    zoom: target,
  };
}

/** `paneReducer` with the zoom: each pane action also decides if the zoom stays. */
export function workbenchPanesReducer(
  state: WorkbenchPanesState,
  action: PaneAction | ZoomAction
): WorkbenchPanesState {
  if (action.type === 'clearZoom') return state.zoom === null ? state : { ...state, zoom: null };
  if (action.type === 'toggleZoom') return toggleZoom(state, action.target);
  const panes = paneReducer(state.panes, action);
  const zoom = zoomAfterPaneAction(state.zoom, action, panes);
  return panes === state.panes && zoom === state.zoom ? state : { panes, zoom };
}

/** What the shell shows now, without the zoom. */
export interface ZoomContext {
  /** The Agent panel is in the layout. */
  agentShown: boolean;
  /** The documents area is in the layout. */
  documentsShown: boolean;
  panes: PanesState;
}

/** True when a zoom gives the surface more room: there is a second surface that it can cover. */
export function canZoom(target: ZoomTarget, context: ZoomContext): boolean {
  if (target === 'agent') return context.agentShown && context.documentsShown;
  if (!context.documentsShown) return false;
  const { panes, singlePaneView } = context.panes;
  const showsTwoPanes = panes.length === 2 && !singlePaneView;
  return panes.some((pane) => pane.id === target.paneId) && (context.agentShown || showsTwoPanes);
}

/** The zoom in effect. A zoom that the layout cannot show (its surface is gone) counts as none. */
export function shownZoom(zoom: ZoomedPane, context: ZoomContext): ZoomedPane {
  return zoom !== null && canZoom(zoom, context) ? zoom : null;
}

/** ⌘ ⇧ Enter (Ctrl Shift Enter on Windows and Linux). Enter and ⌘ Enter stay with the chat. */
export function isZoomShortcut(event: PaneKeyEvent): boolean {
  return (
    event.key === 'Enter' && event.shiftKey && (event.metaKey || event.ctrlKey) && !event.altKey
  );
}

export function zoomShortcutLabel(): string {
  const isMac = (window?.electron?.platform || 'darwin') === 'darwin';
  return isMac ? '⌘⇧↩' : 'Ctrl+Shift+Enter';
}

/** Each surface that can zoom has this attribute: `agent`, or `document` with `data-pane-id`. */
export const ZOOM_SURFACE_ATTRIBUTE = 'data-zoom-surface';

/** The surface that holds the element (the element with the focus), or null. */
export function zoomTargetOfElement(element: Element | null): ZoomTarget | null {
  const surface = element?.closest<HTMLElement>(`[${ZOOM_SURFACE_ATTRIBUTE}]`);
  if (!surface) return null;
  if (surface.getAttribute(ZOOM_SURFACE_ATTRIBUTE) === 'agent') return 'agent';
  const paneId = surface.dataset.paneId;
  return paneId ? { kind: 'document', paneId } : null;
}
