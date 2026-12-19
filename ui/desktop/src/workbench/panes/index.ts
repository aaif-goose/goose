export {
  DEFAULT_SPLIT,
  MAX_DOCUMENT_PANES,
  MAX_SPLIT,
  MIN_SPLIT,
  type OpenPane,
  type PaneAction,
  type PaneJump,
  type PaneTab,
  type PaneTabKind,
  type PanesState,
  type TabInput,
  activePaneOf,
  activeTabOf,
  findTab,
  getTab,
  initialPanesState,
  paneActions,
  paneInvariantViolations,
  paneReducer,
  restoreArrangement,
  serializeArrangement,
  tabKey,
} from './paneReducer';
export { type PaneKeyEvent, paneActionForKey } from './paneKeys';
export {
  PaneContainer,
  type CustomTabContext,
  type PaneContainerProps,
  type PaneFileAccess,
} from './PaneContainer';
export { PaneDivider, type PaneDividerProps } from './PaneDivider';
export { TabStrip, type TabStripProps } from './TabStrip';
export { ImagePane, type ImagePaneProps } from './kinds/ImagePane';
export { MarkdownPane, type MarkdownPaneProps } from './kinds/MarkdownPane';
export { tabForFile } from './tabForFile';
