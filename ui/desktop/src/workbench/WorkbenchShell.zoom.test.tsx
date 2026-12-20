import { type ReactNode, useCallback, useEffect, useMemo, useState } from 'react';
import { MemoryRouter } from 'react-router';
import { act, createEvent, fireEvent, render, screen, within } from '@testing-library/react';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Arrangement, Job, Matter, PersonJobState } from '@patbeam/craft';
import type { LiveVoiceController } from '../liveVoice/useLiveVoice';
import { WorkbenchShell } from './WorkbenchShell';

/**
 * The real shell, the real Agent panel and the real panes. Only the leaves are probes: the chat,
 * the PDF pane and the view. Each probe counts how many times it mounts, so a zoom that mounts a
 * surface again (and so loads a PDF again, or cuts a stream) fails here.
 */
const shared = vi.hoisted(() => ({
  lifecycle: new Map<string, { mounts: number; unmounts: number }>(),
  arrangement: null as unknown,
  latestArrangement: null as unknown,
  composerKeyDown: null as unknown as (event: { key: string }) => void,
}));

function useLifecycle(name: string) {
  useEffect(() => {
    const entry = shared.lifecycle.get(name) ?? { mounts: 0, unmounts: 0 };
    shared.lifecycle.set(name, entry);
    entry.mounts += 1;
    return () => {
      entry.unmounts += 1;
    };
  }, [name]);
}

const MATTER = { id: 'm1', name: 'Sensor matter', createdAt: '2026-01-05T09:00:00.000Z' } as Matter;
const JOB = {
  id: 'j1',
  title: 'Reply to the office action',
  state: 'open',
  documents: [],
  createdAt: '2026-01-05T09:00:00.000Z',
} as unknown as Job;
const JOB_STATE: PersonJobState = { chats: ['chat-1'], activeChatId: 'chat-1' };
const MATTER_FILES = [
  { path: 'D1.pdf', name: 'D1.pdf', kind: 'pdf' as const, sizeBytes: 1000, mtimeMs: 1 },
  { path: 'D2.pdf', name: 'D2.pdf', kind: 'pdf' as const, sizeBytes: 1000, mtimeMs: 1 },
];
const FILE_REVISIONS = { 'D1.pdf': 1, 'D2.pdf': 1 };
const NO_ENTRIES: never[] = [];
const NO_JOB_STATES = {};
const resolved = async () => undefined;
const resolvedNull = async () => null;

vi.mock('./state/useWorkbenchMatter', () => ({
  useWorkbenchMatter: () => {
    const [arrangement, setArrangement] = useState(shared.arrangement as Arrangement);
    shared.latestArrangement = arrangement;
    const updateArrangement = useCallback(
      (updater: Arrangement | ((prev: Arrangement) => Arrangement)) =>
        setArrangement((prev) => (typeof updater === 'function' ? updater(prev) : updater)),
      []
    );
    return useMemo(
      () => ({
        isLoading: false,
        folderPath: '/matters/sensor',
        matter: MATTER,
        jobs: [JOB],
        activeJobId: JOB.id,
        activeJob: JOB,
        jobStates: NO_JOB_STATES,
        activeJobState: JOB_STATE,
        arrangement,
        matterFiles: MATTER_FILES,
        fileRevisions: FILE_REVISIONS,
        fileBaseUrl: null,
        filesLoaded: true,
        recentMatters: NO_ENTRIES,
        discoveredFolders: NO_ENTRIES,
        pendingFolder: null,
        error: null,
        chooseFolderAndOpen: resolved,
        openFolderPath: resolved,
        confirmInitMatter: resolved,
        cancelInitMatter: () => undefined,
        selectJob: resolved,
        createJob: resolvedNull,
        renameJob: resolvedNull,
        updateJobState: resolvedNull,
        addJobDocument: resolvedNull,
        removeJobDocument: resolvedNull,
        recordJobChat: resolved,
        selectJobChat: resolved,
        updateArrangement,
        refreshRecent: resolved,
      }),
      [arrangement, updateArrangement]
    );
  },
}));

vi.mock('./state/useMatterAnnotations', () => {
  const state = {
    annotations: [],
    sha256ByPath: {},
    ensureFileSha256: async () => null,
    createAnnotation: async () => null,
    replyAnnotation: async () => null,
    resolveAnnotation: async () => null,
    reopenAnnotation: async () => null,
  };
  return { useMatterAnnotations: () => state };
});

