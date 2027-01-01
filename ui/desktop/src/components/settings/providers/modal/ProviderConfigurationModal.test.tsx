import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import {
  acpAuthenticateProvider,
  acpDeleteProviderConfig,
  acpEnableProvider,
  acpRefreshProviderDetails,
  acpReuseMuseCliLogin,
  acpSaveProviderConfig,
} from '../../../../acp/providers';
import { IntlTestWrapper } from '../../../../i18n/test-utils';
import type { ProviderDetails } from '../../../../types/providers';
import ProviderConfigurationModal from './ProviderConfigurationModal';

vi.mock('../../../ModelAndProviderContext', () => ({
  useModelAndProvider: () => ({
    getCurrentModelAndProvider: vi.fn().mockResolvedValue({
      provider: 'another-provider',
      model: 'model',
    }),
  }),
}));

vi.mock('../../../../acp/providers', () => ({
  acpAuthenticateProvider: vi.fn(),
  acpDeleteCustomProvider: vi.fn(),
  acpDeleteProviderConfig: vi.fn(),
  acpEnableProvider: vi.fn(),
  acpRefreshProviderDetails: vi.fn(),
  acpReuseMuseCliLogin: vi.fn(),
  acpSaveProviderConfig: vi.fn(),
  acpReadProviderConfig: vi.fn().mockResolvedValue([]),
}));

const oauthProvider: ProviderDetails = {
  name: 'github_copilot',
  is_configured: true,
  is_available: true,
  visible_in_setup: true,
  deprecated: false,
  provider_type: 'Builtin',
  featured: false,
  uses_acp: false,
  metadata: {
    name: 'github_copilot',
    display_name: 'GitHub Copilot',
    description: 'GitHub Copilot models',
    configured_model: 'current',
    model_doc_link: '',
    config_keys: [
      {
        name: 'GITHUB_COPILOT_OAUTH',
        required: true,
        secret: true,
        oauth_flow: true,
      },
    ],
  },
};

