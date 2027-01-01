import { describe, it, expect, vi, beforeEach } from 'vitest';
import {
  fireEvent,
  render,
  type RenderOptions,
  screen,
  waitFor,
  within,
} from '@testing-library/react';
import ModelsBottomBar from './ModelsBottomBar';
import { getProviderMetadata } from '../modelInterface';
import type { ProviderMetadata } from '../../../../types/providers';
import { IntlTestWrapper } from '../../../../i18n/test-utils';

const renderWithIntl = (ui: React.ReactElement, options?: RenderOptions) =>
  render(ui, { wrapper: IntlTestWrapper, ...options });

const providerMetadata = (name: string, displayName: string): ProviderMetadata => ({
  name,
  display_name: displayName,
  description: '',
  model_doc_link: '',
  config_keys: [],
});

const createDropdownRef = (): React.RefObject<HTMLDivElement> =>
  ({ current: document.createElement('div') }) as React.RefObject<HTMLDivElement>;

let mockCurrentModel: string | null = 'config-model';
let mockCurrentProvider: string | null = 'config-provider';
const mockGetProviders = vi.fn();
const mockOnModelChanged = vi.fn();
const mockPreventCloseAutoFocus = vi.fn();
const mockChangeModel = vi.fn();

vi.mock('../../../ModelAndProviderContext', () => ({
  useModelAndProvider: () => ({
    currentModel: mockCurrentModel,
    currentProvider: mockCurrentProvider,
    changeModel: mockChangeModel,
  }),
}));

vi.mock('../../../ConfigContext', () => ({
  useConfig: () => ({
    getProviders: mockGetProviders,
  }),
}));

vi.mock('../modelInterface', () => ({
  getProviderMetadata: vi.fn().mockResolvedValue({ display_name: 'Config Provider' }),
  fetchModelReasoning: vi.fn().mockResolvedValue(null),
}));

vi.mock('../predefinedModelsUtils', () => ({
  getModelDisplayName: (model: string) => `Display ${model}`,
}));

vi.mock('../../../../acp/providers', () => ({
  acpReadThinkingEffort: vi.fn().mockResolvedValue(null),
}));

vi.mock('../../../ui/dropdown-menu', () => ({
  DropdownMenu: ({
    children,
    open,
    onOpenChange,
  }: {
    children: React.ReactNode;
    open: boolean;
    onOpenChange: (open: boolean) => void;
  }) => (
    <div data-testid="model-menu" data-open={open}>
      <button onClick={() => onOpenChange(true)}>Open model menu</button>
      {children}
    </div>
  ),
  DropdownMenuTrigger: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  DropdownMenuContent: ({
    children,
    onCloseAutoFocus,
  }: {
    children: React.ReactNode;
    onCloseAutoFocus?: (event: Pick<Event, 'preventDefault'>) => void;
  }) => (
    <div>
      <button onClick={() => onCloseAutoFocus?.({ preventDefault: mockPreventCloseAutoFocus })}>
        Complete model menu close
      </button>
      {children}
    </div>
  ),
  DropdownMenuItem: ({
    children,
    onSelect,
    onClick,
  }: {
    children: React.ReactNode;
    onSelect?: () => void;
    onClick?: () => void;
  }) => <button onClick={onClick ?? onSelect}>{children}</button>,
  DropdownMenuSeparator: () => null,
}));

vi.mock('../subcomponents/SwitchModelModal', () => ({
  SwitchModelModal: () => <div data-testid="switch-model-modal" />,
}));

vi.mock('../../localInference/ModelSettingsPanel', () => ({
  ModelSettingsPanel: () => null,
}));

