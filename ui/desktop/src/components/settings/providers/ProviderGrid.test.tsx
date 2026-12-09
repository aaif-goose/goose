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
    default_model: '',
    model_doc_link: '',
    config_keys: [],
    known_models: [],
  },
  ...overrides,
});

const acp = vi.hoisted(() => ({
  acpListCatalogProviderDetails: vi.fn(),
  acpGetProviderDetails: vi.fn(),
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
});