describe('ProviderConfigurationModal', () => {
  it('reuses the Muse CLI login only when the user chooses that action', async () => {
    const getConnectionInfo = window.electron.getAcpConnectionInfo;
    window.electron.getAcpConnectionInfo = vi.fn().mockResolvedValue({ isManagedBackend: true });
    try {
      const user = userEvent.setup();
      const onConfigured = vi.fn();
      const provider = {
        ...oauthProvider,
        name: 'muse_code',
        metadata: { ...oauthProvider.metadata, display_name: 'Meta Muse Code' },
      };
      render(
        <ProviderConfigurationModal
          provider={provider}
          onClose={vi.fn()}
          onConfigured={onConfigured}
        />,
        { wrapper: IntlTestWrapper }
      );

      const reuseButton = await screen.findByRole('button', {
        name: 'Use existing Muse CLI login',
      });
      expect(screen.getByRole('button', { name: 'Sign in with Meta Muse Code' })).toBeVisible();
      expect(acpReuseMuseCliLogin).not.toHaveBeenCalled();

      await user.click(reuseButton);

      expect(acpReuseMuseCliLogin).toHaveBeenCalledOnce();
      expect(acpAuthenticateProvider).not.toHaveBeenCalled();
      expect(onConfigured).toHaveBeenCalledWith(provider);
    } finally {
      window.electron.getAcpConnectionInfo = getConnectionInfo;
    }
  });

  it('configures Z.AI Coding Plan through the standard Desktop API key form', async () => {
    const user = userEvent.setup();
    const onConfigured = vi.fn();
    const provider: ProviderDetails = {
      ...oauthProvider,
      name: 'zai_coding_plan',
      provider_type: 'Declarative',
      is_configured: false,
      supports_refresh: true,
      metadata: {
        ...oauthProvider.metadata,
        name: 'zai_coding_plan',
        display_name: 'Z.AI Coding Plan',
        suggested_model: 'glm-5.3',
        config_keys: [
          { name: 'ZAI_CODING_PLAN_API_KEY', required: true, secret: true, oauth_flow: false },
        ],
      },
    };
    vi.mocked(acpSaveProviderConfig).mockResolvedValue(undefined);
    render(
      <ProviderConfigurationModal
        provider={provider}
        onClose={vi.fn()}
        onConfigured={onConfigured}
      />,
      {
        wrapper: IntlTestWrapper,
      }
    );

    expect(screen.getByRole('heading', { name: /Configure Z.AI Coding Plan/ })).toBeInTheDocument();
    await user.type(await screen.findByPlaceholderText('Your API key'), 'test-coding-plan-key');
    await user.click(screen.getByRole('button', { name: 'Submit' }));

    await waitFor(() =>
      expect(acpSaveProviderConfig).toHaveBeenCalledWith('zai_coding_plan', [
        { key: 'ZAI_CODING_PLAN_API_KEY', value: 'test-coding-plan-key' },
      ])
    );
    expect(onConfigured).toHaveBeenCalledWith(provider);
  });

  it('offers to remove an existing OAuth configuration without an ACP readiness check', () => {
    render(<ProviderConfigurationModal provider={oauthProvider} onClose={vi.fn()} />, {
      wrapper: IntlTestWrapper,
    });

    expect(screen.getByRole('button', { name: 'Remove Configuration' })).toBeInTheDocument();
  });

  it('removes a catalog provider that is set up but can no longer be used', async () => {
    const user = userEvent.setup();
    const withdrawn: ProviderDetails = {
      ...oauthProvider,
      name: 'catalog_acme',
      is_configured: false,
      provider_type: 'Catalog',
      metadata: {
        ...oauthProvider.metadata,
        name: 'catalog_acme',
        display_name: 'Acme AI',
        description: 'Acme AI is no longer in the models.dev catalog',
        config_keys: [
          { name: 'CATALOG_ACME_API_KEY', required: true, secret: true, oauth_flow: false },
        ],
      },
    };
    const view = render(<ProviderConfigurationModal provider={withdrawn} onClose={vi.fn()} />, {
      wrapper: IntlTestWrapper,
    });
    expect(screen.queryByRole('button', { name: 'Delete Provider' })).not.toBeInTheDocument();
    view.unmount();

    render(<ProviderConfigurationModal provider={withdrawn} removable onClose={vi.fn()} />, {
      wrapper: IntlTestWrapper,
    });
    expect(screen.getByText('Acme AI is no longer in the models.dev catalog')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Delete Provider' }));
    await user.click(await screen.findByRole('button', { name: 'Confirm Delete' }));
    expect(acpDeleteProviderConfig).toHaveBeenCalledWith('catalog_acme');
  });

  it('invalidates ACP readiness while checking again', async () => {
    const user = userEvent.setup();
    const acpProvider: ProviderDetails = {
      ...oauthProvider,
      name: 'claude-acp',
      uses_acp: true,
      metadata: {
        ...oauthProvider.metadata,
        name: 'claude-acp',
        config_keys: [],
        setup_steps: ['Install and authenticate Claude Code'],
      },
    };
    let finishSecondCheck:
      ((value: Awaited<ReturnType<typeof acpRefreshProviderDetails>>) => void) | undefined;
    vi.mocked(acpRefreshProviderDetails)
      .mockResolvedValueOnce({
        provider: acpProvider,
        connectionChecked: true,
        readinessError: null,
      })
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finishSecondCheck = resolve;
          })
      );

    render(
      <ProviderConfigurationModal
        provider={acpProvider}
        onClose={vi.fn()}
        onConfigured={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    expect(await screen.findByRole('button', { name: 'Choose model' })).toBeInTheDocument();
    expect(acpRefreshProviderDetails).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole('button', { name: 'Check again' }));
    expect(screen.queryByRole('button', { name: 'Choose model' })).not.toBeInTheDocument();

    finishSecondCheck?.({
      provider: acpProvider,
      connectionChecked: true,
      readinessError: 'Authentication expired',
    });
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Check again' })).not.toBeDisabled()
    );
  });

  it('enables and removes an available ACP provider without changing the adapter', async () => {
    const user = userEvent.setup();
    const onConfigured = vi.fn();
    const acpProvider: ProviderDetails = {
      ...oauthProvider,
      name: 'codex-acp',
      is_configured: false,
      uses_acp: true,
      metadata: {
        ...oauthProvider.metadata,
        name: 'codex-acp',
        config_keys: [],
        setup_steps: ['Install Codex ACP'],
      },
    };
    vi.mocked(acpRefreshProviderDetails).mockResolvedValue({
      provider: acpProvider,
      connectionChecked: true,
      readinessError: null,
    });
    const configuredProvider = {
      ...acpProvider,
      is_configured: true,
      models: [{ id: 'gpt-5', name: 'GPT-5', recommended: false }],
    };
    let finishEnable: ((provider: ProviderDetails) => void) | undefined;
    vi.mocked(acpEnableProvider).mockImplementation(
      () =>
        new Promise((resolve) => {
          finishEnable = resolve;
        })
    );

    const view = render(
      <ProviderConfigurationModal
        provider={acpProvider}
        onClose={vi.fn()}
        onConfigured={onConfigured}
      />,
      { wrapper: IntlTestWrapper }
    );

    await user.click(await screen.findByRole('button', { name: 'Choose model' }));
    expect(acpEnableProvider).toHaveBeenCalledWith('codex-acp', expect.any(globalThis.AbortSignal));
    expect(onConfigured).not.toHaveBeenCalled();

    finishEnable?.(configuredProvider);
    await waitFor(() =>
      expect(onConfigured).toHaveBeenCalledWith(
        expect.objectContaining({
          name: 'codex-acp',
          is_configured: true,
          models: [{ id: 'gpt-5', name: 'GPT-5', recommended: false }],
        })
      )
    );

    view.unmount();
    vi.mocked(acpRefreshProviderDetails).mockResolvedValue({
      provider: { ...acpProvider, is_configured: true },
      connectionChecked: true,
      readinessError: null,
    });
    render(
      <ProviderConfigurationModal
        provider={{ ...acpProvider, is_configured: true }}
        onClose={vi.fn()}
        onConfigured={onConfigured}
      />,
      { wrapper: IntlTestWrapper }
    );
    expect(await screen.findByRole('button', { name: 'Remove Configuration' })).toBeInTheDocument();
  });
});
