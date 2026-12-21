import { type PaneAction, type PanesState, activePaneOf, paneActions } from './paneReducer';

/** The part of a keyboard event that the shortcuts read. */
export interface PaneKeyEvent {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}

/**
 * The keyboard moves of the panes. There is no tab drag in Milestone 1, so each move has a key:
 *
 * - Ctrl Tab, Ctrl Shift Tab: the next or the previous tab of the pane.
 * - ⌘ ⌥ ← and ⌘ ⌥ →: go to the pane on that side.
 * - ⌘ ⌥ ⇧ ← and ⌘ ⌥ ⇧ →: move the tab in front to the pane on that side.
 *
 * (Ctrl in the place of ⌘ on Windows and Linux.) Null means the key is not a pane shortcut.
 */
export function paneActionForKey(event: PaneKeyEvent, state: PanesState): PaneAction | null {
  const pane = activePaneOf(state);
  if (!pane) return null;

  if (event.key === 'Tab' && event.ctrlKey && !event.metaKey && !event.altKey) {
    const index = pane.tabs.findIndex((tab) => tab.id === pane.activeTabId);
    const step = event.shiftKey ? pane.tabs.length - 1 : 1;
    const next = pane.tabs[(index + step) % pane.tabs.length];
    return next.id === pane.activeTabId ? null : paneActions.setActiveTab(next.id);
  }

  const isArrow = event.key === 'ArrowLeft' || event.key === 'ArrowRight';
  if (!isArrow || !event.altKey || !(event.metaKey || event.ctrlKey)) return null;
  const side = event.key === 'ArrowLeft' ? 0 : 1;

  if (!event.shiftKey) {
    return side < state.panes.length && side !== state.activePaneIndex
      ? paneActions.setActivePane(side)
      : null;
  }

  const isAlreadyThere = state.panes.length === 2 ? state.activePaneIndex === side : side === 0;
  return isAlreadyThere ? null : paneActions.moveTabToOtherPane(pane.activeTabId);
}
