import { act, render, screen } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Arrangement, Job, Matter } from '@patbeam/craft';
import type { LiveVoiceController } from '../liveVoice/useLiveVoice';
import { WorkbenchShell } from './WorkbenchShell';

const resolved = async () => undefined;
const DOCUMENTS_ONLY = { layout: 'documents', agentSide: 'left', agentHidden: true, panes: [] };

const state = vi.hoisted(() => ({ workbench: {} as Record<string, unknown> }));

vi.mock('./state/useWorkbenchMatter', () => ({ useWorkbenchMatter: () => state.workbench }));
vi.mock('./state/useMatterAnnotations', () => {
  const annotations = { annotations: [], sha256ByPath: {}, ensureFileSha256: async () => null };
  return { useMatterAnnotations: () => annotations };
});
vi.mock('./agent/AgentPanel', () => ({ AgentPanel: () => null }));
vi.mock('./rail/WorkbenchRail', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./rail/WorkbenchRail')>()),
  WorkbenchRail: () => null,
}));
vi.mock('../components/ConfigContext', () => ({ useConfig: () => ({ extensionsList: [] }) }));
vi.mock('../acp/mcp-apps', () => ({ listMcpApps: async () => [] }));
vi.mock('../acp/permissions', () => ({ listTools: async () => [] }));

const recordJobChat = vi.fn(resolved);
const updateArrangement = vi.fn();

function setWorkbench(open: boolean, activeChatId?: string) {
  state.workbench = {
    isLoading: false,
    folderPath: open ? '/matters/sensor' : null,
    matter: open ? ({ id: 'm1', name: 'Sensor', createdAt: '' } as Matter) : null,
    jobs: [],
    activeJob: open ? ({ id: 'j1', title: 'Reply', documents: [] } as unknown as Job) : null,
    jobStates: {},
    activeJobState: { chats: [], activeChatId },
    arrangement: DOCUMENTS_ONLY as unknown as Arrangement,
    matterFiles: [],
    fileRevisions: {},
    recentMatters: [],
    discoveredFolders: [],
    chooseFolderAndOpen: resolved,
    openFolderPath: resolved,
    recordJobChat,
    updateArrangement,
    refreshRecent: resolved,
  };
}

const shell = (path: string) => (
  <MemoryRouter initialEntries={[path]}>
    <WorkbenchShell activeSessions={[]} liveVoice={{} as LiveVoiceController} />
  </MemoryRouter>
);

describe('opening a chat by its address', () => {
  beforeEach(() => {
    globalThis.ResizeObserver ??= class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
    recordJobChat.mockClear();
    updateArrangement.mockClear();
  });

  it('says that the chat needs a matter, then opens it there and shows the Agent panel', async () => {
    setWorkbench(false);
    const view = render(shell('/pair?resumeSessionId=run-1'));
    expect(screen.getByText('Open a matter to see this chat')).toBeInTheDocument();
    expect(recordJobChat).not.toHaveBeenCalled();

    setWorkbench(true);
    view.rerender(shell('/pair?resumeSessionId=run-1'));
    await act(async () => {});
    expect(recordJobChat).toHaveBeenCalledExactlyOnceWith('run-1');
    const arrange = updateArrangement.mock.calls.map(([update]) => update).at(-1);
    expect(arrange(DOCUMENTS_ONLY)).toMatchObject({ agentHidden: false, layout: 'both' });
  });

  it('lets the user go to another chat afterwards', async () => {
    setWorkbench(true);
    const view = render(shell('/pair?resumeSessionId=run-1'));
    await act(async () => {});
    recordJobChat.mockClear();

    setWorkbench(true, 'another-chat');
    view.rerender(shell('/pair?resumeSessionId=run-1'));
    await act(async () => {});
    expect(recordJobChat).not.toHaveBeenCalled();
  });

  it('shows the usual text when no chat waits', () => {
    setWorkbench(false);
    render(shell('/'));
    expect(screen.getByText('Open a matter folder')).toBeInTheDocument();
  });
});