vi.mock('./agent/AgentChatSession', () => ({
  AgentChatSession: function ChatProbe(props: {
    sessionId: string;
    onOpenDocument?: (path: string, options?: { beside?: boolean }) => void;
  }) {
    useLifecycle(`chat ${props.sessionId}`);
    return (
      <div data-testid={`chat ${props.sessionId}`}>
        <textarea aria-label="Composer" onKeyDown={(event) => shared.composerKeyDown(event)} />
        <button type="button" onClick={() => props.onOpenDocument?.('D2.pdf')}>
          Open D2 from the chat
        </button>
      </div>
    );
  },
}));

vi.mock('./pdf/PdfPane', () => ({
  PdfPane: function PdfProbe(props: { title: string; hidden?: boolean }) {
    useLifecycle(`pdf ${props.title}`);
    return <div data-testid={`pdf ${props.title}`} data-hidden={String(props.hidden ?? false)} />;
  },
}));

vi.mock('./views/ViewTab', () => ({
  ViewTab: function ViewProbe(props: {
    title: string;
    onAskAgent: (prompt: string) => void;
    onOpenPassage: (target: { doc: string; page?: number }) => void;
  }) {
    useLifecycle(`view ${props.title}`);
    return (
      <div data-testid={`view ${props.title}`}>
        <button type="button" onClick={() => props.onAskAgent('Is claim 1 new?')}>
          Ask agent from {props.title}
        </button>
        <button type="button" onClick={() => props.onOpenPassage({ doc: 'D1.pdf', page: 2 })}>
          Source chip in {props.title}
        </button>
      </div>
    );
  },
}));

// The rail needs the theme of the app. It has no part in the zoom.
vi.mock('./rail/WorkbenchRail', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./rail/WorkbenchRail')>()),
  WorkbenchRail: () => null,
}));

vi.mock('../components/ChatInput', () => ({ default: () => <textarea aria-label="New chat" /> }));
vi.mock('../components/ChatInputCard', () => ({
  ChatInputCard: ({ children }: { children: ReactNode }) => <div>{children}</div>,
}));
vi.mock('../components/LoadingGoose', () => ({ default: () => null }));
vi.mock('../components/ConfigContext', () => ({ useConfig: () => ({ extensionsList: [] }) }));
vi.mock('../hooks/useNavigation', () => ({ useNavigation: () => () => undefined }));
vi.mock('../sessions', () => ({ createSession: vi.fn() }));
vi.mock('../acp/sessions', () => ({
  acpListRecentSessions: async () => [],
  acpGetSessionListItem: async () => ({}),
}));
vi.mock('../acp/mcp-apps', () => ({ listMcpApps: async () => [] }));
vi.mock('../acp/permissions', () => ({ listTools: async () => [] }));

const CHART = { id: 't1', kind: 'view' as const, title: 'Claim chart', url: 'ui://apps/chart' };
const D1 = { id: 't2', kind: 'pdf' as const, title: 'D1.pdf', path: 'D1.pdf' };

/** The agent beside two panes: the claim chart on the left, D1 on the right. */
const BOTH_WITH_TWO_PANES: Arrangement = {
  layout: 'both',
  agentSide: 'left',
  agentHidden: false,
  panes: [
    { id: 'p1', tabs: [CHART], activeTabId: CHART.id },
    { id: 'p2', tabs: [D1], activeTabId: D1.id },
  ],
};

const ACTIVE_SESSIONS = [{ sessionId: 'chat-1' }];
const LIVE_VOICE = {} as LiveVoiceController;

async function renderShell(
  arrangement: Arrangement = BOTH_WITH_TWO_PANES,
  controlSection: 'settings' | null = null
) {
  shared.arrangement = arrangement;
  const view = render(
    <MemoryRouter>
      <WorkbenchShell
        activeSessions={ACTIVE_SESSIONS}
        liveVoice={LIVE_VOICE}
        controlSection={controlSection}
      />
    </MemoryRouter>
  );
  // The saved panes come back in an effect, and the titles of the chats load.
  await act(async () => {});
  return view;
}

const latestArrangement = () => shared.latestArrangement as Arrangement;
const agent = () => screen.getByTestId('chat chat-1').closest('section[aria-label="Agent"]')!;
const documents = () => screen.getByTestId('workbench-documents');
const pane = (number: 1 | 2) =>
  screen.getByRole('region', { name: `Pane ${number}`, hidden: true });
const composer = () => screen.getByLabelText('Composer');
const agentResizeHandle = () =>
  screen.getByRole('separator', { name: 'Width of the Agent panel', hidden: true });
const paneDivider = () =>
  screen.getByRole('separator', { name: 'Width of the two panes', hidden: true }).parentElement!;
