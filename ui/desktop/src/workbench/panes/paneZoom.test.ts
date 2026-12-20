import { describe, expect, it } from 'vitest';
import {
  type PaneAction,
  type PanesState,
  paneActions,
  paneInvariantViolations,
} from './paneReducer';
import {
  type WorkbenchPanesState,
  type ZoomAction,
  type ZoomTarget,
  canZoom,
  initialWorkbenchPanesState,
  isZoomShortcut,
  shownZoom,
  workbenchPanesReducer,
  zoomActions,
  zoomTargetOfElement,
} from './paneZoom';

function run(
  actions: Array<PaneAction | ZoomAction>,
  from: WorkbenchPanesState = initialWorkbenchPanesState
): WorkbenchPanesState {
  return actions.reduce(workbenchPanesReducer, from);
}

const A = { kind: 'pdf' as const, title: 'A.pdf', path: 'A.pdf' };
const B = { kind: 'pdf' as const, title: 'B.pdf', path: 'B.pdf' };
const C = { kind: 'pdf' as const, title: 'C.pdf', path: 'C.pdf' };

/** Pane 0 shows A (and has the focus), pane 1 shows B. */
const TWO_PANES = run([paneActions.openTab(A), paneActions.openBeside(B)]);
const [LEFT, RIGHT] = TWO_PANES.panes.panes;
const leftZoom: ZoomTarget = { kind: 'document', paneId: LEFT.id };
const rightZoom: ZoomTarget = { kind: 'document', paneId: RIGHT.id };

function key(over: Partial<Parameters<typeof isZoomShortcut>[0]>) {
  return { key: 'Enter', metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...over };
}

