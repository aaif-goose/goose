import { act, fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Arrangement, Job, Matter, PersonJobState } from '@patbeam/craft';
import type { LiveVoiceController } from '../liveVoice/useLiveVoice';
import { WorkbenchShell } from './WorkbenchShell';
import { CHAT_SIDEBAR_STORAGE_KEY } from './sidebar';

const MATTER = { id: 'm1', name: 'Gripper', createdAt: '2026-01-05T09:00:00.000Z' } as Matter;
const JOB_1 = {
  id: 'j1',
  title: 'Reply to Art. 94(3)',
  state: 'in_progress',
  documents: [],
  createdAt: '2026-01-05T09:00:00.000Z',
} as Job;
const JOB_2 = {
  id: 'j2',
  title: 'Filing pair',
  state: 'to_do',
  documents: [],
  createdAt: '2026-01-06T09:00:00.000Z',
} as Job;

const selectJobChat = vi.fn(async () => undefined);
const removeJobChat = vi.fn(async () => undefined);
const updateArrangement = vi.fn();
const resolved = async () => undefined;
const resolvedNull = async () => null;

const JOB_STATES: Record<string, PersonJobState> = {
  j1: { chats: ['c1'], activeChatId: 'c1' },
  j2: { chats: ['c2'], activeChatId: 'c2' },
};

const ARRANGEMENT: Arrangement = {
  layout: 'agent',
  agentSide: 'left',
  agentHidden: false,
  panes: [],
};

vi.mock('./state/useWorkbenchMatter', () => ({
  useWorkbenchMatter: () => ({
    isLoading: false,
    folderPath: '/matters/gripper',
    matter: MATTER,
    jobs: [JOB_1, JOB_2],
    activeJobId: JOB_1.id,
    activeJob: JOB_1,
    jobStates: JOB_STATES,
    activeJobState: JOB_STATES.j1,
    arrangement: ARRANGEMENT,
    matterFiles: [],
    fileRevisions: {},
    fileBaseUrl: null,
    filesLoaded: true,
    recentMatters: [],
    discoveredFolders: [],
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
    selectJobChat,
    removeJobChat,
    updateArrangement,
    refreshRecent: resolved,
  }),
}));

vi.mock('./state/useMatterAnnotations', () => ({
  useMatterAnnotations: () => ({
    annotations: [],
    sha256ByPath: {},
    ensureFileSha256: async () => null,
    createAnnotation: async () => null,
    replyAnnotation: async () => null,
    resolveAnnotation: async () => null,
    reopenAnnotation: async () => null,
  }),
}));

vi.mock('./agent/AgentChatSession', () => ({
  AgentChatSession: ({ sessionId }: { sessionId: string }) => (
    <div data-testid={`session-${sessionId}`} />
  ),
}));

vi.mock('./rail/WorkbenchRail', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./rail/WorkbenchRail')>()),
  WorkbenchRail: () => <nav data-testid="workbench-rail" />,
}));

vi.mock('../components/ConfigContext', () => ({ useConfig: () => ({ extensionsList: [] }) }));
vi.mock('../hooks/useNavigation', () => ({ useNavigation: () => () => undefined }));
vi.mock('../sessions', () => ({ createSession: vi.fn() }));
vi.mock('../acp/sessions', () => ({
  acpListRecentSessions: async () => [
    {
      id: 'c1',
      name: 'Claim 1 novelty vs D1',
      workingDir: '/matters/gripper',
      updatedAt: '2026-12-25T10:00:00.000Z',
      createdAt: '2026-12-25T09:00:00.000Z',
      messageCount: 4,
    },
    {
      id: 'c2',
      name: 'Pre-filing formal check',
      workingDir: '/matters/gripper',
      updatedAt: '2026-12-24T10:00:00.000Z',
      createdAt: '2026-12-24T09:00:00.000Z',
      messageCount: 2,
    },
  ],
  acpGetSessionListItem: async () => ({}),
  acpRenameSession: vi.fn(async () => undefined),
}));
vi.mock('../acp/mcp-apps', () => ({ listMcpApps: async () => [] }));
vi.mock('../acp/permissions', () => ({ listTools: async () => [] }));

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  window.localStorage.clear();
  Element.prototype.setPointerCapture = vi.fn();
  selectJobChat.mockClear();
  removeJobChat.mockClear();
  updateArrangement.mockClear();
});

async function renderWorkbench() {
  render(
    <MemoryRouter>
      <WorkbenchShell
        activeSessions={[{ sessionId: 'c1' }]}
        liveVoice={{} as LiveVoiceController}
      />
    </MemoryRouter>
  );
  await act(async () => {});
}

describe('WorkbenchShell chat sidebar integration', () => {
  it('shows the 44px rail + collapsible, resizable chat sidebar beside it and hides the redundant History button while open', async () => {
    await renderWorkbench();

    expect(screen.getByTestId('workbench-rail')).toBeInTheDocument();
    expect(screen.getByTestId('chat-sidebar')).toBeInTheDocument();
    expect(screen.getByRole('separator', { name: 'Width of the chat sidebar', hidden: true })).toBeInTheDocument();
    expect(screen.queryByTestId('job-chats-button')).not.toBeInTheDocument();
    expect(screen.getByTestId('sidebar-chat-c1')).toHaveTextContent('Claim 1 novelty vs D1');
    expect(screen.getByTestId('sidebar-chat-c2')).toHaveTextContent('Pre-filing formal check');

    // Toggle closed via top-bar button: restores AgentPanel History popover fallback
    fireEvent.click(screen.getByTestId('toggle-chat-sidebar-button'));
    expect(screen.queryByTestId('chat-sidebar')).not.toBeInTheDocument();
    expect(screen.getByTestId('job-chats-button')).toBeInTheDocument();
    expect(JSON.parse(window.localStorage.getItem(CHAT_SIDEBAR_STORAGE_KEY) ?? '{}')).toMatchObject({
      open: false,
    });

    // Toggle back open via ⌘B
    fireEvent.keyDown(window, { key: 'b', metaKey: true });
    expect(screen.getByTestId('chat-sidebar')).toBeInTheDocument();
    expect(screen.queryByTestId('job-chats-button')).not.toBeInTheDocument();
  });

  it('switches job and chat when selecting a chat in another job', async () => {
    await renderWorkbench();

    fireEvent.click(screen.getByTestId('sidebar-chat-c2'));
    expect(selectJobChat).toHaveBeenCalledWith('c2', 'j2');
  });
});
