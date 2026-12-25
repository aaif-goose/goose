import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import ManagedCliSetupPanel from './ManagedCliSetupPanel';
import type { CliProviderSnapshot, CliProvidersElectronAPI } from '../../cliProviders/types';
import type { ProviderDetails } from '../../types/providers';

const refreshMock = vi.fn();
const enableMock = vi.fn();

vi.mock('../../acp/providers', () => ({
  acpRefreshProviderDetails: (...args: unknown[]) => refreshMock(...args),
  acpEnableProvider: (...args: unknown[]) => enableMock(...args),
}));

function makeProvider(name = 'claude-acp', displayName = 'Claude Code ACP'): ProviderDetails {
  return {
    name,
    is_configured: false,
    is_available: true,
    visible_in_setup: true,
    deprecated: false,
    featured: false,
    uses_acp: true,
    provider_type: 'Builtin',
    metadata: {
      name,
      display_name: displayName,
      description: 'Use PatBeam with Claude Code.',
      model_doc_link: '',
      config_keys: [],
      setup_steps: ['Install Claude Code'],
    },
  };
}

function makeSnapshot(overrides: Partial<CliProviderSnapshot> = {}): CliProviderSnapshot {
  return {
    providerId: 'claude-acp',
    displayName: 'Claude Code',
    installed: false,
    adapterInstalled: false,
    binaryPath: null,
    installSource: 'unknown',
    currentVersion: null,
    latestVersion: null,
    updateAvailable: false,
    canOneClickUpdate: false,
    manualUpdateHint: null,
    docsUrl: 'https://docs.anthropic.com/en/docs/claude-code',
    installCommand: 'curl -fsSL https://claude.ai/install.sh | bash',
    authStatus: 'unauthenticated',
    accountLabel: null,
    authMethods: [
      { id: 'claudeai', name: 'Claude subscription', description: 'Claude Pro or Max' },
      { id: 'console', name: 'Anthropic Console', description: 'API billing' },
    ],
    canLogout: true,
    install: { phase: 'idle', message: null },
    auth: { phase: 'idle', authorizationUrl: null, acceptsCode: false, message: null },
    update: { phase: 'idle', message: null },
    ...overrides,
  };
}