describe('the zoom of the workbench', () => {
  it('starts with no zoom, and a toggle zooms and then goes back', () => {
    expect(TWO_PANES.zoom).toBeNull();
    const zoomed = run([zoomActions.toggle('agent')], TWO_PANES);
    expect(zoomed.zoom).toBe('agent');
    expect(zoomed.panes).toBe(TWO_PANES.panes);
    expect(run([zoomActions.toggle('agent')], zoomed)).toEqual(TWO_PANES);
  });

  it('a toggle on a zoomed workbench always goes back, also for a different surface', () => {
    const zoomed = run([zoomActions.toggle('agent')], TWO_PANES);
    expect(run([zoomActions.toggle(leftZoom)], zoomed).zoom).toBeNull();
  });

  it('gives the focus to the document pane that it zooms', () => {
    expect(TWO_PANES.panes.activePaneIndex).toBe(0);
    const zoomed = run([zoomActions.toggle(rightZoom)], TWO_PANES);
    expect(zoomed.zoom).toEqual(rightZoom);
    expect(zoomed.panes.activePaneIndex).toBe(1);
  });

  it('does not zoom a pane that is not open', () => {
    const state = run([zoomActions.toggle({ kind: 'document', paneId: 'p99' })], TWO_PANES);
    expect(state).toBe(TWO_PANES);
  });

  it('keeps the same state object when an action changes nothing', () => {
    const zoomed = run([zoomActions.toggle(leftZoom)], TWO_PANES);
    expect(run([paneActions.setActivePane(0)], zoomed)).toBe(zoomed);
    expect(run([zoomActions.clear()], TWO_PANES)).toBe(TWO_PANES);
  });

  describe('a zoomed document pane', () => {
    const zoomed = run([zoomActions.toggle(leftZoom)], TWO_PANES);

    it('stays through work in that pane', () => {
      const state = run(
        [
          paneActions.openTab(C),
          paneActions.updateTab(LEFT.tabs[0].id, { page: 4 }),
          paneActions.jumpToPage(LEFT.tabs[0].id, 2),
          paneActions.setSplit(0.3),
          paneActions.setSinglePaneView(true),
        ],
        zoomed
      );
      expect(state.zoom).toEqual(leftZoom);
      expect(state.panes.panes[0].tabs).toHaveLength(2);
    });

    it('stays when one of its two tabs closes', () => {
      const state = run([paneActions.openTab(C), paneActions.closeTab(LEFT.tabs[0].id)], zoomed);
      expect(state.zoom).toEqual(leftZoom);
    });

    it('stays when a file of the hidden pane goes away', () => {
      const state = run([paneActions.pruneMissingFiles(['A.pdf'])], zoomed);
      expect(state.panes.panes).toHaveLength(1);
      expect(state.zoom).toEqual(leftZoom);
    });

    it('stays on the same pane when the panes swap', () => {
      const state = run([paneActions.swapPanes()], zoomed);
      expect(state.panes.panes[1].id).toBe(LEFT.id);
      expect(state.zoom).toEqual(leftZoom);
    });

    it('ends when its last tab closes, and does not go to the other pane', () => {
      const state = run([paneActions.closeTab(LEFT.tabs[0].id)], zoomed);
      expect(state.panes.panes.map((pane) => pane.id)).toEqual([RIGHT.id]);
      expect(state.zoom).toBeNull();
      expect(paneInvariantViolations(state.panes)).toEqual([]);
    });

    it('ends when the last document closes', () => {
      const onePane = run([paneActions.openTab(A)]);
      const only = onePane.panes.panes[0];
      const state = run(
        [
          zoomActions.toggle({ kind: 'document', paneId: only.id }),
          paneActions.closeTab(only.tabs[0].id),
        ],
        onePane
      );
      expect(state.panes.panes).toHaveLength(0);
      expect(state.zoom).toBeNull();
    });

    it('ends on "Open beside", also when the other pane shows that document already', () => {
      expect(run([paneActions.openBeside(C)], zoomed).zoom).toBeNull();
      const same = run([paneActions.openBeside(B)], zoomed);
      expect(same.panes.panes[1].activeTabId).toBe(RIGHT.activeTabId);
      expect(same.zoom).toBeNull();
    });

    it.each<[string, PaneAction]>([
      ['a document that is open in the other pane opens', paneActions.openTab(B)],
      ['a tab of the other pane comes in front', paneActions.setActiveTab(RIGHT.tabs[0].id)],
      ['the other pane gets the focus', paneActions.setActivePane(1)],
      [
        'a place link goes to a page of the other pane',
        paneActions.jumpToPage(RIGHT.tabs[0].id, 3),
      ],
      ['its tab moves to the other pane', paneActions.moveTabToOtherPane(LEFT.tabs[0].id)],
    ])('ends when %s', (_name, action) => {
      expect(run([action], zoomed).zoom).toBeNull();
    });

    it('ends when the job changes', () => {
      expect(run([paneActions.restore([])], zoomed).zoom).toBeNull();
    });
  });

  describe('a zoomed Agent panel', () => {
    const zoomed = run([zoomActions.toggle('agent')], TWO_PANES);

    it.each<[string, PaneAction]>([
      ['a document opens', paneActions.openTab(C)],
      ['a document opens beside', paneActions.openBeside(C)],
      ['a tab comes in front', paneActions.setActiveTab(RIGHT.tabs[0].id)],
      ['a document goes to a page', paneActions.jumpToPage(LEFT.tabs[0].id, 3)],
      ['the job changes', paneActions.restore([])],
    ])('ends when %s', (_name, action) => {
      expect(run([action], zoomed).zoom).toBeNull();
    });

    it.each<[string, PaneAction]>([
      ['a web page gets a new title', paneActions.updateTab(LEFT.tabs[0].id, { title: 'New' })],
      ['a file goes away', paneActions.pruneMissingFiles([])],
      ['a tab closes', paneActions.closeTab(LEFT.tabs[0].id)],
      ['the window gets narrow', paneActions.setSinglePaneView(true)],
    ])('stays when %s', (_name, action) => {
      expect(run([action], zoomed).zoom).toBe('agent');
    });
  });
});

