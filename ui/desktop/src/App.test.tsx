/* eslint-disable @typescript-eslint/no-explicit-any */

/**
 * @vitest-environment jsdom
 */
import React from 'react';
import { EventEmitter } from 'node:events';
import { act, screen, render, waitFor } from '@testing-library/react';
import { vi, describe, it, expect, beforeEach, afterEach } from 'vitest';
import { AppInner, PairRouteWrapper, resolveSessionInitialMessage } from './App';
import { IntlTestWrapper } from './i18n/test-utils';
import { FeaturesProvider } from './contexts/FeaturesContext';
import { reconnectAcpAfterSystemResume } from './acp/acpConnection';
import { createSession } from './sessions';
import { acpDeleteSession } from './acp/sessions';
import { RecipeParameterScopesUnsupportedError } from './acp/errors';
import { getEffectiveWorkingDir } from './utils/workingDir';
import { acpChatSessionActions, acpChatSessionStore } from './acp/chatSessionStore';
import type { Session } from './types/session';

const mockToastError = vi.hoisted(() => vi.fn());

// Set up globals for jsdom
Object.defineProperty(window, 'location', {
  value: {
    hash: '',
    search: '',
    href: 'http://localhost:3000',
    origin: 'http://localhost:3000',
    pathname: '/',
  },
  writable: true,
});

Object.defineProperty(window, 'history', {
  value: {
    replaceState: vi.fn(),
    state: null,
  },
  writable: true,
});

