import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { AppEvents } from '../constants/events';
import {
  acpGetSessionListItem,
  acpListRecentSessions,
  type SessionListItem,
} from '../acp/sessions';

const navigateMock = vi.hoisted(() => vi.fn());
const routerState = vi.hoisted(() => ({ searchParams: new URLSearchParams() }));

vi.mock('react-router', () => ({
  useNavigate: () => navigateMock,
  useLocation: () => ({ pathname: '/pair', search: routerState.searchParams.toString() }),
  useSearchParams: () => [routerState.searchParams, vi.fn()],
}));

vi.mock('../acp/sessions', () => ({
  acpGetSessionListItem: vi.fn(() => new Promise(() => {})),
  acpListRecentSessions: vi.fn().mockResolvedValue([]),
}));

vi.mock('../contexts/ChatContext', () => ({
  useChatContext: () => ({ chat: { sessionId: undefined } }),
}));

import { useNavigationSessions } from './useNavigationSessions';

const injectedSessionId = 'session-1&shouldStartAgent=true';

function expectSingleSessionParameter(target: string) {
  const url = new URL(target, 'http://localhost');
  expect(url.searchParams.get('resumeSessionId')).toBe(injectedSessionId);
  expect(url.searchParams.get('shouldStartAgent')).toBeNull();
}

describe('useNavigationSessions', () => {
  beforeEach(() => {
    navigateMock.mockReset();
    routerState.searchParams = new URLSearchParams();
  });

  it('keeps a selected session ID in one query parameter', () => {
    const { result } = renderHook(() => useNavigationSessions());

    act(() => result.current.handleSessionClick(injectedSessionId));

    expectSingleSessionParameter(navigateMock.mock.calls[0][0]);
  });

  it('keeps a retained session ID in one query parameter', () => {
    routerState.searchParams = new URLSearchParams({ resumeSessionId: injectedSessionId });
    const { result } = renderHook(() => useNavigationSessions());

    act(() => result.current.handleNavClick('/pair'));

    expectSingleSessionParameter(navigateMock.mock.calls[0][0]);
  });
});

function listItem(id: string, name: string, messageCount = 1): SessionListItem {
  return {
    id,
    name,
    workingDir: '/work',
    updatedAt: '2026-11-13T00:00:00Z',
    messageCount,
    createdAt: '2026-11-13T00:00:00Z',
  };
}

function dispatchStatus(sessionId: string, streamState: 'idle' | 'loading' | 'streaming') {
  act(() => {
    window.dispatchEvent(
      new CustomEvent(AppEvents.SESSION_STATUS_UPDATE, {
        detail: { sessionId, streamState, messageCount: 1 },
      })
    );
  });
}

const reloadTriggers = {
  'turn completion': () => {
    dispatchStatus('session-1', 'streaming');
    dispatchStatus('session-1', 'idle');
  },
  'another chat being archived': () => {
    act(() => {
      window.dispatchEvent(
        new CustomEvent(AppEvents.SESSION_ARCHIVE_CHANGED, {
          detail: { sessionId: 'archived-session', archived: true },
        })
      );
    });
  },
};

