import { describe, expect, it } from 'vitest';
import { ArrangementSchema, DEFAULT_ARRANGEMENT } from '@patbeam/craft';
import {
  MAX_DOCUMENT_PANES,
  type PaneAction,
  type PanesState,
  type TabInput,
  initialPanesState,
  paneActions,
  paneInvariantViolations,
  paneReducer,
  restoreArrangement,
  serializeArrangement,
} from './paneReducer';

type Reducer = (state: PanesState, action: PaneAction) => PanesState;

const FILES: TabInput[] = [
  { kind: 'pdf', title: 'Communication Art. 94(3)', path: 'office/communication.pdf' },
  { kind: 'pdf', title: 'D1 WO 2016-041573 A1', path: 'prior-art/D1.pdf' },
  { kind: 'pdf', title: 'D2 US 9,876,543 B2', path: 'prior-art/D2.pdf' },
  { kind: 'docx', title: 'Claims', path: 'drafts/claims.docx' },
  { kind: 'markdown', title: 'Notes', path: 'notes.md' },
  { kind: 'image', title: 'Fig. 3 crop', path: 'outputs/fig3.png' },
  { kind: 'view', title: 'Claim 1 against D1', url: 'ui://apps/claim-chart' },
  { kind: 'web', title: 'PatLeap', url: 'https://app.patleap.example/matters' },
];
const ALL_PATHS = FILES.flatMap((file) => (file.path ? [file.path] : []));