vi.mock('./utils/costDatabase', () => ({
  initializeCostDatabase: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('./acp/sessions', () => ({
  acpListSessions: vi.fn().mockResolvedValue({ sessions: [], nextCursor: null }),
  acpDeleteSession: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('./utils/workingDir', () => ({
  getInitialWorkingDir: () => '/test/dir',
  getEffectiveWorkingDir: vi.fn(async (inherited?: string) => inherited ?? '/resolved/dir'),
}));

vi.mock('./toasts', () => ({
  toastError: vi.fn(),
}));

vi.mock('./sessions', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./sessions')>()),
  fetchSessionDetails: vi
    .fn()
    .mockResolvedValue({ sessionId: 'test', messages: [], metadata: { description: '' } }),
  generateSessionId: vi.fn(),
  createSession: vi.fn(),
}));

vi.mock('./acp/capabilities', () => ({
  getAcpFeatureCapabilities: vi.fn().mockResolvedValue({ localInference: true }),
}));

vi.mock('./acp/acpConnection', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./acp/acpConnection')>()),
  reconnectAcpAfterSystemResume: vi.fn(),
}));

// Mock the ACP providers module used by OnboardingGuard so it doesn't try to
// open a real ACP client connection during tests. Returning null defaults
// keeps the app in the "brand new" (no provider configured) onboarding state.
vi.mock('./acp/providers', () => ({
  acpReadDefaults: vi.fn().mockResolvedValue({ providerId: null, modelId: null }),
  acpSaveDefaults: vi.fn().mockResolvedValue(undefined),
  acpListProviderDetails: vi.fn().mockResolvedValue([]),
  acpListCatalogProviderDetails: vi.fn().mockResolvedValue([]),
}));

// Mock the ConfigContext module
const configuredExtensions = [{ name: 'developer', enabled: true, type: 'builtin' }];

vi.mock('./components/ConfigContext', () => ({
  useConfig: () => ({
    read: vi.fn().mockResolvedValue(null),
    update: vi.fn(),
    getExtensions: vi.fn().mockReturnValue([]),
    addExtension: vi.fn(),
    updateExtension: vi.fn(),
    createProviderDefaults: vi.fn(),
    extensionsList: configuredExtensions,
  }),
  ConfigProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
}));

// Mock other components to simplify testing
vi.mock('./components/ErrorBoundary', () => ({
  ErrorUI: ({ error }: { error: Error }) => <div>Error: {error.message}</div>,
}));

vi.mock('./components/ModelAndProviderContext', () => ({
  ModelAndProviderProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useModelAndProvider: () => ({
    provider: null,
    model: null,
    getCurrentModelAndProvider: vi.fn(),
    getFallbackModelAndProvider: vi.fn().mockResolvedValue({ provider: '', model: '' }),
    refreshCurrentModelAndProvider: vi.fn().mockResolvedValue(undefined),
    setCurrentModelAndProvider: vi.fn(),
  }),
}));

vi.mock('./contexts/ChatContext', () => ({
  ChatProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useChatContext: () => ({
    chat: {
      id: 'test-id',
      name: 'Test Chat',
      messages: [],
      recipe: null,
    },
    setChat: vi.fn(),
    setPairChat: vi.fn(), // Keep this from HEAD
    resetChat: vi.fn(),
    hasActiveSession: false,
    setRecipe: vi.fn(),
    clearRecipe: vi.fn(),
    contextKey: 'hub',
  }),
  DEFAULT_CHAT_TITLE: 'New Chat', // Keep this from HEAD
}));

vi.mock('./components/ui/ConfirmationModal', () => ({
  ConfirmationModal: () => null,
}));

vi.mock('react-toastify', () => ({
  ToastContainer: () => null,
  toast: {
    error: mockToastError,
  },
}));

vi.mock('./components/PendingChatView', () => ({
  default: ({ initialMessage }: { initialMessage?: { msg: string } }) => (
    <div data-testid="pending-chat">{initialMessage?.msg}</div>
  ),
}));

vi.mock('./components/GoosehintsModal', () => ({
  GoosehintsModal: () => null,
}));

vi.mock('./components/AnnouncementModal', () => ({
  default: () => null,
}));

// Create mocks that we can track and configure per test
const mockNavigate = vi.fn();
const mockUseNavigate = vi.fn(() => mockNavigate);
const mockSearchParams = new URLSearchParams();
const mockSetSearchParams = vi.fn();
let mockLocation: { state: unknown; pathname: string; search: string } = {
  state: null,
  pathname: '/',
  search: '',
};

// Mock react-router to avoid HashRouter issues in tests
vi.mock('react-router', () => ({
  HashRouter: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  Routes: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  Route: ({ element }: { element: React.ReactNode }) => element,
  useNavigate: () => mockUseNavigate(),
  useLocation: () => mockLocation,
  useSearchParams: () => [mockSearchParams, mockSetSearchParams],
  Outlet: () => null,
}));

// Mock electron API
const mockElectron = {
  getConfig: vi.fn().mockReturnValue({
    GOOSE_ALLOWLIST_WARNING: false,
    GOOSE_WORKING_DIR: '/test/dir',
  }),
  logInfo: vi.fn(),
  on: vi.fn<typeof window.electron.on>(() => () => {}),
  onStartRecipe: vi.fn(() => () => {}),
  reactReady: vi.fn(),
  getAllowedExtensions: vi.fn().mockResolvedValue(null),
  platform: 'darwin',
  createChatWindow: vi.fn(),
  getSetting: vi.fn().mockResolvedValue(null),
  setSetting: vi.fn().mockResolvedValue(undefined),
};

// Mock appConfig
const mockAppConfig = {
  get: vi.fn((key: string): string | null => {
    if (key === 'GOOSE_WORKING_DIR') return '/test/dir';
    return null;
  }),
};

// Attach mocks to window
(window as any).electron = mockElectron;
(window as any).appConfig = mockAppConfig;

// Mock matchMedia
Object.defineProperty(window, 'matchMedia', {
  writable: true,
  value: vi.fn().mockImplementation((query) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: vi.fn(), // deprecated
    removeListener: vi.fn(), // deprecated
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  })),
});

function AppInnerTestWrapper({ children }: { children: React.ReactNode }) {
  return (
    <IntlTestWrapper>
      <FeaturesProvider>{children}</FeaturesProvider>
    </IntlTestWrapper>
  );
}

