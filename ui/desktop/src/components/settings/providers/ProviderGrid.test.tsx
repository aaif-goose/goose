import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import type { ProviderDetails } from '../../../types/providers';
import ProviderGrid from './ProviderGrid';

const provider = (name: string, displayName: string, overrides = {}): ProviderDetails => ({
  name,
  is_configured: false,
  is_available: false,
  visible_in_setup: true,
  deprecated: false,
  provider_type: 'Builtin',
  featured: false,
  uses_acp: false,
  metadata: {
    name,
    display_name: displayName,
    description: '',
    model_doc_link: '',
    config_keys: [],
  },
  ...overrides,
});

const acp = vi.hoisted(() => ({
  acpListCatalogProviderDetails: vi.fn(),
  acpGetProviderDetails: vi.fn(),
  acpGetCustomProvider: vi.fn(),
  acpAuthenticateProvider: vi.fn(),
  acpUpdateCustomProviderFromRequest: vi.fn(),
}));

vi.mock('../../../acp/providers', () => acp);
vi.mock('../../ModelAndProviderContext', () => ({
  useModelAndProvider: () => ({ getCurrentModelAndProvider: vi.fn() }),
}));
vi.mock('./modal/ProviderConfigurationModal', () => ({
  default: ({ provider }: { provider: ProviderDetails }) => (
    <div>
      Configuring {provider.name} with {provider.metadata.config_keys.length} key
    </div>
  ),
}));
vi.mock('../models/subcomponents/SwitchModelModal', () => ({ SwitchModelModal: () => null }));

