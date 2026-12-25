import { useCallback, useRef, useState } from 'react';
import { clampPanelWidth, type PanelBounds } from '../panes/panelWidths';

export const CHAT_SIDEBAR_BOUNDS: PanelBounds = {
  min: 200,
  max: 420,
  defaultWidth: 248,
  maxShare: 0.35,
};

export const CHAT_SIDEBAR_WIDTH_VARIABLE = '--workbench-chat-sidebar-width';
export const CHAT_SIDEBAR_STORAGE_KEY = 'patbeam.workbench.chatSidebar.v1';

export interface ChatSidebarState {
  open: boolean;
  width: number;
}

export interface ChatSidebarStore {
  getItem: (key: string) => string | null;
  setItem: (key: string, value: string) => void;
}

export function defaultChatSidebarState(): ChatSidebarState {
  return {
    open: true,
    width: CHAT_SIDEBAR_BOUNDS.defaultWidth,
  };
}

export function readChatSidebarState(
  storage: Pick<ChatSidebarStore, 'getItem'> | undefined
): ChatSidebarState {
  const defaults = defaultChatSidebarState();
  try {
    const parsed: unknown = JSON.parse(storage?.getItem(CHAT_SIDEBAR_STORAGE_KEY) ?? 'null');
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
      return defaults;
    }
    const record = parsed as Record<string, unknown>;
    return {
      open: typeof record.open === 'boolean' ? record.open : defaults.open,
      width:
        typeof record.width === 'number' && Number.isFinite(record.width)
          ? clampPanelWidth(CHAT_SIDEBAR_BOUNDS, record.width)
          : defaults.width,
    };
  } catch {
    return defaults;
  }
}

function browserStorage(): ChatSidebarStore | undefined {
  try {
    return window.localStorage;
  } catch {
    return undefined;
  }
}

export function useChatSidebarState(): {
  open: boolean;
  width: number;
  setOpen: (open: boolean) => void;
  toggleOpen: () => void;
  setWidth: (width: number) => void;
} {
  const [state, setState] = useState<ChatSidebarState>(() =>
    readChatSidebarState(browserStorage())
  );
  const stateRef = useRef(state);

  const persist = useCallback((next: ChatSidebarState) => {
    stateRef.current = next;
    setState(next);
    try {
      browserStorage()?.setItem(CHAT_SIDEBAR_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // Ignore storage quota or privacy restrictions; state remains live for this session.
    }
  }, []);

  const setOpen = useCallback(
    (open: boolean) => {
      if (stateRef.current.open === open) return;
      persist({ ...stateRef.current, open });
    },
    [persist]
  );

  const toggleOpen = useCallback(() => {
    persist({ ...stateRef.current, open: !stateRef.current.open });
  }, [persist]);

  const setWidth = useCallback(
    (width: number) => {
      const clamped = clampPanelWidth(CHAT_SIDEBAR_BOUNDS, width);
      if (stateRef.current.width === clamped) return;
      persist({ ...stateRef.current, width: clamped });
    },
    [persist]
  );

  return {
    open: state.open,
    width: state.width,
    setOpen,
    toggleOpen,
    setWidth,
  };
}

export function formatCompactRelativeTime(isoTimestamp: string | undefined, nowMs = Date.now()): string {
  if (!isoTimestamp) return '';
  const parsed = Date.parse(isoTimestamp);
  if (Number.isNaN(parsed)) return '';
  const diffSec = Math.max(0, Math.floor((nowMs - parsed) / 1000));
  if (diffSec < 60) return 'now';
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m`;
  const diffHours = Math.floor(diffMin / 60);
  if (diffHours < 24) return `${diffHours}h`;
  const diffDays = Math.floor(diffHours / 24);
  if (diffDays < 30) return `${diffDays}d`;
  const diffMonths = Math.floor(diffDays / 30);
  if (diffMonths < 12) return `${diffMonths}mo`;
  return `${Math.floor(diffMonths / 12)}y`;
}