describe('App Component - Brand New State', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockElectron.on.mockReset();
    mockUseNavigate.mockReturnValue(mockNavigate);
    vi.mocked(getEffectiveWorkingDir).mockImplementation(
      async (inherited?: string) => inherited ?? '/resolved/dir'
    );
    mockNavigate.mockClear();
    mockSetSearchParams.mockClear();
    mockLocation.state = null;
    mockLocation.pathname = '/';
    mockLocation.search = '';
    mockAppConfig.get.mockImplementation((key: string): string | null => {
      if (key === 'GOOSE_WORKING_DIR') return '/test/dir';
      return null;
    });

    // Reset search params
    mockSearchParams.forEach((_, key) => {
      mockSearchParams.delete(key);
    });

    window.location.hash = '';
    window.location.search = '';
    window.location.pathname = '/';
  });

  afterEach(() => {
    vi.clearAllMocks();
    acpChatSessionActions.deleteSnapshot('website');
    acpChatSessionActions.deleteSnapshot('payments');
  });

  it('should redirect to "/" when app is brand new (no provider configured)', async () => {
    // Mock no provider configured
    mockElectron.getConfig.mockReturnValue({
      GOOSE_DEFAULT_PROVIDER: null,
      GOOSE_DEFAULT_MODEL: null,
      GOOSE_ALLOWLIST_WARNING: false,
    });

    render(<AppInner />, { wrapper: AppInnerTestWrapper });

    // Wait for initialization
    await waitFor(() => {
      expect(mockElectron.reactReady).toHaveBeenCalled();
    });

    // The app should initialize without any navigation calls since we're already at "/"
    // No navigate calls should be made when no provider is configured
    expect(mockNavigate).not.toHaveBeenCalled();
  });

  it('should handle deep links correctly when app is brand new', async () => {
    // Mock no provider configured
    mockElectron.getConfig.mockReturnValue({
      GOOSE_DEFAULT_PROVIDER: null,
      GOOSE_DEFAULT_MODEL: null,
      GOOSE_ALLOWLIST_WARNING: false,
    });

    // Set up search params to simulate view=settings deep link
    mockSearchParams.set('view', 'settings');

    render(<AppInner />, { wrapper: AppInnerTestWrapper });

    // Wait for initialization
    await waitFor(() => {
      expect(mockElectron.reactReady).toHaveBeenCalled();
    });

    expect(screen.getByText(/^Welcome to goose/)).toBeInTheDocument();
  });

  it('should not redirect when provider is configured', async () => {
    // Mock provider configured
    mockElectron.getConfig.mockReturnValue({
      GOOSE_DEFAULT_PROVIDER: 'openai',
      GOOSE_DEFAULT_MODEL: 'gpt-4',
      GOOSE_ALLOWLIST_WARNING: false,
    });

    render(<AppInner />, { wrapper: AppInnerTestWrapper });

    // Wait for initialization
    await waitFor(() => {
      expect(mockElectron.reactReady).toHaveBeenCalled();
    });

    // Should not navigate anywhere since provider is configured and we're already at "/"
    expect(mockNavigate).not.toHaveBeenCalled();
  });

  it('shows the scoped-parameter incompatibility before returning home', async () => {
    mockAppConfig.get.mockImplementation((key: string): string | null => {
      if (key === 'GOOSE_WORKING_DIR') return '/test/dir';
      if (key === 'recipeDeeplink') return 'goose://recipe?url=example';
      return null;
    });
    vi.mocked(createSession).mockRejectedValueOnce(new RecipeParameterScopesUnsupportedError());

    render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });

    await waitFor(() => {
      expect(mockToastError).toHaveBeenCalledWith(
        'The connected Goose server does not support securely scoped deeplink recipe parameters. Update the server and try again.'
      );
    });
    expect(mockNavigate).toHaveBeenCalledWith('/');
  });

  it('should navigate home when the main process emits new-chat', async () => {
    mockLocation.pathname = '/sessions';
    mockElectron.getConfig.mockReturnValue({
      GOOSE_DEFAULT_PROVIDER: 'openai',
      GOOSE_DEFAULT_MODEL: 'gpt-4',
      GOOSE_ALLOWLIST_WARNING: false,
    });

    render(<AppInner />, { wrapper: AppInnerTestWrapper });

    await waitFor(() => {
      expect(mockElectron.reactReady).toHaveBeenCalled();
    });

    const newChatHandler = mockElectron.on.mock.calls.find(
      ([channel]) => channel === 'new-chat'
    )?.[1];
    expect(newChatHandler).toBeDefined();

    newChatHandler?.({} as any);

    expect(mockNavigate).toHaveBeenCalledWith('/', { state: { workingDir: undefined } });
  });

  it('keeps menu listeners stable across navigation and uses the current session for New Chat', async () => {
    const ipc = new EventEmitter();
    mockElectron.on.mockImplementation((channel, listener) => {
      ipc.on(channel, listener);
      return () => {
        ipc.removeListener(channel, listener);
      };
    });
    mockLocation.pathname = '/pair';
    mockLocation.search = '?resumeSessionId=website';
    acpChatSessionActions.setSessionMetadata('website', {
      id: 'website',
      working_dir: '/projects/website',
    } as Session);
    acpChatSessionActions.setSessionMetadata('payments', {
      id: 'payments',
      working_dir: '/projects/payments',
    } as Session);

    const { rerender, unmount } = render(<AppInner />, { wrapper: AppInnerTestWrapper });

    await waitFor(() => expect(mockElectron.reactReady).toHaveBeenCalled());

    for (let i = 0; i < 5; i++) {
      for (const pathname of ['/recipes', '/settings', '/']) {
        mockLocation = { state: null, pathname, search: '' };
        mockUseNavigate.mockReturnValue(vi.fn());
        rerender(<AppInner />);
      }
    }

    const navigate = vi.fn();
    mockUseNavigate.mockReturnValue(navigate);
    mockLocation = { state: null, pathname: '/pair', search: '?resumeSessionId=payments' };
    rerender(<AppInner />);
    acpChatSessionActions.setSessionMetadata('payments', {
      id: 'payments',
      working_dir: '/projects/payments/frontend',
    } as Session);

    for (const channel of ['new-chat', 'set-view', 'set-initial-message']) {
      expect(ipc.listenerCount(channel)).toBe(1);
      expect(mockElectron.on.mock.calls.filter(([name]) => name === channel)).toHaveLength(1);
    }

    ipc.emit('new-chat', {});
    expect(navigate).toHaveBeenCalledExactlyOnceWith('/', {
      state: { workingDir: '/projects/payments/frontend' },
    });
    expect(acpChatSessionStore.getSnapshot('website')?.session?.working_dir).toBe(
      '/projects/website'
    );

    ipc.emit('set-view', {}, 'settings', 'extensions');
    expect(navigate).toHaveBeenLastCalledWith('/settings?section=extensions');

    unmount();
    expect(ipc.eventNames()).toEqual([]);
  });

  it('should reconnect ACP when the main process emits system-resume', async () => {
    render(<AppInner />, { wrapper: AppInnerTestWrapper });

    await waitFor(() => {
      expect(mockElectron.reactReady).toHaveBeenCalled();
    });

    const systemResumeHandler = mockElectron.on.mock.calls.find(
      ([channel]) => channel === 'system-resume'
    )?.[1];
    expect(systemResumeHandler).toBeDefined();

    systemResumeHandler?.({} as any);

    expect(reconnectAcpAfterSystemResume).toHaveBeenCalledOnce();
  });

  it('shows the pending chat and creates the session without blocking Hub', async () => {
    mockLocation.state = {
      initialMessage: { msg: 'hello from hub', images: [] },
      workingDir: '/projects/website',
      fromHub: true,
    };
    let resolveSession: (session: Session) => void = () => {};
    vi.mocked(createSession).mockImplementation(
      () =>
        new Promise<Session>((resolve) => {
          resolveSession = resolve;
        })
    );
    const draftRef = { current: 'hello from hub' };

    render(
      <PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} draftRef={draftRef} />,
      { wrapper: AppInnerTestWrapper }
    );

    expect(screen.getByTestId('pending-chat').textContent).toBe('hello from hub');
    await waitFor(() => expect(createSession).toHaveBeenCalled());
    expect(createSession).toHaveBeenCalledWith('/projects/website', {
      allExtensions: configuredExtensions,
    });

    const created = new EventTarget();
    window.addEventListener('session-created', () => created.dispatchEvent(new Event('created')), {
      once: true,
    });
    await act(async () => {
      resolveSession({ id: 'session-1' } as Session);
    });

    await waitFor(() => expect(mockSetSearchParams).toHaveBeenCalled());
    expect(draftRef.current).toBe('');
    window.removeEventListener('session-created', () => undefined);
  });

  it('forwards a cleared extension picker as an empty selection', async () => {
    mockLocation.state = {
      initialMessage: { msg: 'hello', images: [] },
      extensionConfigs: [],
    };
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);

    render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });

    await waitFor(() => expect(createSession).toHaveBeenCalled());
    expect(createSession).toHaveBeenCalledWith('/resolved/dir', {
      recipeDeeplink: null,
      recipeId: null,
      scheduledJobId: null,
      extensionConfigs: [],
    });
  });

  it('keeps a newer Hub draft when the pending session finishes', async () => {
    mockLocation.state = { initialMessage: { msg: 'first', images: [] }, fromHub: true };
    let resolveSession: (session: Session) => void = () => {};
    vi.mocked(createSession).mockImplementation(
      () =>
        new Promise<Session>((resolve) => {
          resolveSession = resolve;
        })
    );
    const draftRef = { current: 'first' };

    render(
      <PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} draftRef={draftRef} />,
      { wrapper: AppInnerTestWrapper }
    );
    draftRef.current = 'typed after leaving';

    await act(async () => {
      resolveSession({ id: 'session-1' } as Session);
    });

    expect(draftRef.current).toBe('typed after leaving');
  });

  it('resolves the working directory when Hub did not pass one', async () => {
    mockLocation.state = { initialMessage: { msg: 'hello', images: [] } };
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);

    render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });

    await waitFor(() => expect(createSession).toHaveBeenCalled());
    expect(getEffectiveWorkingDir).toHaveBeenCalledWith(undefined);
    expect(createSession).toHaveBeenCalledWith('/resolved/dir', expect.any(Object));
  });

  it('re-resolves a folder inherited from the previous chat', async () => {
    mockLocation.state = {
      initialMessage: { msg: 'hello', images: [] },
      inheritedWorkingDir: '/projects/website',
      fromHub: true,
    };
    vi.mocked(getEffectiveWorkingDir).mockResolvedValue('/projects/website');
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);

    render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });

    await waitFor(() => expect(createSession).toHaveBeenCalled());
    expect(getEffectiveWorkingDir).toHaveBeenCalledWith('/projects/website');
    expect(createSession).toHaveBeenCalledWith('/projects/website', expect.any(Object));
  });

  it('uses an explicit directory pick without re-resolving', async () => {
    mockLocation.state = {
      initialMessage: { msg: 'hello', images: [] },
      workingDir: '/projects/website',
      fromHub: true,
    };
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);

    render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });

    await waitFor(() => expect(createSession).toHaveBeenCalled());
    expect(getEffectiveWorkingDir).not.toHaveBeenCalled();
    expect(createSession).toHaveBeenCalledWith('/projects/website', expect.any(Object));
  });

  it('does not forward startup recipe metadata for Hub submits', async () => {
    mockAppConfig.get.mockImplementation((key: string): string | null => {
      if (key === 'GOOSE_WORKING_DIR') return '/test/dir';
      if (key === 'recipeDeeplink') return 'goose://recipe?url=example';
      if (key === 'recipeId') return 'recipe-1';
      if (key === 'scheduledJobId') return 'job-1';
      return null;
    });
    mockLocation.state = {
      initialMessage: { msg: 'hello', images: [] },
      fromHub: true,
    };
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);

    render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });

    await waitFor(() => expect(createSession).toHaveBeenCalled());
    expect(createSession).toHaveBeenCalledWith('/resolved/dir', {
      allExtensions: configuredExtensions,
    });
  });

  it('does not create a session after leaving /pair before the working directory resolves', async () => {
    mockLocation.state = { initialMessage: { msg: 'hello', images: [] } };
    let resolveDir: (dir: string) => void = () => {};
    vi.mocked(getEffectiveWorkingDir).mockImplementation(
      () =>
        new Promise<string>((resolve) => {
          resolveDir = resolve;
        })
    );
    const { unmount } = render(
      <PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />,
      { wrapper: AppInnerTestWrapper }
    );

    unmount();
    await act(async () => {
      resolveDir('/tmp/late');
    });

    expect(createSession).not.toHaveBeenCalled();
  });

  it('still publishes a session after a StrictMode remount', async () => {
    mockLocation.state = {
      initialMessage: { msg: 'hello', images: [] },
      inheritedWorkingDir: '/projects/website',
      fromHub: true,
    };
    let resolveDir: (dir: string) => void = () => {};
    vi.mocked(getEffectiveWorkingDir).mockImplementation(
      () =>
        new Promise<string>((resolve) => {
          resolveDir = resolve;
        })
    );
    let resolveSession: (session: Session) => void = () => {};
    vi.mocked(createSession).mockImplementation(
      () =>
        new Promise<Session>((resolve) => {
          resolveSession = resolve;
        })
    );
    const created = vi.fn();
    window.addEventListener('session-created', created);
    const view = render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });

    view.unmount();
    render(<PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />, {
      wrapper: AppInnerTestWrapper,
    });
    await act(async () => {
      resolveDir('/projects/website');
    });
    await act(async () => {
      resolveSession({ id: 'session-1' } as Session);
    });

    expect(created).toHaveBeenCalledTimes(1);
    expect(createSession).toHaveBeenCalledTimes(1);
    window.removeEventListener('session-created', created);
  });

  it('does not clear a Hub draft that this request did not submit', async () => {
    mockLocation.state = { initialMessage: { msg: 'from the launcher', images: [] } };
    vi.mocked(createSession).mockResolvedValue({ id: 'session-1' } as Session);
    const draftRef = { current: 'unsent hub draft' };

    render(
      <PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} draftRef={draftRef} />,
      { wrapper: AppInnerTestWrapper }
    );

    await waitFor(() => expect(createSession).toHaveBeenCalled());
    expect(draftRef.current).toBe('unsent hub draft');
  });

  it('does not publish a session that finishes after leaving /pair', async () => {
    mockLocation.state = {
      initialMessage: { msg: 'hello', images: [] },
      workingDir: '/projects/website',
    };
    let resolveSession: (session: Session) => void = () => {};
    vi.mocked(createSession).mockImplementation(
      () =>
        new Promise<Session>((resolve) => {
          resolveSession = resolve;
        })
    );
    const created = vi.fn();
    window.addEventListener('session-created', created);
    const { unmount } = render(
      <PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />,
      { wrapper: AppInnerTestWrapper }
    );

    unmount();
    await act(async () => {
      resolveSession({ id: 'session-1' } as Session);
    });

    expect(created).not.toHaveBeenCalled();
    expect(mockSetSearchParams).not.toHaveBeenCalled();
    window.removeEventListener('session-created', created);
  });

  it('deletes a session that finishes after leaving /pair', async () => {
    mockLocation.state = {
      initialMessage: { msg: 'hello', images: [] },
      workingDir: '/projects/website',
    };
    let resolveSession: (session: Session) => void = () => {};
    vi.mocked(createSession).mockImplementation(
      () =>
        new Promise<Session>((resolve) => {
          resolveSession = resolve;
        })
    );
    const { unmount } = render(
      <PairRouteWrapper activeSessions={[]} setActiveSessions={vi.fn()} />,
      { wrapper: AppInnerTestWrapper }
    );

    await waitFor(() => expect(createSession).toHaveBeenCalled());
    unmount();
    await act(async () => {
      resolveSession({ id: 'orphan-session' } as Session);
    });

    expect(acpDeleteSession).toHaveBeenCalledWith('orphan-session');
    expect(mockSetSearchParams).not.toHaveBeenCalled();
  });

  it('should seed recipe sessions with the recipe prompt when no initial message is provided', () => {
    expect(
      resolveSessionInitialMessage(
        {
          recipe: {
            prompt: 'Write a release note for the latest change',
          },
        },
        undefined
      )
    ).toEqual({
      msg: 'Write a release note for the latest change',
      images: [],
    });
  });
});
