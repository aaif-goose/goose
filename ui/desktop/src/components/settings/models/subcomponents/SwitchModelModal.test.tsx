import React from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { SwitchModelModal } from './SwitchModelModal';

const mocks = vi.hoisted(() => ({
  currentModel: 'claude-sonnet',
  currentProvider: 'claude-acp',
  configOptions: [] as Array<{
    id: string;
    name: string;
    category?: string;
    type: 'select';
    currentValue: string;
    options: Array<{ value: string; name: string }>;
  }>,
  reasoning: false,
  savedEffort: 'max' as string | null,
  intl: {
    formatMessage: (message: { defaultMessage: string }) => message.defaultMessage,
  },
  changeModel: vi.fn(),
  listProviderDetails: vi.fn(),
  fetchModelsForProviders: vi.fn(),
}));

vi.mock('../../../ModelAndProviderContext', () => ({
  useModelAndProvider: () => ({
    currentModel: mocks.currentModel,
    currentProvider: mocks.currentProvider,
    changeModel: mocks.changeModel,
  }),
}));

vi.mock('../../../../acp/chatSessionStore', () => ({
  useAcpChatSessionSnapshot: () => ({
    session: { acp_config_options: mocks.configOptions },
  }),
}));

vi.mock('../../../../acp/providers', () => ({
  acpListProviderDetails: mocks.listProviderDetails,
  acpReadThinkingEffort: vi.fn().mockImplementation(async () => mocks.savedEffort),
  acpSaveThinkingEffort: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('../../../../i18n', () => ({
  defineMessages: (messages: Record<string, unknown>) => messages,
  useIntl: () => mocks.intl,
}));

vi.mock('../../../ui/dialog', () => ({
  Dialog: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  DialogContent: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  DialogDescription: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  DialogFooter: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  DialogHeader: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  DialogTitle: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

vi.mock('../../../ui/button', () => ({
  Button: ({ children, ...props }: React.ButtonHTMLAttributes<HTMLButtonElement>) => (
    <button {...props}>{children}</button>
  ),
}));

vi.mock('../../../ui/input', () => ({
  Input: (props: React.InputHTMLAttributes<HTMLInputElement>) => <input {...props} />,
}));

vi.mock('../modelInterface', () => ({
  getProviderMetadata: vi.fn().mockResolvedValue({ display_name: 'Claude ACP' }),
  fetchModelReasoning: vi.fn().mockImplementation(async () => mocks.reasoning),
  fetchModelsForProviders: mocks.fetchModelsForProviders,
}));

vi.mock('../predefinedModelsUtils', () => ({
  getPredefinedModelsFromEnv: vi.fn().mockReturnValue([]),
  shouldShowPredefinedModels: vi.fn().mockReturnValue(false),
}));

type Option = {
  value: string;
  label: string;
  options?: Option[];
  isDisabled?: boolean;
};

vi.mock('../../../ui/Select', () => ({
  Select: ({
    options,
    value,
    onChange,
    placeholder,
  }: {
    options: Option[];
    value?: Option | null;
    onChange: (value: Option | null) => void;
    placeholder?: string;
  }) => {
    const values = options.flatMap((option) => option.options ?? [option]);
    return (
      <select
        aria-label={placeholder}
        value={value?.value ?? ''}
        onChange={(event) =>
          onChange(values.find((option) => option.value === event.target.value) ?? null)
        }
      >
        <option value="">{placeholder}</option>
        {values.map((option) => (
          <option key={option.value} value={option.value} disabled={option.isDisabled}>
            {option.label}
          </option>
        ))}
      </select>
    );
  },
}));

vi.mock('../../../../utils/analytics', () => ({ trackModelChanged: vi.fn() }));
vi.mock('../../../../utils/recentModels', () => ({ addToRecentModels: vi.fn((models) => models) }));

describe('SwitchModelModal ACP thinking effort', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.currentModel = 'claude-sonnet';
    mocks.currentProvider = 'claude-acp';
    mocks.reasoning = false;
    mocks.savedEffort = 'max';
    mocks.configOptions = [
      {
        id: 'effort',
        name: 'Reasoning effort',
        category: 'thought_level',
        type: 'select',
        currentValue: 'max',
        options: [
          { value: 'xhigh', name: 'Extra high' },
          { value: 'max', name: 'Maximum' },
        ],
      },
    ];
    mocks.changeModel.mockResolvedValue(true);
    const provider = {
      name: 'claude-acp',
      is_configured: true,
      metadata: { display_name: 'Claude ACP' },
      provider_type: 'Declarative',
    };
    mocks.listProviderDetails.mockResolvedValue([provider]);
    mocks.fetchModelsForProviders.mockResolvedValue([
      {
        provider,
        models: [{ name: 'claude-sonnet', reasoning: true }],
        error: null,
        warning: null,
      },
    ]);
    window.electron.getSetting = vi.fn().mockResolvedValue([]);
    window.electron.setSetting = vi.fn().mockResolvedValue(undefined);
  });

  it('shows the advertised label and sends the opaque effort value and option id', async () => {
    const onClose = vi.fn();
    render(
      <SwitchModelModal
        sessionId="session-1"
        sessionModel="claude-sonnet"
        sessionProvider="claude-acp"
        onClose={onClose}
        setView={vi.fn()}
      />
    );

    const effort = await screen.findByRole('combobox', { name: 'Select effort level' });
    expect(screen.getByRole('option', { name: 'Extra high' })).toBeInTheDocument();
    expect(screen.getByRole('option', { name: 'Maximum' })).toBeInTheDocument();
    fireEvent.change(effort, { target: { value: 'xhigh' } });
    fireEvent.click(screen.getByRole('button', { name: 'Select model' }));

    await waitFor(() => expect(mocks.changeModel).toHaveBeenCalledOnce());
    expect(mocks.changeModel).toHaveBeenCalledWith(
      'session-1',
      expect.objectContaining({ request_params: { thinking_effort: 'xhigh' } }),
      'effort'
    );
    expect(onClose).toHaveBeenCalledOnce();
  });

  it('replaces stale options when the active session advertises a new model list', async () => {
    const view = render(
      <SwitchModelModal
        sessionId="session-1"
        sessionModel="claude-sonnet"
        sessionProvider="claude-acp"
        onClose={vi.fn()}
        setView={vi.fn()}
      />
    );

    await screen.findByRole('option', { name: 'Maximum' });
    expect(screen.getByRole('combobox', { name: 'Select effort level' })).toHaveValue('max');
    mocks.configOptions = [
      {
        id: 'effort',
        name: 'Reasoning effort',
        category: 'thought_level',
        type: 'select',
        currentValue: 'xhigh',
        options: [{ value: 'xhigh', name: 'Extra high' }],
      },
    ];
    view.rerender(
      <SwitchModelModal
        sessionId="session-1"
        sessionModel="claude-sonnet"
        sessionProvider="claude-acp"
        onClose={vi.fn()}
        setView={vi.fn()}
      />
    );

    expect(await screen.findByRole('option', { name: 'Extra high' })).toBeInTheDocument();
    expect(screen.queryByRole('option', { name: 'Maximum' })).not.toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'Select effort level' })).toHaveValue('xhigh');
  });

  it('keeps the legacy effort choices when the active session advertises none', async () => {
    mocks.configOptions = [];
    mocks.reasoning = true;

    render(
      <SwitchModelModal
        sessionId="session-1"
        sessionModel="claude-sonnet"
        sessionProvider="claude-acp"
        onClose={vi.fn()}
        setView={vi.fn()}
      />
    );

    expect(await screen.findByRole('option', { name: /Max - No constraints/ })).toBeInTheDocument();
  });
});
