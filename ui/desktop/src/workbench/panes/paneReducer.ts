import type { DocumentPane, PaneTab, PaneTabKind } from '@patbeam/craft';

/**
 * The document panes beside the agent: at most two, each with tabs.
 *
 * Invariants (see `paneInvariantViolations`):
 * - never more than `MAX_DOCUMENT_PANES` panes,
 * - never an empty pane (a pane that loses its last tab collapses),
 * - each pane has exactly one tab in front, and it is one of its own tabs.
 *
 * The reducer is pure. Ids come from the counter `seq` in the state.
 */

export const MAX_DOCUMENT_PANES = 2;
export const DEFAULT_SPLIT = 0.5;
export const MIN_SPLIT = 0.2;
export const MAX_SPLIT = 0.8;

export type { PaneTab, PaneTabKind };

/** A pane on screen. Stricter than the saved `DocumentPane`: the tab in front is always set. */
export interface OpenPane {
  id: string;
  tabs: PaneTab[];
  activeTabId: string;
}

/** A tab before it has an id. */
export type TabInput = Omit<PaneTab, 'id'>;

/** A request to go to a page of a tab that is already open. `seq` makes each request distinct. */
export interface PaneJump {
  tabId: string;
  page: number;
  seq: number;
}

export interface PanesState {
  panes: OpenPane[];
  activePaneIndex: number;
  /** The share of the width that the first pane takes when two panes show. */
  split: number;
  /** True while the window is too narrow for two panes: one pane shows, the other is one tab away. */
  singlePaneView: boolean;
  jump: PaneJump | null;
  seq: number;
}

export type PaneAction =
  | { type: 'openTab'; tab: TabInput; allowDuplicate: boolean }
  | { type: 'openBeside'; tab: TabInput; allowDuplicate: boolean }
  | { type: 'closeTab'; tabId: string }
  | { type: 'setActiveTab'; tabId: string }
  | { type: 'setActivePane'; paneIndex: number }
  | { type: 'moveTabToOtherPane'; tabId: string }
  | { type: 'swapPanes' }
  | { type: 'pruneMissingFiles'; existingPaths: readonly string[] }
  | { type: 'updateTab'; tabId: string; patch: { title?: string; page?: number; url?: string } }
  | { type: 'jumpToPage'; tabId: string; page: number }
  | { type: 'setSplit'; split: number }
  | { type: 'setSinglePaneView'; single: boolean }
  | { type: 'restore'; panes: unknown };

export const initialPanesState: PanesState = {
  panes: [],
  activePaneIndex: 0,
  split: DEFAULT_SPLIT,
  singlePaneView: false,
  jump: null,
  seq: 0,
};

export const paneActions = {
  openTab: (tab: TabInput, options: { allowDuplicate?: boolean } = {}): PaneAction => ({
    type: 'openTab',
    tab,
    allowDuplicate: options.allowDuplicate ?? false,
  }),
  openBeside: (tab: TabInput, options: { allowDuplicate?: boolean } = {}): PaneAction => ({
    type: 'openBeside',
    tab,
    allowDuplicate: options.allowDuplicate ?? false,
  }),
  closeTab: (tabId: string): PaneAction => ({ type: 'closeTab', tabId }),
  setActiveTab: (tabId: string): PaneAction => ({ type: 'setActiveTab', tabId }),
  setActivePane: (paneIndex: number): PaneAction => ({ type: 'setActivePane', paneIndex }),
  moveTabToOtherPane: (tabId: string): PaneAction => ({ type: 'moveTabToOtherPane', tabId }),
  swapPanes: (): PaneAction => ({ type: 'swapPanes' }),
  pruneMissingFiles: (existingPaths: readonly string[]): PaneAction => ({
    type: 'pruneMissingFiles',
    existingPaths,
  }),
  updateTab: (
    tabId: string,
    patch: { title?: string; page?: number; url?: string }
  ): PaneAction => ({
    type: 'updateTab',
    tabId,
    patch,
  }),
  jumpToPage: (tabId: string, page: number): PaneAction => ({ type: 'jumpToPage', tabId, page }),
  setSplit: (split: number): PaneAction => ({ type: 'setSplit', split }),
  setSinglePaneView: (single: boolean): PaneAction => ({ type: 'setSinglePaneView', single }),
  restore: (panes: unknown): PaneAction => ({ type: 'restore', panes }),
};

