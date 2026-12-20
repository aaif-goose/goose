import { useCallback, useRef, useState } from 'react';

/** The panels beside the documents that the person can make wider or narrower. */
export type ResizablePanel = 'agent' | 'drawer';

export interface PanelBounds {
  min: number;
  max: number;
  defaultWidth: number;
  /** The largest share of the shared width that the panel takes. The documents keep the remainder. */
  maxShare: number;
}

export const PANEL_BOUNDS: Record<ResizablePanel, PanelBounds> = {
  agent: { min: 280, max: 620, defaultWidth: 372, maxShare: 0.5 },
  drawer: { min: 260, max: 520, defaultWidth: 300, maxShare: 0.5 },
};

/** The CSS variables that hold the widths. The classes of the panels read them. */
export const PANEL_WIDTH_VARIABLES: Record<ResizablePanel, string> = {
  agent: '--workbench-agent-width',
  drawer: '--workbench-drawer-width',
};

export const PANEL_WIDTHS_STORAGE_KEY = 'patbeam.workbench.panelWidths.v1';

export type PanelWidths = Record<ResizablePanel, number>;

/** The part of `localStorage` that the widths use. */
export interface PanelWidthStore {
  getItem: (key: string) => string | null;
  setItem: (key: string, value: string) => void;
}

const PANELS = Object.keys(PANEL_BOUNDS) as ResizablePanel[];

/**
 * The width that a panel can have. `availableWidth` is the width that the panel shares with the
 * documents; the CSS of the panel has the same limit (`max-width: max(min, 50%)`).
 */
export function clampPanelWidth(
  bounds: PanelBounds,
  width: number,
  availableWidth?: number
): number {
  const shareLimit =
    availableWidth !== undefined && availableWidth > 0
      ? Math.max(bounds.min, Math.floor(availableWidth * bounds.maxShare))
      : bounds.max;
  return Math.round(Math.min(bounds.max, shareLimit, Math.max(bounds.min, width)));
}

export function defaultPanelWidths(): PanelWidths {
  return { agent: PANEL_BOUNDS.agent.defaultWidth, drawer: PANEL_BOUNDS.drawer.defaultWidth };
}

/** Reads the kept widths. A value that is absent, not a number or out of bounds becomes safe. */
export function readPanelWidths(
  storage: Pick<PanelWidthStore, 'getItem'> | undefined
): PanelWidths {
  const widths = defaultPanelWidths();
  try {
    const stored: unknown = JSON.parse(storage?.getItem(PANEL_WIDTHS_STORAGE_KEY) ?? 'null');
    if (typeof stored !== 'object' || stored === null) return widths;
    for (const panel of PANELS) {
      const value = (stored as Record<string, unknown>)[panel];
      if (typeof value === 'number' && Number.isFinite(value)) {
        widths[panel] = clampPanelWidth(PANEL_BOUNDS[panel], value);
      }
    }
  } catch {
    return defaultPanelWidths();
  }
  return widths;
}

function browserStorage(): PanelWidthStore | undefined {
  try {
    return window.localStorage;
  } catch {
    return undefined;
  }
}

/** The widths of the Agent panel and the drawer, kept on this computer between sessions. */
export function usePanelWidths(): [PanelWidths, (panel: ResizablePanel, width: number) => void] {
  const [widths, setWidths] = useState(() => readPanelWidths(browserStorage()));
  const widthsRef = useRef(widths);

  const setPanelWidth = useCallback((panel: ResizablePanel, width: number) => {
    const next = { ...widthsRef.current, [panel]: clampPanelWidth(PANEL_BOUNDS[panel], width) };
    widthsRef.current = next;
    setWidths(next);
    try {
      browserStorage()?.setItem(PANEL_WIDTHS_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // A full or blocked store must not stop the resize; the width stays for this session.
    }
  }, []);

  return [widths, setPanelWidth];
}