function seededRandom(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function randomAction(state: PanesState, random: () => number): PaneAction {
  const pick = <T>(items: readonly T[]): T => items[Math.floor(random() * items.length)];
  const openTabIds = state.panes.flatMap((pane) => pane.tabs.map((tab) => tab.id));
  // A stale id now and then: the UI can send an action for a tab that just closed.
  const someTabId = () => (openTabIds.length > 0 && random() < 0.9 ? pick(openTabIds) : 't-gone');
  const file = () => {
    const tab = pick(FILES);
    return random() < 0.3 ? { ...tab, page: 1 + Math.floor(random() * 300) } : tab;
  };

  const roll = random();
  if (roll < 0.2) return paneActions.openTab(file(), { allowDuplicate: random() < 0.15 });
  if (roll < 0.38) return paneActions.openBeside(file(), { allowDuplicate: random() < 0.3 });
  if (roll < 0.58) return paneActions.closeTab(someTabId());
  if (roll < 0.7) return paneActions.moveTabToOtherPane(someTabId());
  if (roll < 0.76) return paneActions.swapPanes();
  if (roll < 0.84) {
    return paneActions.pruneMissingFiles(ALL_PATHS.filter(() => random() < 0.7));
  }
  if (roll < 0.9) return paneActions.setActiveTab(someTabId());
  if (roll < 0.94) return paneActions.setActivePane(Math.floor(random() * 4) - 1);
  if (roll < 0.97) return paneActions.jumpToPage(someTabId(), 1 + Math.floor(random() * 300));
  return paneActions.setSinglePaneView(random() < 0.5);
}

interface RunResult {
  violations: string[];
  finalStates: PanesState[];
}

function runGeneratedSequences(reducer: Reducer, sequences: number, steps: number): RunResult {
  const violations: string[] = [];
  const finalStates: PanesState[] = [];
  for (let seed = 1; seed <= sequences; seed += 1) {
    const random = seededRandom(seed);
    let state = initialPanesState;
    for (let step = 0; step < steps; step += 1) {
      const action = randomAction(state, random);
      state = reducer(state, action);
      for (const violation of paneInvariantViolations(state)) {
        violations.push(`seed ${seed}, step ${step}, after ${action.type}: ${violation}`);
      }
    }
    finalStates.push(state);
  }
  return { violations, finalStates };
}

const SEQUENCES = 300;
const STEPS = 80;

describe('document panes', () => {
  it('keeps every invariant over generated sequences of open, open beside, move, swap, close and prune', () => {
    const { violations, finalStates } = runGeneratedSequences(paneReducer, SEQUENCES, STEPS);
    expect(violations.slice(0, 5)).toEqual([]);

    // The generator must reach the interesting states, else the test above proves nothing.
    const paneCounts = new Set(finalStates.map((state) => state.panes.length));
    expect([...paneCounts].sort()).toEqual([0, 1, 2]);
  });

  it('calibration: a reducer that keeps an empty pane after its last tab closes is rejected', () => {
    const keepsEmptyPane: Reducer = (state, action) => {
      if (action.type !== 'closeTab') return paneReducer(state, action);
      return {
        ...state,
        panes: state.panes.map((pane) => ({
          ...pane,
          tabs: pane.tabs.filter((tab) => tab.id !== action.tabId),
        })),
      };
    };
    const { violations } = runGeneratedSequences(keepsEmptyPane, SEQUENCES, STEPS);
    expect(violations.some((line) => /pane \d is empty/.test(line))).toBe(true);
  });

  it('calibration: a reducer that makes a third pane is rejected', () => {
    const makesThirdPane: Reducer = (state, action) => {
      if (action.type !== 'openBeside') return paneReducer(state, action);
      const opened = paneReducer(initialPanesState, paneActions.openTab(action.tab));
      const pane = {
        ...opened.panes[0],
        id: `extra-${state.seq}`,
        tabs: [{ ...opened.panes[0].tabs[0], id: `extra-tab-${state.seq}` }],
        activeTabId: `extra-tab-${state.seq}`,
      };
      return { ...state, panes: [...state.panes, pane], seq: state.seq + 1 };
    };
    const { violations } = runGeneratedSequences(makesThirdPane, SEQUENCES, STEPS);
    expect(violations.some((line) => line.includes(`the limit is ${MAX_DOCUMENT_PANES}`))).toBe(
      true
    );
  });

  it('open beside never makes a third pane and uses the other pane', () => {
    let state = initialPanesState;
    state = paneReducer(state, paneActions.openTab(FILES[0]));
    state = paneReducer(state, paneActions.openBeside(FILES[1]));
    state = paneReducer(state, paneActions.openBeside(FILES[2]));
    state = paneReducer(state, paneActions.openBeside(FILES[3]));

    expect(state.panes).toHaveLength(2);
    expect(state.activePaneIndex).toBe(0);
    expect(state.panes[0].tabs.map((tab) => tab.path)).toEqual([FILES[0].path]);
    expect(state.panes[1].tabs.map((tab) => tab.path)).toEqual([
      FILES[1].path,
      FILES[2].path,
      FILES[3].path,
    ]);
  });

  it('opens the same file once, and twice only when asked ("Figures")', () => {
    const d1 = FILES[1];
    let state = paneReducer(initialPanesState, paneActions.openTab(d1));
    state = paneReducer(state, paneActions.openTab(d1));
    expect(state.panes[0].tabs).toHaveLength(1);

    // "Figures": the same PDF beside itself, at its first drawing page.
    state = paneReducer(state, paneActions.openBeside({ ...d1, title: 'D1 figures', page: 31 }));
    expect(state.panes).toHaveLength(2);
    expect(state.panes[1].tabs[0]).toMatchObject({ path: d1.path, page: 31 });

    // A second press goes to the tab that is already beside, and sends it to the page.
    state = paneReducer(state, paneActions.openBeside({ ...d1, title: 'D1 figures', page: 33 }));
    expect(state.panes[1].tabs).toHaveLength(1);
    expect(state.jump).toMatchObject({ tabId: state.panes[1].tabs[0].id, page: 33 });

    state = paneReducer(state, paneActions.openTab(d1, { allowDuplicate: true }));
    expect(state.panes[0].tabs).toHaveLength(2);
  });

  it('prune drops the tabs of deleted files, keeps the others, and keeps a tab in front', () => {
    let state = initialPanesState;
    state = paneReducer(state, paneActions.openTab(FILES[0]));
    state = paneReducer(state, paneActions.openTab(FILES[3]));
    state = paneReducer(state, paneActions.openBeside(FILES[1]));
    state = paneReducer(state, paneActions.openBeside(FILES[6]));
    const claimsTabId = state.panes[0].tabs[1].id;

    // D1 and the communication are deleted on disk. The view has no file and stays.
    const pruned = paneReducer(state, paneActions.pruneMissingFiles(['drafts/claims.docx']));

    expect(paneInvariantViolations(pruned)).toEqual([]);
    expect(pruned.panes.map((pane) => pane.tabs.map((tab) => tab.title))).toEqual([
      ['Claims'],
      ['Claim 1 against D1'],
    ]);
    expect(pruned.panes[0].activeTabId).toBe(claimsTabId);

    const allGone = paneReducer(pruned, paneActions.pruneMissingFiles([]));
    expect(allGone.panes.map((pane) => pane.tabs.map((tab) => tab.title))).toEqual([
      ['Claim 1 against D1'],
    ]);
    expect(allGone.activePaneIndex).toBe(0);
  });

  it('a saved arrangement comes back the same, and the person store accepts it', () => {
    const { finalStates } = runGeneratedSequences(paneReducer, SEQUENCES, STEPS);
    for (const state of finalStates) {
      const saved = serializeArrangement(state);

      // What the shell writes through personStore must pass the strict schema of @patbeam/craft.
      const parsed = ArrangementSchema.safeParse({ ...DEFAULT_ARRANGEMENT, panes: saved });
      expect(parsed.error?.issues ?? []).toEqual([]);

      const restored = restoreArrangement(JSON.parse(JSON.stringify(saved)));
      expect(paneInvariantViolations(restored)).toEqual([]);
      const shape = (s: PanesState) =>
        s.panes.map((pane) => ({
          tabs: pane.tabs.map(({ id: _id, ...tab }) => tab),
          inFront: pane.tabs.findIndex((tab) => tab.id === pane.activeTabId),
        }));
      expect(shape(restored)).toEqual(shape(state));
    }
  });

  it('restore reads damaged or foreign data without an error, and drops what is missing', () => {
    const damaged: unknown[] = [
      undefined,
      null,
      'panes',
      42,
      {},
      [null, 7, { tabs: 'no' }, { tabs: [] }],
      [
        {
          id: 'p',
          tabs: [
            { kind: 'spreadsheet', title: 'x' },
            { kind: 'pdf', title: '   ' },
          ],
        },
      ],
      [
        {
          id: 'a',
          tabs: [{ id: 'same', kind: 'pdf', title: 'A', path: 'a.pdf' }],
          activeTabId: 'nope',
        },
        { id: 'a', tabs: [{ id: 'same', kind: 'pdf', title: 'B', path: 'b.pdf', page: -3 }] },
        { id: 'c', tabs: [{ id: 'third', kind: 'pdf', title: 'C', path: 'c.pdf' }] },
      ],
    ];
    for (const saved of damaged) {
      const restored = restoreArrangement(saved);
      expect(paneInvariantViolations(restored)).toEqual([]);
    }

    const three = restoreArrangement(damaged[7]);
    expect(three.panes.map((pane) => pane.tabs[0].title)).toEqual(['A', 'B']);
    expect(three.panes[1].tabs[0].page).toBeUndefined();

    const afterDelete = restoreArrangement(damaged[7], { existingPaths: ['b.pdf'] });
    expect(afterDelete.panes.map((pane) => pane.tabs[0].title)).toEqual(['B']);
  });

  it('updateTab persists web tab url and title changes cleanly across serialize/restore', () => {
    let state = paneReducer(initialPanesState, paneActions.openTab(FILES[7]));
    const webTabId = state.panes[0].tabs[0].id;

    state = paneReducer(
      state,
      paneActions.updateTab(webTabId, {
        url: 'https://app.patleap.example/matters/HAL-012-EP',
        title: 'HAL-012-EP — PatLeap',
      })
    );

    expect(state.panes[0].tabs[0]).toMatchObject({
      kind: 'web',
      url: 'https://app.patleap.example/matters/HAL-012-EP',
      title: 'HAL-012-EP — PatLeap',
    });

    // Empty/whitespace URL patch leaves existing URL intact without mutating state.
    const unchanged = paneReducer(state, paneActions.updateTab(webTabId, { url: '   ' }));
    expect(unchanged).toBe(state);

    const saved = serializeArrangement(state);
    expect(
      ArrangementSchema.safeParse({ ...DEFAULT_ARRANGEMENT, panes: saved }).error?.issues ?? []
    ).toEqual([]);
    const restored = restoreArrangement(JSON.parse(JSON.stringify(saved)));
    expect(restored.panes[0].tabs[0]).toMatchObject({
      kind: 'web',
      url: 'https://app.patleap.example/matters/HAL-012-EP',
      title: 'HAL-012-EP — PatLeap',
    });
  });
});