describe('useNavigationSessions session names', () => {
  const listRecent = vi.mocked(acpListRecentSessions);
  const getListItem = vi.mocked(acpGetSessionListItem);

  beforeEach(() => {
    routerState.searchParams = new URLSearchParams();
    listRecent.mockReset();
    listRecent.mockResolvedValue([]);
    getListItem.mockReset();
    getListItem.mockImplementation(() => new Promise(() => {}));
  });

  async function renderWithSessions(sessions: SessionListItem[]) {
    listRecent.mockResolvedValueOnce(sessions);
    const rendered = renderHook(() => useNavigationSessions());
    await act(() => rendered.result.current.fetchSessions());
    return rendered;
  }

  it('reloads the session names when a turn ends', async () => {
    const { result } = await renderWithSessions([listItem('session-1', 'Old name')]);
    listRecent.mockResolvedValue([listItem('session-1', 'Renamed from the CLI')]);

    dispatchStatus('session-1', 'streaming');
    dispatchStatus('session-1', 'idle');

    await waitFor(() => expect(result.current.recentSessions[0].name).toBe('Renamed from the CLI'));
  });

  it('reloads the session names when a chat loads its session again', async () => {
    const { result } = await renderWithSessions([listItem('session-1', 'Old name')]);
    listRecent.mockResolvedValue([listItem('session-1', 'Renamed from the CLI')]);

    dispatchStatus('session-1', 'loading');
    dispatchStatus('session-1', 'idle');

    await waitFor(() => expect(result.current.recentSessions[0].name).toBe('Renamed from the CLI'));
  });

  it('does not reload the session list for other status updates', async () => {
    await renderWithSessions([listItem('session-1', 'Old name')]);
    const callsAfterFirstLoad = listRecent.mock.calls.length;

    dispatchStatus('session-1', 'idle');
    dispatchStatus('session-1', 'idle');
    dispatchStatus('session-1', 'streaming');
    await act(async () => {});

    expect(listRecent.mock.calls.length).toBe(callsAfterFirstLoad);
  });

  it.each(Object.entries(reloadTriggers))(
    'keeps a rename during a reload after %s',
    async (_, reload) => {
      const { result } = await renderWithSessions([listItem('session-1', 'Old name')]);
      let finishReload!: (sessions: SessionListItem[]) => void;
      listRecent.mockImplementationOnce(() => new Promise((resolve) => (finishReload = resolve)));

      reload();
      listRecent.mockResolvedValue([listItem('session-1', 'Renamed in Desktop')]);
      act(() => {
        window.dispatchEvent(
          new CustomEvent(AppEvents.SESSION_RENAMED, {
            detail: { sessionId: 'session-1', newName: 'Renamed in Desktop', userInitiated: true },
          })
        );
      });
      await act(async () => finishReload([listItem('session-1', 'Old name')]));

      expect(result.current.recentSessions[0].name).toBe('Renamed in Desktop');
    }
  );

  it.each(Object.entries(reloadTriggers))(
    'does not bring back a deleted chat during a reload after %s',
    async (_, reload) => {
      const { result } = await renderWithSessions([
        listItem('session-1', 'First'),
        listItem('session-2', 'Second'),
      ]);
      let finishReload!: (sessions: SessionListItem[]) => void;
      listRecent.mockImplementationOnce(() => new Promise((resolve) => (finishReload = resolve)));

      reload();
      listRecent.mockResolvedValue([listItem('session-1', 'First')]);
      act(() => {
        window.dispatchEvent(
          new CustomEvent(AppEvents.SESSION_DELETED, { detail: { sessionId: 'session-2' } })
        );
      });
      await act(async () => {});
      await act(async () =>
        finishReload([listItem('session-1', 'First'), listItem('session-2', 'Second')])
      );

      expect(result.current.recentSessions.map((session) => session.id)).toEqual(['session-1']);
    }
  );

  it('shows a restored chat even if another chat is renamed during the refresh', async () => {
    const original = listItem('session-1', 'Old name');
    const restored = listItem('session-2', 'Restored');
    const { result } = await renderWithSessions([original]);
    const renamed = { ...original, name: 'New name' };
    listRecent
      .mockResolvedValueOnce([original, restored])
      .mockResolvedValueOnce([renamed, restored]);

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(AppEvents.SESSION_ARCHIVE_CHANGED, {
          detail: { sessionId: restored.id, archived: false },
        })
      );
      window.dispatchEvent(
        new CustomEvent(AppEvents.SESSION_RENAMED, {
          detail: { sessionId: original.id, newName: renamed.name },
        })
      );
    });

    expect(result.current.recentSessions).toEqual([renamed, restored]);
  });

  it('keeps an archived chat out of the sidebar even while it is open, until restored', async () => {
    const session = listItem('session-1', 'First');
    routerState.searchParams = new URLSearchParams({ resumeSessionId: session.id });
    getListItem.mockResolvedValue(session);
    const { result } = await renderWithSessions([session]);
    getListItem.mockResolvedValue({ ...session, archivedAt: '2026-11-14T00:00:00Z' });

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(AppEvents.SESSION_ARCHIVE_CHANGED, {
          detail: { sessionId: session.id, archived: true },
        })
      );
    });
    expect(result.current.recentSessions).toEqual([]);

    listRecent.mockResolvedValue([session]);
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(AppEvents.SESSION_ARCHIVE_CHANGED, {
          detail: { sessionId: session.id, archived: false },
        })
      );
    });
    expect(result.current.recentSessions).toEqual([session]);
  });

  it('keeps a new empty session when the session names reload', async () => {
    routerState.searchParams = new URLSearchParams({ resumeSessionId: 'new-session' });
    getListItem.mockResolvedValue(listItem('new-session', '', 0));
    const { result } = await renderWithSessions([listItem('session-1', 'Old name')]);
    await waitFor(() => expect(result.current.recentSessions[0].id).toBe('new-session'));
    listRecent.mockResolvedValue([listItem('session-1', 'Renamed from the CLI')]);

    dispatchStatus('session-1', 'streaming');
    dispatchStatus('session-1', 'idle');

    await waitFor(() =>
      expect(result.current.recentSessions.map((session) => [session.id, session.name])).toEqual([
        ['new-session', ''],
        ['session-1', 'Renamed from the CLI'],
      ])
    );
  });
});