describe('ProviderGrid', () => {
  it('lists featured and configured providers and finds the rest, catalog included, through search', async () => {
    const acme = provider('catalog_acme', 'Acme AI', { provider_type: 'Catalog' });
    const alreadySetUp = provider('catalog_zenith', 'Zenith AI', { provider_type: 'Catalog' });
    acp.acpListCatalogProviderDetails.mockResolvedValue([acme, alreadySetUp]);
    acp.acpGetProviderDetails.mockResolvedValue({
      ...acme,
      metadata: {
        ...acme.metadata,
        config_keys: [
          { name: 'CATALOG_ACME_API_KEY', required: true, secret: true, oauth_flow: false },
        ],
      },
    });
    const user = userEvent.setup();
    render(
      <ProviderGrid
        providers={[
          provider('openai', 'OpenAI', { featured: true }),
          provider('fairway', 'Fairway AI'),
          { ...alreadySetUp, is_configured: true },
        ]}
        isOnboarding={false}
        refreshProviders={vi.fn()}
        setView={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    await vi.waitFor(() => expect(acp.acpListCatalogProviderDetails).toHaveBeenCalled());
    expect(screen.getByTestId('provider-card-openai')).toBeInTheDocument();
    expect(screen.getByTestId('provider-card-catalog_zenith')).toBeInTheDocument();
    expect(screen.queryByTestId('provider-card-fairway')).not.toBeInTheDocument();
    expect(screen.queryByTestId('provider-card-catalog_acme')).not.toBeInTheDocument();

    await user.type(screen.getByTestId('provider-search-input'), 'ai');
    expect(screen.getByTestId('provider-card-openai')).toBeInTheDocument();
    expect(screen.getByTestId('provider-card-fairway')).toBeInTheDocument();
    expect(screen.getAllByTestId('provider-card-catalog_zenith')).toHaveLength(1);

    await user.click(await screen.findByTestId('provider-card-catalog_acme'));
    expect(await screen.findByText('Configuring catalog_acme with 1 key')).toBeInTheDocument();
    expect(acp.acpGetProviderDetails).toHaveBeenCalledWith('catalog_acme');
  });

  it('signs a custom provider in from its form when it uses OpenID Connect', async () => {
    acp.acpListCatalogProviderDetails.mockResolvedValue([]);
    acp.acpGetCustomProvider.mockResolvedValue({
      provider: {
        engine: 'openai',
        displayName: 'Gateway',
        apiUrl: 'https://gateway.example.com/v1',
        models: ['model-a'],
        supportsStreaming: true,
        requiresAuth: true,
        toolshim: false,
      },
      editable: true,
    });
    acp.acpAuthenticateProvider.mockResolvedValue(undefined);
    const gateway = provider('custom_gateway', 'Gateway', { provider_type: 'Custom' });
    gateway.metadata.config_keys = [
      { name: 'CUSTOM_GATEWAY_OAUTH_TOKEN', required: true, secret: true, oauth_flow: true },
    ];
    const refreshProviders = vi.fn();
    const user = userEvent.setup();
    render(
      <ProviderGrid
        providers={[gateway]}
        isOnboarding={false}
        refreshProviders={refreshProviders}
        setView={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    await user.type(screen.getByTestId('provider-search-input'), 'gateway');
    await user.click(await screen.findByTestId('provider-card-custom_gateway'));
    await user.click(await screen.findByRole('button', { name: 'Sign in' }));

    expect(acp.acpAuthenticateProvider).toHaveBeenCalledWith('custom_gateway');
    await vi.waitFor(() => expect(refreshProviders).toHaveBeenCalled());
  });

  it('saves the edits in the form before it signs in', async () => {
    acp.acpListCatalogProviderDetails.mockResolvedValue([]);
    acp.acpGetCustomProvider.mockResolvedValue({
      provider: {
        engine: 'openai',
        displayName: 'Gateway',
        apiUrl: 'https://gateway.example.com/v1',
        models: ['model-a'],
        supportsStreaming: true,
        requiresAuth: true,
        toolshim: false,
      },
      editable: true,
    });
    acp.acpUpdateCustomProviderFromRequest.mockReset().mockResolvedValue(undefined);
    acp.acpAuthenticateProvider.mockReset().mockResolvedValue(undefined);
    const gateway = provider('custom_gateway', 'Gateway', { provider_type: 'Custom' });
    gateway.metadata.config_keys = [
      { name: 'CUSTOM_GATEWAY_OAUTH_TOKEN', required: true, secret: true, oauth_flow: true },
    ];
    const user = userEvent.setup();
    render(
      <ProviderGrid
        providers={[gateway]}
        isOnboarding={false}
        refreshProviders={vi.fn()}
        setView={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    await user.type(screen.getByTestId('provider-search-input'), 'gateway');
    await user.click(await screen.findByTestId('provider-card-custom_gateway'));
    await screen.findByRole('button', { name: 'Sign in' });
    const apiUrl = document.getElementById('api-url') as HTMLInputElement;
    await user.clear(apiUrl);
    await user.type(apiUrl, 'https://new-gateway.example.com/v1');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));

    await vi.waitFor(() =>
      expect(acp.acpAuthenticateProvider).toHaveBeenCalledWith('custom_gateway')
    );
    expect(acp.acpUpdateCustomProviderFromRequest).toHaveBeenCalledWith(
      'custom_gateway',
      expect.objectContaining({ api_url: 'https://new-gateway.example.com/v1' })
    );
    expect(acp.acpUpdateCustomProviderFromRequest.mock.invocationCallOrder[0]).toBeLessThan(
      acp.acpAuthenticateProvider.mock.invocationCallOrder[0]
    );
  });

  it('signs in without saving when the form was not edited', async () => {
    acp.acpListCatalogProviderDetails.mockResolvedValue([]);
    acp.acpGetCustomProvider.mockResolvedValue({
      provider: {
        engine: 'openai',
        displayName: 'Gateway',
        apiUrl: '${GATEWAY_HOST}/v1',
        models: [],
        supportsStreaming: true,
        requiresAuth: true,
        toolshim: false,
      },
      editable: true,
    });
    acp.acpUpdateCustomProviderFromRequest.mockReset().mockResolvedValue(undefined);
    acp.acpAuthenticateProvider.mockReset().mockResolvedValue(undefined);
    const gateway = provider('custom_gateway', 'Gateway', { provider_type: 'Custom' });
    gateway.metadata.config_keys = [
      { name: 'CUSTOM_GATEWAY_OAUTH_TOKEN', required: true, secret: true, oauth_flow: true },
    ];
    const user = userEvent.setup();
    render(
      <ProviderGrid
        providers={[gateway]}
        isOnboarding={false}
        refreshProviders={vi.fn()}
        setView={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    await user.type(screen.getByTestId('provider-search-input'), 'gateway');
    await user.click(await screen.findByTestId('provider-card-custom_gateway'));
    await user.click(await screen.findByRole('button', { name: 'Sign in' }));

    await vi.waitFor(() =>
      expect(acp.acpAuthenticateProvider).toHaveBeenCalledWith('custom_gateway')
    );
    expect(acp.acpUpdateCustomProviderFromRequest).not.toHaveBeenCalled();
  });

  it('leaves the form of another provider open when an earlier sign-in finishes', async () => {
    acp.acpListCatalogProviderDetails.mockResolvedValue([]);
    acp.acpGetCustomProvider.mockResolvedValue({
      provider: {
        engine: 'openai',
        displayName: 'Gateway',
        apiUrl: 'https://gateway.example.com/v1',
        models: ['model-a'],
        supportsStreaming: true,
        requiresAuth: true,
        toolshim: false,
      },
      editable: true,
    });
    let finishSignIn = () => {};
    acp.acpAuthenticateProvider.mockImplementation(
      () => new Promise<void>((resolve) => (finishSignIn = resolve))
    );
    const oidcProvider = (name: string, displayName: string) => {
      const custom = provider(name, displayName, { provider_type: 'Custom' });
      custom.metadata.config_keys = [
        {
          name: `${name.toUpperCase()}_OAUTH_TOKEN`,
          required: true,
          secret: true,
          oauth_flow: true,
        },
      ];
      return custom;
    };
    const user = userEvent.setup();
    render(
      <ProviderGrid
        providers={[
          oidcProvider('custom_first', 'First gateway'),
          oidcProvider('custom_second', 'Second gateway'),
        ]}
        isOnboarding={false}
        refreshProviders={vi.fn()}
        setView={vi.fn()}
      />,
      { wrapper: IntlTestWrapper }
    );

    await user.type(screen.getByTestId('provider-search-input'), 'gateway');
    await user.click(await screen.findByTestId('provider-card-custom_first'));
    await user.click(await screen.findByRole('button', { name: 'Sign in' }));
    await user.keyboard('{Escape}');
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    await user.click(await screen.findByTestId('provider-card-custom_second'));
    await screen.findByRole('dialog');
    finishSignIn();
    await new Promise((resolve) => setTimeout(resolve, 50));

    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
});