/** Two tabs with the same key show the same thing: the same file, the same view or the same page. */
export function tabKey(tab: Pick<PaneTab, 'kind' | 'path' | 'url' | 'title'>): string {
  if (tab.path !== undefined) return `${tab.kind}:path:${tab.path}`;
  if (tab.url !== undefined) return `${tab.kind}:url:${tab.url}`;
  return `${tab.kind}:title:${tab.title}`;
}

interface TabLocation {
  paneIndex: number;
  tabIndex: number;
}

export function findTab(state: PanesState, tabId: string): TabLocation | null {
  for (let paneIndex = 0; paneIndex < state.panes.length; paneIndex += 1) {
    const tabIndex = state.panes[paneIndex].tabs.findIndex((tab) => tab.id === tabId);
    if (tabIndex !== -1) return { paneIndex, tabIndex };
  }
  return null;
}

export function getTab(state: PanesState, tabId: string): PaneTab | null {
  const location = findTab(state, tabId);
  return location ? state.panes[location.paneIndex].tabs[location.tabIndex] : null;
}

export function activeTabOf(pane: OpenPane): PaneTab {
  return pane.tabs.find((tab) => tab.id === pane.activeTabId) ?? pane.tabs[0];
}

export function activePaneOf(state: PanesState): OpenPane | null {
  return state.panes[state.activePaneIndex] ?? null;
}

function clampSplit(split: number): number {
  if (!Number.isFinite(split)) return DEFAULT_SPLIT;
  return Math.min(MAX_SPLIT, Math.max(MIN_SPLIT, split));
}

function isValidPage(page: unknown): page is number {
  return typeof page === 'number' && Number.isInteger(page) && page > 0;
}

function cleanTab(input: TabInput, id: string): PaneTab {
  const tab: PaneTab = { id, kind: input.kind, title: input.title.trim() || 'Untitled' };
  if (input.path !== undefined) tab.path = input.path;
  if (input.url !== undefined) tab.url = input.url;
  if (isValidPage(input.page)) tab.page = input.page;
  return tab;
}

function replacePane(panes: OpenPane[], paneIndex: number, pane: OpenPane): OpenPane[] {
  return panes.map((current, index) => (index === paneIndex ? pane : current));
}

function findByKey(
  state: PanesState,
  key: string,
  paneIndexes: readonly number[]
): TabLocation | null {
  for (const paneIndex of paneIndexes) {
    const pane = state.panes[paneIndex];
    if (!pane) continue;
    const tabIndex = pane.tabs.findIndex((tab) => tabKey(tab) === key);
    if (tabIndex !== -1) return { paneIndex, tabIndex };
  }
  return null;
}

function addPaneWithTab(state: PanesState, input: TabInput, focus: boolean): PanesState {
  const tab = cleanTab(input, `t${state.seq + 1}`);
  const pane: OpenPane = { id: `p${state.seq + 2}`, tabs: [tab], activeTabId: tab.id };
  const panes = [...state.panes, pane];
  return {
    ...state,
    panes,
    activePaneIndex: focus ? panes.length - 1 : state.activePaneIndex,
    seq: state.seq + 2,
  };
}

function addTabToPane(
  state: PanesState,
  paneIndex: number,
  input: TabInput,
  focus: boolean
): PanesState {
  const pane = state.panes[paneIndex];
  const tab = cleanTab(input, `t${state.seq + 1}`);
  return {
    ...state,
    panes: replacePane(state.panes, paneIndex, {
      ...pane,
      tabs: [...pane.tabs, tab],
      activeTabId: tab.id,
    }),
    activePaneIndex: focus ? paneIndex : state.activePaneIndex,
    seq: state.seq + 1,
  };
}

/** Puts an open tab in front. With a page, the tab also goes to that page. */
function showExistingTab(
  state: PanesState,
  location: TabLocation,
  page: number | undefined,
  focus: boolean
): PanesState {
  const pane = state.panes[location.paneIndex];
  const tab = pane.tabs[location.tabIndex];
  const goesToPage = isValidPage(page);
  const nextTab = goesToPage ? { ...tab, page } : tab;
  return {
    ...state,
    panes: replacePane(state.panes, location.paneIndex, {
      ...pane,
      tabs: goesToPage
        ? pane.tabs.map((current, index) => (index === location.tabIndex ? nextTab : current))
        : pane.tabs,
      activeTabId: tab.id,
    }),
    activePaneIndex: focus ? location.paneIndex : state.activePaneIndex,
    jump: goesToPage ? { tabId: tab.id, page, seq: state.seq + 1 } : state.jump,
    seq: goesToPage ? state.seq + 1 : state.seq,
  };
}