describe('ManagedCliSetupPanel', () => {
  let stateListener: ((snapshot: CliProviderSnapshot) => void) | null = null;
  let cliApi: CliProvidersElectronAPI;

  beforeEach(() => {
    vi.clearAllMocks();
    stateListener = null;
    cliApi = {
      probe: vi.fn(),
      probeAll: vi.fn(),
      install: vi.fn(),
      cancelInstall: vi.fn(),
      startLogin: vi.fn(),
      submitLoginCode: vi.fn(),
      cancelLogin: vi.fn(),
      logout: vi.fn(),
      checkUpdate: vi.fn(),
      runUpdate: vi.fn(),
      onStateChange: vi.fn((cb) => {
        stateListener = cb;
        return () => {
          stateListener = null;
        };
      }),
    };
    Object.assign(window.electron, {
      cliProviders: cliApi,
      openExternal: vi.fn().mockResolvedValue({ ok: true }),
    });
  });

  it('offers one-click install when CLI is missing and disables sign-in until installed', async () => {
    const initial = makeSnapshot({ installed: false });
    vi.mocked(cliApi.probe).mockResolvedValue(initial);
    vi.mocked(cliApi.install).mockResolvedValue(
      makeSnapshot({
        installed: true,
        adapterInstalled: true,
        currentVersion: '2.1.12',
        install: { phase: 'succeeded', message: null },
      })
    );

    render(
      <ManagedCliSetupPanel
        provider={makeProvider()}
        providerId="claude-acp"
        actionLabel="Choose model"
        onConfigured={vi.fn()}
        onError={vi.fn()}
      />
    );

    const installBtn = await screen.findByRole('button', { name: /Install Claude Code/i });
    const signInBtn = screen.getByRole('button', { name: /Sign in/i });
    expect(signInBtn).toBeDisabled();

    fireEvent.click(installBtn);
    await waitFor(() => expect(cliApi.install).toHaveBeenCalledWith('claude-acp'));
    await waitFor(() => expect(screen.getByText(/Installed · v2\.1\.12/i)).toBeInTheDocument());
  });

  it('starts browser login with selected method and supports code paste fallback', async () => {
    const installed = makeSnapshot({
      installed: true,
      adapterInstalled: true,
      currentVersion: '2.1.12',
    });
    vi.mocked(cliApi.probe).mockResolvedValue(installed);
    vi.mocked(cliApi.startLogin).mockImplementation(async () => {
      const waiting = makeSnapshot({
        ...installed,
        auth: {
          phase: 'waiting',
          authorizationUrl: 'https://claude.ai/oauth/authorize',
          acceptsCode: true,
          message: 'Finish signing in in your browser, then paste the code below.',
        },
      });
      stateListener?.(waiting);
      return waiting;
    });
    vi.mocked(cliApi.submitLoginCode).mockResolvedValue(installed);

    render(
      <ManagedCliSetupPanel
        provider={makeProvider()}
        providerId="claude-acp"
        actionLabel="Choose model"
        onConfigured={vi.fn()}
        onError={vi.fn()}
      />
    );

    const methodSelect = await screen.findByLabelText('Sign-in method');
    fireEvent.change(methodSelect, { target: { value: 'console' } });

    fireEvent.click(screen.getByRole('button', { name: /Sign in/i }));
    await waitFor(() => expect(cliApi.startLogin).toHaveBeenCalledWith('claude-acp', 'console'));

    expect(await screen.findByRole('button', { name: /Open browser/i })).toBeInTheDocument();
    const input = screen.getByPlaceholderText(/Paste sign-in code/i);
    fireEvent.change(input, { target: { value: 'ONE-TIME-CODE' } });
    fireEvent.click(screen.getByRole('button', { name: /Submit code/i }));

    await waitFor(() =>
      expect(cliApi.submitLoginCode).toHaveBeenCalledWith('claude-acp', 'ONE-TIME-CODE')
    );
  });

  it('shows update badge, one-click update, and enables Choose model when signed in and ready', async () => {
    const provider = makeProvider();
    const readySnap = makeSnapshot({
      installed: true,
      adapterInstalled: true,
      currentVersion: '2.1.10',
      latestVersion: '2.1.14',
      updateAvailable: true,
      canOneClickUpdate: true,
      authStatus: 'authenticated',
      accountLabel: 'attorney@firm.eu (max)',
    });
    vi.mocked(cliApi.probe).mockResolvedValue(readySnap);
    vi.mocked(cliApi.runUpdate).mockResolvedValue({
      ...readySnap,
      currentVersion: '2.1.14',
      updateAvailable: false,
      update: { phase: 'succeeded', message: 'Updated to v2.1.14.' },
    });
    refreshMock.mockResolvedValue({
      provider,
      connectionChecked: true,
      readinessError: null,
    });
    enableMock.mockResolvedValue(provider);
    const onConfigured = vi.fn();

    render(
      <ManagedCliSetupPanel
        provider={provider}
        providerId="claude-acp"
        actionLabel="Choose model"
        onConfigured={onConfigured}
        onError={vi.fn()}
      />
    );

    expect(await screen.findByText(/v2\.1\.14 available/i)).toBeInTheDocument();
    expect(screen.getByText(/Signed in as attorney@firm\.eu \(max\)/i)).toBeInTheDocument();

    const updateBtn = screen.getByRole('button', { name: /Update to v2\.1\.14/i });
    fireEvent.click(updateBtn);
    await waitFor(() => expect(cliApi.runUpdate).toHaveBeenCalledWith('claude-acp'));

    const continueBtn = await screen.findByRole('button', { name: /Choose model/i });
    fireEvent.click(continueBtn);
    await waitFor(() => expect(enableMock).toHaveBeenCalledWith('claude-acp', expect.anything()));
    expect(onConfigured).toHaveBeenCalledWith(provider);
  });
});
