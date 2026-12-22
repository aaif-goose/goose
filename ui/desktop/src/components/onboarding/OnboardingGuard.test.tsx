import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../i18n/test-utils';
import { useAiProvider } from './AiProviderContext';
import OnboardingGuard from './OnboardingGuard';

const mocks = vi.hoisted(() => ({
  configuredProvider: null as string | null,
  currentProvider: null as string | null,
}));

vi.mock('../../acp/providers', () => ({
  acpReadDefaults: async () => ({ providerId: mocks.configuredProvider, modelId: null }),
  acpGetProviderDetails: vi.fn(),
  acpSaveDefaults: vi.fn(),
}));
vi.mock('../ConfigContext', () => ({ useConfig: () => ({ upsert: vi.fn() }) }));
vi.mock('../ModelAndProviderContext', () => ({
  modelAndProviderMessages: { selectModel: { id: 'x', defaultMessage: 'Select Model' } },
  useModelAndProvider: () => ({
    currentProvider: mocks.currentProvider,
    getFallbackModelAndProvider: async () => ({ provider: '', model: '' }),
    refreshCurrentModelAndProvider: async () => undefined,
  }),
}));
vi.mock('./ProviderSelector', () => ({ default: () => <div>Provider choices</div> }));

function Workbench() {
  const { missing, connect } = useAiProvider();
  return (
    <div>
      <p>Workbench, chat {missing ? 'off' : 'on'}</p>
      <button onClick={connect}>Connect</button>
    </div>
  );
}

const app = () => (
  <MemoryRouter>
    <OnboardingGuard>
      <Workbench />
    </OnboardingGuard>
  </MemoryRouter>
);
const renderApp = () => render(app(), { wrapper: IntlTestWrapper });
const openWithoutAi = async () =>
  userEvent.click(await screen.findByRole('button', { name: 'Open a matter without AI' }));

describe('OnboardingGuard without an AI provider', () => {
  beforeEach(() => {
    localStorage.clear();
    mocks.configuredProvider = null;
    mocks.currentProvider = null;
  });

  it('opens the workbench without a provider, and remembers it at the next start', async () => {
    const { unmount } = renderApp();
    await openWithoutAi();
    expect(await screen.findByText('Workbench, chat off')).toBeInTheDocument();

    unmount();
    renderApp();
    expect(await screen.findByText('Workbench, chat off')).toBeInTheDocument();
  });

  it('goes back to the provider choices', async () => {
    renderApp();
    await openWithoutAi();
    await userEvent.click(screen.getByRole('button', { name: 'Connect' }));
    expect(screen.getByText('Provider choices')).toBeInTheDocument();
  });

  it('turns the chat on when the provider comes from Settings', async () => {
    const { rerender } = renderApp();
    await openWithoutAi();
    mocks.currentProvider = 'anthropic';
    rerender(app());
    expect(screen.getByText('Workbench, chat on')).toBeInTheDocument();
  });

  it('opens the workbench with the chat when a provider is set', async () => {
    mocks.configuredProvider = 'anthropic';
    renderApp();
    expect(await screen.findByText('Workbench, chat on')).toBeInTheDocument();
  });
});