function openTab(state: PanesState, input: TabInput, allowDuplicate: boolean): PanesState {
  if (state.panes.length === 0) return addPaneWithTab(state, input, true);
  if (!allowDuplicate) {
    const otherPanes = state.panes.map((_, index) => index);
    const existing = findByKey(state, tabKey(input), [state.activePaneIndex, ...otherPanes]);
    if (existing) return showExistingTab(state, existing, input.page, true);
  }
  return addTabToPane(state, state.activePaneIndex, input, true);
}

/**
 * Opens in the other pane, and makes that pane when only one exists. A third pane is never made.
 * The person stays in the pane they work in, except when only one pane shows.
 */
function openBeside(state: PanesState, input: TabInput, allowDuplicate: boolean): PanesState {
  if (state.panes.length === 0) return addPaneWithTab(state, input, true);
  const focus = state.singlePaneView;
  if (state.panes.length < MAX_DOCUMENT_PANES) return addPaneWithTab(state, input, focus);
  const target = state.activePaneIndex === 0 ? 1 : 0;
  if (!allowDuplicate) {
    const existing = findByKey(state, tabKey(input), [target]);
    if (existing) return showExistingTab(state, existing, input.page, focus);
  }
  return addTabToPane(state, target, input, focus);
}

/** Removes tabs, collapses each pane that has none left, and keeps one valid tab in front per pane. */
function removeTabs(state: PanesState, shouldRemove: (tab: PaneTab) => boolean): PanesState {
  const activePaneId = state.panes[state.activePaneIndex]?.id;
  let removedAny = false;
  const panes: OpenPane[] = [];
  let collapsedBeforeActive = 0;

  state.panes.forEach((pane, paneIndex) => {
    const tabs = pane.tabs.filter((tab) => !shouldRemove(tab));
    if (tabs.length === pane.tabs.length) {
      panes.push(pane);
      return;
    }
    removedAny = true;
    if (tabs.length === 0) {
      if (paneIndex < state.activePaneIndex) collapsedBeforeActive += 1;
      return;
    }
    let activeTabId = pane.activeTabId;
    if (!tabs.some((tab) => tab.id === activeTabId)) {
      const oldIndex = pane.tabs.findIndex((tab) => tab.id === pane.activeTabId);
      const nextRight = pane.tabs.slice(oldIndex + 1).find((tab) => !shouldRemove(tab));
      activeTabId = (nextRight ?? tabs[tabs.length - 1]).id;
    }
    panes.push({ ...pane, tabs, activeTabId });
  });

  if (!removedAny) return state;

  const keptActiveIndex = panes.findIndex((pane) => pane.id === activePaneId);
  const activePaneIndex =
    keptActiveIndex !== -1
      ? keptActiveIndex
      : Math.max(0, Math.min(state.activePaneIndex - collapsedBeforeActive, panes.length - 1));
  const jump =
    state.jump && panes.some((pane) => pane.tabs.some((tab) => tab.id === state.jump?.tabId))
      ? state.jump
      : null;
  return { ...state, panes, activePaneIndex, jump };
}

function setActiveTab(state: PanesState, tabId: string): PanesState {
  const location = findTab(state, tabId);
  if (!location) return state;
  const pane = state.panes[location.paneIndex];
  if (pane.activeTabId === tabId && state.activePaneIndex === location.paneIndex) return state;
  return {
    ...state,
    panes: replacePane(state.panes, location.paneIndex, { ...pane, activeTabId: tabId }),
    activePaneIndex: location.paneIndex,
  };
}

/** The pane with one tab taken out, or null when that was its last tab. */
function paneWithoutTabAt(pane: OpenPane, tabIndex: number): OpenPane | null {
  const tabs = pane.tabs.filter((_, index) => index !== tabIndex);
  if (tabs.length === 0) return null;
  const removedWasInFront = pane.tabs[tabIndex].id === pane.activeTabId;
  const activeTabId = removedWasInFront
    ? tabs[Math.min(tabIndex, tabs.length - 1)].id
    : pane.activeTabId;
  return { ...pane, tabs, activeTabId };
}