describe('canZoom and shownZoom', () => {
  const panes: PanesState = TWO_PANES.panes;
  const onePane = run([paneActions.openTab(A)]).panes;
  const onlyZoom: ZoomTarget = { kind: 'document', paneId: onePane.panes[0].id };

  it('zooms the Agent panel only when the documents are beside it', () => {
    expect(canZoom('agent', { agentShown: true, documentsShown: true, panes })).toBe(true);
    expect(canZoom('agent', { agentShown: true, documentsShown: false, panes })).toBe(false);
    expect(canZoom('agent', { agentShown: false, documentsShown: true, panes })).toBe(false);
  });

  it('zooms a document pane when the agent or a second pane is beside it', () => {
    expect(canZoom(leftZoom, { agentShown: false, documentsShown: true, panes })).toBe(true);
    expect(canZoom(onlyZoom, { agentShown: true, documentsShown: true, panes: onePane })).toBe(
      true
    );
    expect(canZoom(onlyZoom, { agentShown: false, documentsShown: true, panes: onePane })).toBe(
      false
    );
    expect(canZoom(leftZoom, { agentShown: true, documentsShown: false, panes })).toBe(false);
  });

  it('does not zoom one of two panes when a narrow window shows one pane already', () => {
    const narrow = { ...panes, singlePaneView: true };
    expect(canZoom(leftZoom, { agentShown: false, documentsShown: true, panes: narrow })).toBe(
      false
    );
    expect(canZoom(leftZoom, { agentShown: true, documentsShown: true, panes: narrow })).toBe(true);
  });

  it('does not zoom a pane that is gone', () => {
    const gone: ZoomTarget = { kind: 'document', paneId: 'p99' };
    expect(canZoom(gone, { agentShown: true, documentsShown: true, panes })).toBe(false);
  });

  it('shows no zoom when the layout cannot show it', () => {
    expect(shownZoom('agent', { agentShown: true, documentsShown: true, panes })).toBe('agent');
    expect(shownZoom('agent', { agentShown: false, documentsShown: true, panes })).toBeNull();
    expect(shownZoom(null, { agentShown: true, documentsShown: true, panes })).toBeNull();
  });
});

describe('isZoomShortcut', () => {
  it('is ⌘ ⇧ Enter, or Ctrl Shift Enter', () => {
    expect(isZoomShortcut(key({ metaKey: true, shiftKey: true }))).toBe(true);
    expect(isZoomShortcut(key({ ctrlKey: true, shiftKey: true }))).toBe(true);
  });

  it('is not Enter, ⌘ Enter or Shift Enter: the chat keeps them', () => {
    expect(isZoomShortcut(key({}))).toBe(false);
    expect(isZoomShortcut(key({ metaKey: true }))).toBe(false);
    expect(isZoomShortcut(key({ ctrlKey: true }))).toBe(false);
    expect(isZoomShortcut(key({ shiftKey: true }))).toBe(false);
  });

  it('is not a different key, and not with Alt', () => {
    expect(isZoomShortcut(key({ key: 'Escape', metaKey: true, shiftKey: true }))).toBe(false);
    expect(isZoomShortcut(key({ key: 'a', metaKey: true, shiftKey: true }))).toBe(false);
    expect(isZoomShortcut(key({ metaKey: true, shiftKey: true, altKey: true }))).toBe(false);
  });
});

describe('zoomTargetOfElement', () => {
  it('finds the surface that holds the element', () => {
    document.body.innerHTML = `
      <section data-zoom-surface="agent"><textarea id="composer"></textarea></section>
      <section data-zoom-surface="document" data-pane-id="p2"><button id="tab"></button></section>
      <header><button id="top"></button></header>`;
    expect(zoomTargetOfElement(document.getElementById('composer'))).toBe('agent');
    expect(zoomTargetOfElement(document.getElementById('tab'))).toEqual({
      kind: 'document',
      paneId: 'p2',
    });
    expect(zoomTargetOfElement(document.getElementById('top'))).toBeNull();
    expect(zoomTargetOfElement(null)).toBeNull();
    document.body.innerHTML = '';
  });
});