const agentZoomButton = (name: 'Zoom pane' | 'Restore layout') =>
  within(agent() as HTMLElement).getByRole('button', { name });
const paneZoomButton = (number: 1 | 2, name: 'Zoom pane' | 'Restore layout') =>
  within(pane(number)).getByRole('button', { name });
const zoomKey = { key: 'Enter', metaKey: true, shiftKey: true };

function expectSplitLayout() {
  expect(agent()).not.toHaveClass('hidden');
  expect(agentResizeHandle()).toHaveClass('hidden', 'md:block');
  expect(documents()).toHaveClass('hidden', 'md:flex');
  expect(pane(1)).not.toHaveClass('hidden');
  expect(pane(2)).not.toHaveClass('hidden');
  expect(paneDivider()).not.toHaveClass('hidden');
  expect(screen.getByTestId('pdf D1.pdf')).toHaveAttribute('data-hidden', 'false');
}

function expectNothingMountedAgain() {
  expect(Object.fromEntries(shared.lifecycle)).toEqual({
    'chat chat-1': { mounts: 1, unmounts: 0 },
    'view Claim chart': { mounts: 1, unmounts: 0 },
    'pdf D1.pdf': { mounts: 1, unmounts: 0 },
  });
}

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  shared.lifecycle.clear();
  shared.composerKeyDown = vi.fn();
});