/**
 * Moves a tab to the other pane and follows it. With one pane, the tab gets a new pane of its own,
 * but only when the pane keeps a tab: moving the only tab would change nothing.
 */
function moveTabToOtherPane(state: PanesState, tabId: string): PanesState {
  const location = findTab(state, tabId);
  if (!location) return state;
  const source = state.panes[location.paneIndex];
  const tab = source.tabs[location.tabIndex];
  const remaining = paneWithoutTabAt(source, location.tabIndex);

  if (state.panes.length < MAX_DOCUMENT_PANES) {
    if (!remaining) return state;
    const pane: OpenPane = { id: `p${state.seq + 1}`, tabs: [tab], activeTabId: tab.id };
    return { ...state, panes: [remaining, pane], activePaneIndex: 1, seq: state.seq + 1 };
  }

  const targetIndex = location.paneIndex === 0 ? 1 : 0;
  const target = state.panes[targetIndex];
  const targetWithTab: OpenPane = { ...target, tabs: [...target.tabs, tab], activeTabId: tab.id };
  const panes = state.panes.flatMap((_pane, index) => {
    if (index === targetIndex) return [targetWithTab];
    return remaining ? [remaining] : [];
  });
  return { ...state, panes, activePaneIndex: panes.indexOf(targetWithTab) };
}

function swapPanes(state: PanesState): PanesState {
  if (state.panes.length < 2) return state;
  const activePaneId = state.panes[state.activePaneIndex].id;
  const panes = [...state.panes].reverse();
  return {
    ...state,
    panes,
    activePaneIndex: panes.findIndex((pane) => pane.id === activePaneId),
    split: clampSplit(1 - state.split),
  };
}

function updateTab(
  state: PanesState,
  tabId: string,
  patch: { title?: string; page?: number; url?: string }
): PanesState {
  const location = findTab(state, tabId);
  if (!location) return state;
  const pane = state.panes[location.paneIndex];
  const tab = pane.tabs[location.tabIndex];
  const title = patch.title?.trim() || tab.title;
  const page = isValidPage(patch.page) ? patch.page : tab.page;
  const url = patch.url?.trim() || tab.url;
  if (title === tab.title && page === tab.page && url === tab.url) return state;
  const nextTab: PaneTab = { ...tab, title };
  if (page !== undefined) nextTab.page = page;
  if (url !== undefined) nextTab.url = url;
  return {
    ...state,
    panes: replacePane(state.panes, location.paneIndex, {
      ...pane,
      tabs: pane.tabs.map((current, index) => (index === location.tabIndex ? nextTab : current)),
    }),
  };
}

export function paneReducer(state: PanesState, action: PaneAction): PanesState {
  switch (action.type) {
    case 'openTab':
      return openTab(state, action.tab, action.allowDuplicate);
    case 'openBeside':
      return openBeside(state, action.tab, action.allowDuplicate);
    case 'closeTab':
      return removeTabs(state, (tab) => tab.id === action.tabId);
    case 'setActiveTab':
      return setActiveTab(state, action.tabId);
    case 'setActivePane':
      return action.paneIndex >= 0 &&
        action.paneIndex < state.panes.length &&
        action.paneIndex !== state.activePaneIndex
        ? { ...state, activePaneIndex: action.paneIndex }
        : state;
    case 'moveTabToOtherPane':
      return moveTabToOtherPane(state, action.tabId);
    case 'swapPanes':
      return swapPanes(state);
    case 'pruneMissingFiles': {
      const existing = new Set(action.existingPaths);
      return removeTabs(state, (tab) => tab.path !== undefined && !existing.has(tab.path));
    }
    case 'updateTab':
      return updateTab(state, action.tabId, action.patch);
    case 'jumpToPage': {
      const location = findTab(state, action.tabId);
      return location ? showExistingTab(state, location, action.page, true) : state;
    }
    case 'setSplit': {
      const split = clampSplit(action.split);
      return split === state.split ? state : { ...state, split };
    }
    case 'setSinglePaneView':
      return action.single === state.singlePaneView
        ? state
        : { ...state, singlePaneView: action.single };
    case 'restore':
      return {
        ...restoreArrangement(action.panes),
        split: state.split,
        singlePaneView: state.singlePaneView,
      };
  }
}