vi.mock('../../../ui/scroll-area', () => ({
  ScrollArea: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

describe('ModelsBottomBar', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockCurrentModel = 'config-model';
    mockCurrentProvider = 'config-provider';
    mockGetProviders.mockResolvedValue([]);
    mockChangeModel.mockResolvedValue(true);
    vi.mocked(window.electron.getSetting).mockResolvedValue(undefined);
  });

  it('shows a loading placeholder while the active session model is still loading', async () => {
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        onModelChanged={mockOnModelChanged}
        sessionLoaded={false}
        disabled={false}
      />
    );

    expect(screen.getByTestId('model-loading-state')).toHaveTextContent('Loading model...');
  });

  it('shows the active session model once the session has loaded', async () => {
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        sessionModel="session-model"
        sessionProvider="session-provider"
        onModelChanged={mockOnModelChanged}
        sessionLoaded={true}
        disabled={false}
      />
    );

    expect(screen.getByText('session-model')).toBeInTheDocument();
    expect(screen.queryByTestId('model-loading-state')).not.toBeInTheDocument();
  });

  it('shows the configured model when there is no active session', async () => {
    renderWithIntl(
      <ModelsBottomBar
        sessionId={null}
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        onModelChanged={mockOnModelChanged}
        disabled={false}
      />
    );

    expect(screen.getByText('config-model')).toBeInTheDocument();
    expect(screen.queryByTestId('model-loading-state')).not.toBeInTheDocument();
  });

  it('shows the provider before the model on the model button', () => {
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        sessionModel="session-model"
        sessionProvider="session-provider"
        onModelChanged={mockOnModelChanged}
        sessionLoaded={true}
        disabled={false}
      />
    );

    const label = screen.getByTitle('session-provider/session-model');
    expect(label).toHaveTextContent('session-provider/session-model');
  });

  it('shows the provider display name instead of its id once the metadata loads', async () => {
    vi.mocked(getProviderMetadata).mockResolvedValueOnce(
      providerMetadata('custom_my_router_upstream', 'My Router')
    );
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        sessionModel="session-model"
        sessionProvider="custom_my_router_upstream"
        onModelChanged={mockOnModelChanged}
        sessionLoaded={true}
        disabled={false}
      />
    );

    const label = await screen.findByTitle('My Router/session-model');
    expect(label).toHaveTextContent('My Router/session-model');
    expect(screen.queryByText(/custom_my_router_upstream/)).not.toBeInTheDocument();
  });

  it('does not show the previous provider name while the new provider metadata loads', async () => {
    vi.mocked(getProviderMetadata)
      .mockResolvedValueOnce(providerMetadata('first-provider', 'First Provider'))
      .mockReturnValueOnce(new Promise(() => {}));
    const props = {
      sessionId: 'session-123',
      dropdownRef: createDropdownRef(),
      setView: vi.fn(),
      sessionModel: 'session-model',
      onModelChanged: mockOnModelChanged,
      sessionLoaded: true,
      disabled: false,
    };
    const { rerender } = renderWithIntl(
      <ModelsBottomBar {...props} sessionProvider="first-provider" />
    );
    await screen.findByTitle('First Provider/session-model');

    rerender(<ModelsBottomBar {...props} sessionProvider="second-provider" />);

    expect(screen.getByTitle('second-provider/session-model')).toHaveTextContent(
      'second-provider/session-model'
    );
    expect(screen.getByText('Display session-model — second-provider')).toBeInTheDocument();
    expect(screen.queryByText(/First Provider/)).not.toBeInTheDocument();
  });

  it('keeps the provider and the model in separate isolated parts of the button', () => {
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        sessionModel="session-model"
        sessionProvider="session-provider"
        onModelChanged={mockOnModelChanged}
        sessionLoaded={true}
        disabled={false}
      />
    );

    const parts = screen.getByTitle('session-provider/session-model').querySelectorAll('bdi');
    expect([...parts].map((part) => [part.textContent, part.getAttribute('dir')])).toEqual([
      ['session-provider', 'auto'],
      ['session-model', 'auto'],
    ]);
  });

  it('shows the configured provider and model when there is no active session', () => {
    renderWithIntl(
      <ModelsBottomBar
        sessionId={null}
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        onModelChanged={mockOnModelChanged}
        disabled={false}
      />
    );

    expect(screen.getByTitle('config-provider/config-model')).toHaveTextContent(
      'config-provider/config-model'
    );
  });

  it('shows no provider before the select model placeholder', () => {
    mockCurrentModel = null;
    renderWithIntl(
      <ModelsBottomBar
        sessionId={null}
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        onModelChanged={mockOnModelChanged}
        disabled={false}
      />
    );

    expect(screen.getAllByText('Select Model').length).toBeGreaterThan(0);
    expect(screen.queryByText(/config-provider\//)).not.toBeInTheDocument();
  });

  it('opens model overlays after the menu closes with the appropriate focus behavior', () => {
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        sessionModel="local-model"
        sessionProvider="local"
        onModelChanged={mockOnModelChanged}
        sessionLoaded={true}
        disabled={false}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: 'Open model menu' }));
    expect(screen.getByTestId('model-menu')).toHaveAttribute('data-open', 'true');

    fireEvent.click(screen.getByRole('button', { name: 'Local Model Settings' }));
    expect(screen.getByTestId('model-menu')).toHaveAttribute('data-open', 'false');
    expect(
      screen.queryByRole('heading', { name: 'Local Model Settings — Display local-model' })
    ).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Complete model menu close' }));
    expect(
      screen.getByRole('heading', { name: 'Local Model Settings — Display local-model' })
    ).toBeInTheDocument();
    expect(mockPreventCloseAutoFocus).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: '×' }));
    fireEvent.click(screen.getByRole('button', { name: 'Open model menu' }));
    fireEvent.click(screen.getByRole('button', { name: 'Change Model' }));
    expect(screen.getByTestId('model-menu')).toHaveAttribute('data-open', 'false');
    expect(screen.queryByTestId('switch-model-modal')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Complete model menu close' }));
    expect(screen.getByTestId('switch-model-modal')).toBeInTheDocument();
    expect(mockPreventCloseAutoFocus).toHaveBeenCalledOnce();
  });

  it('isolates the current model alias from its provider', async () => {
    const model = 'نموذج تجريبي';
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        sessionModel={model}
        sessionProvider="session-provider"
        onModelChanged={mockOnModelChanged}
        sessionLoaded={true}
        disabled={false}
      />
    );

    const provider = await screen.findByText('Config Provider', { exact: true });
    const label = screen.getByTitle(`Display ${model}`);
    expect(label.tagName).toBe('BDI');
    expect(label).toHaveAttribute('dir', 'auto');
    expect(label).toHaveTextContent(`Display ${model}`);
    expect(provider.tagName).toBe('BDI');
    expect(provider).toHaveAttribute('dir', 'auto');
    expect(provider.parentElement).toHaveClass('flex-shrink-0');
    expect(label).not.toContainElement(provider);
  });

  it.each([
    ['ordinary', 'remote-model'],
    ['RTL', 'نموذج محلي'],
    ['bidi controls', 'demo-\u2067نموذج\u2069'],
    ['long', 'Example model ' + 'padding-'.repeat(80)],
  ])('keeps the provider separate and routes the raw %s recent model', async (_, model) => {
    vi.mocked(window.electron.getSetting).mockResolvedValue([
      { model, provider: 'recent-provider' },
    ]);
    renderWithIntl(
      <ModelsBottomBar
        sessionId="session-123"
        dropdownRef={createDropdownRef()}
        setView={vi.fn()}
        sessionModel="safe-model"
        sessionProvider="safe-provider"
        onModelChanged={mockOnModelChanged}
        sessionLoaded={true}
        disabled={false}
      />
    );

    const provider = await screen.findByText('recent-provider', { exact: true });
    const label = screen.getByTitle(`Display ${model}`);
    expect(label.tagName).toBe('BDI');
    expect(label).toHaveAttribute('dir', 'auto');
    expect(label).toHaveClass('min-w-0', 'truncate');
    expect(label).toHaveTextContent(`Display ${model}`);
    expect(provider.tagName).toBe('BDI');
    expect(provider).toHaveAttribute('dir', 'auto');
    expect(provider.parentElement).toHaveClass('flex-shrink-0');
    expect(provider.parentElement).not.toHaveClass('truncate');
    expect(label).not.toContainElement(provider);

    const item = provider.closest('button')!;
    expect(within(item).getByTitle(`Display ${model}`)).toBe(label);
    expect(item).toHaveAccessibleName(`Display ${model}— recent-provider`);
    fireEvent.click(item);
    await waitFor(() =>
      expect(mockChangeModel).toHaveBeenCalledWith('session-123', {
        name: model,
        provider: 'recent-provider',
      })
    );
    expect(mockOnModelChanged).toHaveBeenCalledWith({ model, provider: 'recent-provider' });
  });
});