describe('the zoom in the workbench shell', () => {
  it('starts in the saved split, with a zoom button on each surface', async () => {
    await renderShell();
    expectSplitLayout();
    expect(agentZoomButton('Zoom pane')).toHaveAttribute('aria-pressed', 'false');
    expect(paneZoomButton(1, 'Zoom pane')).toHaveAttribute('aria-pressed', 'false');
    expect(paneZoomButton(2, 'Zoom pane')).toHaveAttribute('aria-pressed', 'false');
    expectNothingMountedAgain();
  });

  it('zooms the Agent panel and goes back, and mounts nothing again', async () => {
    await renderShell();
    const nodes = { agent: agent(), documents: documents(), pdf: screen.getByTestId('pdf D1.pdf') };

    fireEvent.click(agentZoomButton('Zoom pane'));

    expect(agent()).not.toHaveClass('hidden');
    expect(agent()).toHaveClass('flex-1');
    expect(agent().className).not.toContain('workbench-agent-width');
    expect(agentResizeHandle()).toHaveClass('hidden');
    expect(agentResizeHandle()).not.toHaveClass('md:block');
    expect(documents()).toHaveClass('hidden');
    expect(documents()).not.toHaveClass('md:flex');
    // The PDF is paused: it releases its canvases and keeps its file and its place.
    expect(screen.getByTestId('pdf D1.pdf')).toHaveAttribute('data-hidden', 'true');
    expect(agentZoomButton('Restore layout')).toHaveAttribute('aria-pressed', 'true');
    expect(agentZoomButton('Restore layout')).toHaveClass('bg-background-tertiary');

    fireEvent.click(agentZoomButton('Restore layout'));

    expectSplitLayout();
    expect(agent().className).toContain('workbench-agent-width');
    expectNothingMountedAgain();
    expect(agent()).toBe(nodes.agent);
    expect(documents()).toBe(nodes.documents);
    expect(screen.getByTestId('pdf D1.pdf')).toBe(nodes.pdf);
    // The zoom is not part of the saved arrangement.
    expect(latestArrangement()).toMatchObject({ layout: 'both', agentHidden: false });
    expect(Object.keys(latestArrangement()).sort()).toEqual(
      ['agentHidden', 'agentSide', 'layout', 'panes', 'split'].sort()
    );
  });

  it('zooms a document pane over the agent and the other pane, and goes back', async () => {
    await renderShell();
    const nodes = { agent: agent(), chat: screen.getByTestId('chat chat-1'), pane2: pane(2) };

    fireEvent.click(paneZoomButton(1, 'Zoom pane'));

    expect(agent()).toHaveClass('hidden');
    expect(agentResizeHandle()).toHaveClass('hidden');
    expect(agentResizeHandle()).not.toHaveClass('md:block');
    expect(documents()).toHaveClass('flex');
    expect(documents()).not.toHaveClass('hidden');
    expect(pane(1)).not.toHaveClass('hidden');
    expect(pane(2)).toHaveClass('hidden');
    expect(paneDivider()).toHaveClass('hidden');
    expect(screen.getByTestId('pdf D1.pdf')).toHaveAttribute('data-hidden', 'true');
    expect(paneZoomButton(1, 'Restore layout')).toHaveAttribute('aria-pressed', 'true');

    fireEvent.click(paneZoomButton(1, 'Restore layout'));

    expectSplitLayout();
    expectNothingMountedAgain();
    expect(agent()).toBe(nodes.agent);
    expect(screen.getByTestId('chat chat-1')).toBe(nodes.chat);
    expect(pane(2)).toBe(nodes.pane2);
  });

  it('keeps each surface mounted through a zoom of each surface in turn', async () => {
    await renderShell();
    fireEvent.click(agentZoomButton('Zoom pane'));
    fireEvent.click(agentZoomButton('Restore layout'));
    fireEvent.click(paneZoomButton(1, 'Zoom pane'));
    fireEvent.click(paneZoomButton(1, 'Restore layout'));
    fireEvent.click(paneZoomButton(2, 'Zoom pane'));
    expect(pane(1)).toHaveClass('hidden');
    expect(screen.getByTestId('pdf D1.pdf')).toHaveAttribute('data-hidden', 'false');
    fireEvent.click(paneZoomButton(2, 'Restore layout'));
    expectSplitLayout();
    expectNothingMountedAgain();
  });

  describe('the layout control', () => {
    it('ends an Agent zoom, also when the pressed layout is the layout in use', async () => {
      await renderShell();
      fireEvent.click(agentZoomButton('Zoom pane'));
      expect(documents()).toHaveClass('hidden');

      fireEvent.click(screen.getByTestId('layout-both'));

      expectSplitLayout();
      expect(agentZoomButton('Zoom pane')).toHaveAttribute('aria-pressed', 'false');
      expectNothingMountedAgain();
    });

    it('ends a pane zoom, and the layout is the layout that the person clicked', async () => {
      await renderShell();
      fireEvent.click(paneZoomButton(1, 'Zoom pane'));

      fireEvent.click(screen.getByTestId('layout-documents'));

      expect(latestArrangement()).toMatchObject({ layout: 'documents', agentHidden: true });
      expect(pane(1)).not.toHaveClass('hidden');
      expect(pane(2)).not.toHaveClass('hidden');
      expect(paneDivider()).not.toHaveClass('hidden');
      expect(paneZoomButton(1, 'Zoom pane')).toHaveAttribute('aria-pressed', 'false');

      // The zoom does not come back with the agent.
      fireEvent.click(screen.getByTestId('layout-both'));
      expectSplitLayout();
    });
  });

  describe('a zoomed document pane', () => {
    it('ends when a source chip opens a document in the other pane', async () => {
      await renderShell();
      fireEvent.click(paneZoomButton(1, 'Zoom pane'));
      expect(pane(2)).toHaveClass('hidden');

      fireEvent.click(screen.getByRole('button', { name: 'Source chip in Claim chart' }));

      expectSplitLayout();
      expectNothingMountedAgain();
    });

    it('ends on "Open beside"', async () => {
      await renderShell();
      fireEvent.click(paneZoomButton(1, 'Zoom pane'));

      fireEvent.click(within(pane(1)).getByRole('button', { name: 'Open this document beside' }));

      expect(pane(1)).not.toHaveClass('hidden');
      expect(pane(2)).not.toHaveClass('hidden');
      expect(paneDivider()).not.toHaveClass('hidden');
      expect(agent()).not.toHaveClass('hidden');
    });

    it('ends on "Ask agent", so that the Agent panel shows', async () => {
      await renderShell();
      fireEvent.click(paneZoomButton(1, 'Zoom pane'));
      expect(agent()).toHaveClass('hidden');

      fireEvent.click(screen.getByRole('button', { name: 'Ask agent from Claim chart' }));

      expectSplitLayout();
      expectNothingMountedAgain();
    });

    it('ends when its last tab closes', async () => {
      await renderShell();
      fireEvent.click(paneZoomButton(2, 'Zoom pane'));
      expect(pane(1)).toHaveClass('hidden');

      fireEvent.click(within(pane(2)).getByRole('button', { name: 'Close D1.pdf' }));

      expect(
        screen.queryByRole('region', { name: 'Pane 2', hidden: true })
      ).not.toBeInTheDocument();
      expect(pane(1)).not.toHaveClass('hidden');
      expect(agent()).not.toHaveClass('hidden');
      expect(paneZoomButton(1, 'Zoom pane')).toHaveAttribute('aria-pressed', 'false');
      expect(shared.lifecycle.get('view Claim chart')).toEqual({ mounts: 1, unmounts: 0 });
      expect(shared.lifecycle.get('chat chat-1')).toEqual({ mounts: 1, unmounts: 0 });
    });

    it('shows the agent again on ⌘\\, and does not hide it', async () => {
      await renderShell();
      fireEvent.click(paneZoomButton(1, 'Zoom pane'));

      fireEvent.keyDown(window, { key: '\\', metaKey: true });

      expectSplitLayout();
      expect(latestArrangement()).toMatchObject({ layout: 'both', agentHidden: false });
    });
  });

  describe('a zoomed Agent panel', () => {
    it('ends when a document opens from the chat', async () => {
      await renderShell();
      fireEvent.click(agentZoomButton('Zoom pane'));

      fireEvent.click(screen.getByRole('button', { name: 'Open D2 from the chat' }));

      // Back in the split: `hidden md:flex` is the class of the documents beside the agent.
      expect(documents()).toHaveClass('hidden', 'md:flex');
      expect(agent().className).toContain('workbench-agent-width');
      expect(within(pane(1)).getByRole('tab', { name: 'D2.pdf' })).toHaveAttribute(
        'aria-selected',
        'true'
      );
      expect(agentZoomButton('Zoom pane')).toHaveAttribute('aria-pressed', 'false');
    });

    it('hides the panel on ⌘\\, and the documents show', async () => {
      await renderShell();
      fireEvent.click(agentZoomButton('Zoom pane'));

      fireEvent.keyDown(window, { key: '\\', metaKey: true });

      expect(latestArrangement()).toMatchObject({ agentHidden: true });
      expect(documents()).toHaveClass('flex');
      expect(documents()).not.toHaveClass('hidden');
    });
  });

  describe('⌘ ⇧ Enter', () => {
    it('zooms the Agent panel from the composer, and goes back', async () => {
      await renderShell();
      const event = createEvent.keyDown(composer(), zoomKey);
      fireEvent(composer(), event);

      expect(event.defaultPrevented).toBe(true);
      expect(shared.composerKeyDown).not.toHaveBeenCalled();
      expect(documents()).toHaveClass('hidden');
      expect(agentZoomButton('Restore layout')).toHaveAttribute('aria-pressed', 'true');

      fireEvent.keyDown(composer(), zoomKey);

      expectSplitLayout();
      expectNothingMountedAgain();
    });

    it('zooms the document pane that has the focus', async () => {
      await renderShell();
      fireEvent.keyDown(within(pane(2)).getByRole('tab', { name: 'D1.pdf' }), {
        key: 'Enter',
        ctrlKey: true,
        shiftKey: true,
      });

      expect(pane(2)).not.toHaveClass('hidden');
      expect(pane(1)).toHaveClass('hidden');
      expect(agent()).toHaveClass('hidden');
      expect(paneZoomButton(2, 'Restore layout')).toHaveAttribute('aria-pressed', 'true');
    });

    it.each([
      ['Enter', { key: 'Enter' }],
      ['⌘ Enter', { key: 'Enter', metaKey: true }],
      ['Shift Enter', { key: 'Enter', shiftKey: true }],
      ['Escape', { key: 'Escape' }],
    ])('leaves %s to the composer', async (_name, init) => {
      await renderShell();
      const event = createEvent.keyDown(composer(), init);
      fireEvent(composer(), event);

      expect(event.defaultPrevented).toBe(false);
      expect(shared.composerKeyDown).toHaveBeenCalledTimes(1);
      expectSplitLayout();
    });

    it('does nothing under a control view, and the workbench stays mounted', async () => {
      await renderShell(BOTH_WITH_TWO_PANES, 'settings');
      const event = createEvent.keyDown(composer(), zoomKey);
      fireEvent(composer(), event);

      expect(event.defaultPrevented).toBe(false);
      expect(screen.getByTestId('workbench-main')).toHaveClass('invisible');
      expectSplitLayout();
      expectNothingMountedAgain();
    });
  });

  it('shows no zoom button when a surface has nothing beside it', async () => {
    await renderShell({
      ...BOTH_WITH_TWO_PANES,
      layout: 'documents',
      agentHidden: true,
      panes: [BOTH_WITH_TWO_PANES.panes[0]],
    });
    expect(screen.queryByRole('button', { name: 'Zoom pane' })).not.toBeInTheDocument();
  });

  it('shows no zoom button on the agent when the layout is the agent alone', async () => {
    await renderShell({ ...BOTH_WITH_TWO_PANES, layout: 'agent' });
    expect(screen.queryByRole('button', { name: 'Zoom pane' })).not.toBeInTheDocument();
  });
});