/** The panes as the arrangement of a job saves them (`Arrangement.panes` of `@patbeam/craft`). */
export function serializeArrangement(state: PanesState): DocumentPane[] {
  return state.panes.map((pane) => ({
    id: pane.id,
    tabs: pane.tabs.map((tab) => ({ ...tab })),
    activeTabId: pane.activeTabId,
  }));
}

const TAB_KINDS: readonly PaneTabKind[] = ['pdf', 'docx', 'markdown', 'image', 'view', 'web'];

function readSavedTab(value: unknown): TabInput | null {
  if (typeof value !== 'object' || value === null) return null;
  const saved = value as Record<string, unknown>;
  const kind = TAB_KINDS.find((candidate) => candidate === saved.kind);
  if (!kind || typeof saved.title !== 'string' || !saved.title.trim()) return null;
  const tab: TabInput = { kind, title: saved.title };
  if (typeof saved.path === 'string' && saved.path) tab.path = saved.path;
  if (typeof saved.url === 'string' && saved.url) tab.url = saved.url;
  if (isValidPage(saved.page)) tab.page = saved.page;
  return tab;
}

/**
 * Builds the state from saved panes. It accepts anything: a part that it cannot read is left out,
 * panes past the second are left out, and a pane with no readable tab does not come back.
 * With `existingPaths`, a tab whose file is gone is left out too. It never throws.
 */
export function restoreArrangement(
  saved: unknown,
  options: { existingPaths?: readonly string[] } = {}
): PanesState {
  if (!Array.isArray(saved)) return initialPanesState;
  const existing = options.existingPaths ? new Set(options.existingPaths) : null;
  let seq = 0;
  const panes: OpenPane[] = [];

  for (const savedPane of saved) {
    if (panes.length === MAX_DOCUMENT_PANES) break;
    if (typeof savedPane !== 'object' || savedPane === null) continue;
    const { tabs: savedTabs, activeTabId: savedActiveId } = savedPane as Record<string, unknown>;
    if (!Array.isArray(savedTabs)) continue;

    const tabs: PaneTab[] = [];
    let activeTabId: string | null = null;
    for (const savedTab of savedTabs) {
      const input = readSavedTab(savedTab);
      if (!input) continue;
      if (existing && input.path !== undefined && !existing.has(input.path)) continue;
      seq += 1;
      const tab = cleanTab(input, `t${seq}`);
      tabs.push(tab);
      if ((savedTab as Record<string, unknown>).id === savedActiveId) activeTabId = tab.id;
    }
    if (tabs.length === 0) continue;
    seq += 1;
    panes.push({ id: `p${seq}`, tabs, activeTabId: activeTabId ?? tabs[0].id });
  }

  return { ...initialPanesState, panes, seq };
}

/** Each broken invariant as one line of text. An empty list means the state is sound. */
export function paneInvariantViolations(state: PanesState): string[] {
  const violations: string[] = [];
  if (state.panes.length > MAX_DOCUMENT_PANES) {
    violations.push(`${state.panes.length} panes, the limit is ${MAX_DOCUMENT_PANES}`);
  }
  const seenIds = new Set<string>();
  state.panes.forEach((pane, paneIndex) => {
    if (seenIds.has(pane.id)) violations.push(`pane id ${pane.id} is used twice`);
    seenIds.add(pane.id);
    if (pane.tabs.length === 0) violations.push(`pane ${paneIndex} is empty`);
    const inFront = pane.tabs.filter((tab) => tab.id === pane.activeTabId).length;
    if (inFront !== 1) {
      violations.push(
        `pane ${paneIndex} has ${inFront} tabs in front (activeTabId ${pane.activeTabId})`
      );
    }
    for (const tab of pane.tabs) {
      if (seenIds.has(tab.id)) violations.push(`tab id ${tab.id} is used twice`);
      seenIds.add(tab.id);
    }
  });
  const activeIsValid =
    state.panes.length === 0
      ? state.activePaneIndex === 0
      : Number.isInteger(state.activePaneIndex) &&
        state.activePaneIndex >= 0 &&
        state.activePaneIndex < state.panes.length;
  if (!activeIsValid) violations.push(`activePaneIndex ${state.activePaneIndex} points to no pane`);
  if (!(state.split >= MIN_SPLIT && state.split <= MAX_SPLIT)) {
    violations.push(`split ${state.split} is out of range`);
  }
  if (state.jump && !seenIds.has(state.jump.tabId)) {
    violations.push(`the jump points to the closed tab ${state.jump.tabId}`);
  }
  return violations;
}
