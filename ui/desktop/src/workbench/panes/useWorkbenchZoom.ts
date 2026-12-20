import { type Dispatch, useCallback, useEffect, useMemo, useRef } from 'react';
import { activePaneOf } from './paneReducer';
import {
  type ZoomAction,
  type ZoomContext,
  type ZoomTarget,
  type ZoomedPane,
  canZoom,
  isZoomShortcut,
  shownZoom,
  zoomActions,
  zoomTargetOfElement,
} from './paneZoom';

export interface WorkbenchZoomOptions extends ZoomContext {
  /** The zoom from `workbenchPanesReducer`. */
  zoom: ZoomedPane;
  dispatch: Dispatch<ZoomAction>;
  /** False while a control view is in front of the workbench: the key does nothing. */
  shortcutEnabled: boolean;
}

export interface WorkbenchZoom {
  /** The zoom in effect now. Draw from this value, not from the state. */
  zoom: ZoomedPane;
  agentZoomed: boolean;
  /** The index of the zoomed document pane, or null. */
  zoomedPaneIndex: number | null;
  canZoomAgent: boolean;
  /** True when a zoom gives a document pane more room. It is the same for the two panes. */
  canZoomDocuments: boolean;
  toggleAgentZoom: () => void;
  toggleDocumentZoom: (paneIndex: number) => void;
}

// A dialog and a menu keep their Enter: the Files menu opens a file beside with ⌘ Enter.
const KEEPS_ITS_ENTER = '[role="dialog"], [role="menu"]';

/**
 * The zoom of the workbench: what shows, the two toggles, and the key ⌘ ⇧ Enter.
 * Call it one time, in the shell.
 */
export function useWorkbenchZoom({
  zoom,
  panes,
  dispatch,
  agentShown,
  documentsShown,
  shortcutEnabled,
}: WorkbenchZoomOptions): WorkbenchZoom {
  const context = useMemo<ZoomContext>(
    () => ({ agentShown, documentsShown, panes }),
    [agentShown, documentsShown, panes]
  );
  const shown = shownZoom(zoom, context);

  // A zoom that the layout cannot show must not come back later, when the layout changes again.
  useEffect(() => {
    if (zoom !== null && shown === null) dispatch(zoomActions.clear());
  }, [zoom, shown, dispatch]);

  const latestRef = useRef({ context, shown, shortcutEnabled });
  latestRef.current = { context, shown, shortcutEnabled };

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (!isZoomShortcut(event) || event.isComposing) return;
      const latest = latestRef.current;
      if (!latest.shortcutEnabled) return;
      const origin = event.target instanceof Element ? event.target : null;
      if (origin?.closest(KEEPS_ITS_ENTER)) return;

      let target: ZoomTarget | null = latest.shown;
      if (target === null) {
        const activePane = activePaneOf(latest.context.panes);
        const candidate: ZoomTarget =
          zoomTargetOfElement(origin) ??
          (activePane ? { kind: 'document', paneId: activePane.id } : 'agent');
        target = canZoom(candidate, latest.context) ? candidate : null;
      }
      if (target === null) return;

      // In the capture phase, so that the composer does not also add a line.
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) dispatch(zoomActions.toggle(target));
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [dispatch]);

  const toggleAgentZoom = useCallback(() => dispatch(zoomActions.toggle('agent')), [dispatch]);
  const toggleDocumentZoom = useCallback(
    (paneIndex: number) => {
      const pane = latestRef.current.context.panes.panes[paneIndex];
      if (pane) dispatch(zoomActions.toggle({ kind: 'document', paneId: pane.id }));
    },
    [dispatch]
  );

  const zoomedPaneId = shown !== null && shown !== 'agent' ? shown.paneId : null;
  const zoomedPaneIndex =
    zoomedPaneId === null ? null : panes.panes.findIndex((pane) => pane.id === zoomedPaneId);
  const showsTwoPanes = panes.panes.length === 2 && !panes.singlePaneView;

  return {
    zoom: shown,
    agentZoomed: shown === 'agent',
    zoomedPaneIndex,
    canZoomAgent: agentShown && documentsShown,
    canZoomDocuments: documentsShown && panes.panes.length > 0 && (agentShown || showsTwoPanes),
    toggleAgentZoom,
    toggleDocumentZoom,
  };
}
