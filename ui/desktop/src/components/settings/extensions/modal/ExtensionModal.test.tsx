import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, type RenderOptions, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import ExtensionModal from './ExtensionModal';
import { ExtensionFormData } from '../utils';
import { IntlTestWrapper } from '../../../../i18n/test-utils';
import { acpUpsertConfig } from '../../../../acp/config';

vi.mock('../../../../acp/config', async () => {
  const actual =
    await vi.importActual<typeof import('../../../../acp/config')>('../../../../acp/config');
  return {
    ...actual,
    acpUpsertConfig: vi.fn().mockResolvedValue(undefined),
  };
});

const mockedUpsertConfig = vi.mocked(acpUpsertConfig);

const { testConnection } = vi.hoisted(() => ({ testConnection: vi.fn() }));
vi.mock('../../../../acp/acpConnection', () => ({
  getAcpClient: () => ({ goose: { configExtensionsTest_unstable: testConnection } }),
}));

const renderWithIntl = (ui: React.ReactElement, options?: RenderOptions) =>
  render(ui, { wrapper: IntlTestWrapper, ...options });

describe('ExtensionModal', () => {
  describe('Test connection', () => {
    const saved: ExtensionFormData = {
      configKey: 'fixture',
      name: 'Fixture',
      type: 'stdio',
      cmd: 'fixture --stdio',
      description: '',
      enabled: false,
      headers: [],
      envVars: [{ key: 'SAVED', value: '••••••••', isEdited: false }],
    };

    function open(data: ExtensionFormData = saved) {
      const onSubmit = vi.fn();
      const onClose = vi.fn();
      renderWithIntl(
        <ExtensionModal
          title="Edit Extension"
          initialData={data}
          onClose={onClose}
          onSubmit={onSubmit}
          submitLabel="Save"
          modalType="edit"
        />
      );
      return { onSubmit, onClose };
    }

    beforeEach(() => {
      vi.clearAllMocks();
    });

    it('shows an inherited timeout and only sends an explicit override while set', async () => {
      const user = userEvent.setup();
      open();
      const input = screen.getByPlaceholderText('Use default timeout');
      const testButton = screen.getByRole('button', { name: 'Test connection' });
      testConnection.mockResolvedValue({ status: 'connected', protocolVersion: '2025-11-25' });

      expect(input).toHaveValue('');
      await user.click(testButton);
      expect(testConnection.mock.lastCall![0].extension.timeout).toBeUndefined();

      await user.type(input, '42');
      await user.click(testButton);
      expect(testConnection.mock.lastCall![0].extension.timeout).toBe(42);

      await user.clear(input);
      await user.click(testButton);
      expect(testConnection.mock.lastCall![0].extension.timeout).toBeUndefined();
    });

    it('tests a pending draft and a stored secret reference without saving or closing', async () => {
      const user = userEvent.setup();
      const { onSubmit, onClose } = open();
      testConnection.mockResolvedValueOnce({ status: 'connected', protocolVersion: '2025-11-25' });
      const pendingKey = screen.getAllByPlaceholderText('Variable name').at(-1)!;
      await user.type(pendingKey, 'D RAFT');
      expect(screen.getByRole('button', { name: 'Test connection' })).toBeDisabled();
      await user.type(screen.getAllByPlaceholderText('Value').at(-1)!, 'temporary');
      expect(screen.getByRole('button', { name: 'Test connection' })).toBeDisabled();
      await user.clear(pendingKey);
      await user.type(pendingKey, 'DRAFT');
      await user.click(screen.getByRole('button', { name: 'Test connection' }));
      expect(await screen.findByText('Connection successful (MCP 2025-11-25)')).toBeVisible();
      expect(testConnection).toHaveBeenCalledWith({
        extension: expect.objectContaining({
          server: { name: 'Fixture', command: 'fixture', args: ['--stdio'], env: [] },
          envKeys: ['SAVED', 'DRAFT'],
        }),
        envOverrides: { DRAFT: 'temporary' },
        configKey: 'fixture',
      });
      expect(mockedUpsertConfig).not.toHaveBeenCalled();
      expect(onSubmit).not.toHaveBeenCalled();
      expect(onClose).not.toHaveBeenCalled();
    });

    it('hides stale results after editing an endpoint and can copy the current failure', async () => {
      const user = userEvent.setup();
      open({ ...saved, type: 'streamable_http', endpoint: 'http://localhost/mcp', envVars: [] });
      let finishHandshake!: () => void;
      testConnection.mockReturnValueOnce(
        new Promise((resolve) => {
          finishHandshake = () => resolve({ status: 'connected', protocolVersion: '2025-11-25' });
        })
      );
      const testButton = screen.getByRole('button', { name: 'Test connection' });
      await user.click(testButton);
      expect(testButton).toBeDisabled();
      await user.type(screen.getByPlaceholderText('Enter endpoint URL...'), '/new');
      testConnection.mockResolvedValueOnce({ status: 'signInRequired' });
      await user.click(testButton);
      await act(finishHandshake);
      expect(await screen.findByText('Sign-in required')).toBeVisible();
      expect(screen.queryByText(/Connection successful/)).not.toBeInTheDocument();
      testConnection.mockResolvedValueOnce({ status: 'failed', message: 'HTTP 503' });
      await user.click(testButton);
      await user.click(await screen.findByRole('button', { name: 'Copy error' }));
      expect(await navigator.clipboard.readText()).toBe('HTTP 503');
      expect(screen.queryByText('Sign-in required')).not.toBeInTheDocument();
    });
  });

  it('does not show unsaved changes dialog when closing without modifications', async () => {
    const user = userEvent.setup();
    const mockOnSubmit = vi.fn();
    const mockOnClose = vi.fn();

    const initialData: ExtensionFormData = {
      name: 'Existing Extension',
      description: 'An existing extension',
      type: 'stdio',
      cmd: 'npx some-mcp-server',
      endpoint: '',
      enabled: true,
      timeout: 300,
      envVars: [
        { key: 'API_KEY', value: '••••••••', isEdited: false },
        { key: 'OTHER_VAR', value: '••••••••', isEdited: false },
      ],
      headers: [],
    };

    renderWithIntl(
      <ExtensionModal
        title="Edit Extension"
        initialData={initialData}
        onClose={mockOnClose}
        onSubmit={mockOnSubmit}
        submitLabel="Save"
        modalType="edit"
      />
    );

    const cancelButton = screen.getByRole('button', { name: 'Cancel' });
    await user.click(cancelButton);

    expect(mockOnClose).toHaveBeenCalled();

    expect(screen.queryByText('Unsaved Changes')).not.toBeInTheDocument();
  });

  it('shows unsaved changes dialog when name is modified', async () => {
    const user = userEvent.setup();
    const mockOnSubmit = vi.fn();
    const mockOnClose = vi.fn();

    const initialData: ExtensionFormData = {
      name: 'Original Name',
      description: 'An existing extension',
      type: 'stdio',
      cmd: 'npx some-mcp-server',
      endpoint: '',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
    };

    renderWithIntl(
      <ExtensionModal
        title="Edit Extension"
        initialData={initialData}
        onClose={mockOnClose}
        onSubmit={mockOnSubmit}
        submitLabel="Save"
        modalType="edit"
      />
    );

    const nameInput = screen.getByPlaceholderText('Enter extension name...');
    await user.clear(nameInput);
    await user.type(nameInput, 'New Name');

    const cancelButton = screen.getByRole('button', { name: 'Cancel' });
    await user.click(cancelButton);

    expect(screen.getByText('Unsaved Changes')).toBeInTheDocument();
    expect(mockOnClose).not.toHaveBeenCalled();
  });

  it('shows unsaved changes dialog when description is modified', async () => {
    const user = userEvent.setup();
    const mockOnSubmit = vi.fn();
    const mockOnClose = vi.fn();

    const initialData: ExtensionFormData = {
      name: 'Test Extension',
      description: 'Original description',
      type: 'stdio',
      cmd: 'npx some-mcp-server',
      endpoint: '',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
    };

    renderWithIntl(
      <ExtensionModal
        title="Edit Extension"
        initialData={initialData}
        onClose={mockOnClose}
        onSubmit={mockOnSubmit}
        submitLabel="Save"
        modalType="edit"
      />
    );

    const descriptionInput = screen.getByPlaceholderText('Optional description...');
    await user.clear(descriptionInput);
    await user.type(descriptionInput, 'New description');

    const cancelButton = screen.getByRole('button', { name: 'Cancel' });
    await user.click(cancelButton);

    expect(screen.getByText('Unsaved Changes')).toBeInTheDocument();
    expect(mockOnClose).not.toHaveBeenCalled();
  });

  it('shows unsaved changes dialog when timeout is modified', async () => {
    const user = userEvent.setup();
    const mockOnSubmit = vi.fn();
    const mockOnClose = vi.fn();

    const initialData: ExtensionFormData = {
      name: 'Test Extension',
      description: 'An extension',
      type: 'stdio',
      cmd: 'npx some-mcp-server',
      endpoint: '',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
    };

    renderWithIntl(
      <ExtensionModal
        title="Edit Extension"
        initialData={initialData}
        onClose={mockOnClose}
        onSubmit={mockOnSubmit}
        submitLabel="Save"
        modalType="edit"
      />
    );

    const timeoutInput = screen.getByDisplayValue('300');
    await user.clear(timeoutInput);
    await user.type(timeoutInput, '600');

    const cancelButton = screen.getByRole('button', { name: 'Cancel' });
    await user.click(cancelButton);

    expect(screen.getByText('Unsaved Changes')).toBeInTheDocument();
    expect(mockOnClose).not.toHaveBeenCalled();
  });

  it('creates a http_streamable extension', async () => {
    const user = userEvent.setup();
    const mockOnSubmit = vi.fn();
    const mockOnClose = vi.fn();

    const initialData: ExtensionFormData = {
      name: '',
      description: '',
      type: 'stdio', // Default type
      cmd: '',
      endpoint: '',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
    };

    renderWithIntl(
      <ExtensionModal
        title="Add custom extension"
        initialData={initialData}
        onClose={mockOnClose}
        onSubmit={mockOnSubmit}
        submitLabel="Add Extension"
        modalType="add"
      />
    );

    const nameInput = screen.getByPlaceholderText('Enter extension name...');
    const submitButton = screen.getByTestId('extension-submit-btn');

    await user.type(nameInput, 'Test MCP');

    const typeSelect = screen.getByRole('combobox');
    await user.click(typeSelect);

    const httpOption = screen.getByText('Streamable HTTP');
    await user.click(httpOption);

    await waitFor(() => {
      expect(screen.getByText('Request Headers')).toBeInTheDocument();
    });

    const endpointInput = screen.getByPlaceholderText('Enter endpoint URL...');
    await user.type(endpointInput, 'https://foo.bar.com/mcp/');

    const descriptionInput = screen.getByPlaceholderText('Optional description...');
    await user.type(descriptionInput, 'Test MCP extension');

    const headerNameInput = screen.getByPlaceholderText('Header name');
    const headerValueInput = screen
      .getAllByPlaceholderText('Value')
      .find(
        (input) =>
          input.closest('div')?.textContent?.includes('Request Headers') ||
          input.parentElement?.parentElement?.textContent?.includes('Request Headers')
      );

    await user.type(headerNameInput, 'Authorization');
    if (headerValueInput) {
      await user.type(headerValueInput, 'Bearer abc123');
    }

    await user.click(submitButton);

    await waitFor(() => {
      expect(mockOnSubmit).toHaveBeenCalled();
    });

    const submittedData = mockOnSubmit.mock.calls[0][0];

    expect(submittedData.name).toBe('Test MCP');
    expect(submittedData.type).toBe('streamable_http');
    expect(submittedData.endpoint).toBe('https://foo.bar.com/mcp/');
    expect(submittedData.description).toBe('Test MCP extension');
    expect(submittedData.timeout).toBe(300);
    expect(submittedData.headers).toHaveLength(1);
    expect(submittedData.headers).toEqual([
      { key: 'Authorization', value: 'Bearer abc123', isEdited: true },
    ]);
  });

  describe('pending env var capture (fix for #8969)', () => {
    beforeEach(() => {
      mockedUpsertConfig.mockClear();
      mockedUpsertConfig.mockResolvedValue(undefined);
    });

    const emptyInitialData: ExtensionFormData = {
      name: '',
      description: '',
      type: 'stdio',
      cmd: '',
      endpoint: '',
      enabled: true,
      timeout: 300,
      envVars: [],
      headers: [],
    };

    // Returns the env-var key+value inputs (scoped to the "Environment Variables" section,
    // disambiguated from the header inputs which share the "Value" placeholder).
    function getEnvVarInputs() {
      const envVarKeyInput = screen.getByPlaceholderText('Variable name');
      const envVarValueInput = screen
        .getAllByPlaceholderText('Value')
        .find((input) =>
          input.parentElement?.parentElement?.parentElement?.textContent?.includes(
            'Environment Variables'
          )
        );
      return { envVarKeyInput, envVarValueInput };
    }

    it('captures a pending env var typed but not "+ Added" when Submit is clicked', async () => {
      const user = userEvent.setup();
      const mockOnSubmit = vi.fn();
      const mockOnClose = vi.fn();

      renderWithIntl(
        <ExtensionModal
          title="Add custom extension"
          initialData={emptyInitialData}
          onClose={mockOnClose}
          onSubmit={mockOnSubmit}
          submitLabel="Add Extension"
          modalType="add"
        />
      );

      await user.type(screen.getByPlaceholderText('Enter extension name...'), 'WooMCP');
      await user.type(
        screen.getByPlaceholderText(/^e\.g\. npx/),
        'npx -y @automattic/mcp-wordpress-remote@latest'
      );

      const { envVarKeyInput, envVarValueInput } = getEnvVarInputs();
      await user.type(envVarKeyInput, 'JWT_TOKEN');
      if (envVarValueInput) {
        await user.type(envVarValueInput, 'my_very_long_token');
      }

      // Note: intentionally NOT clicking the "+ Add" button — this is the #8969 repro.
      await user.click(screen.getByTestId('extension-submit-btn'));

      await waitFor(() => {
        expect(mockOnSubmit).toHaveBeenCalled();
      });

      expect(mockedUpsertConfig).toHaveBeenCalledWith('JWT_TOKEN', 'my_very_long_token', true);

      const submittedData = mockOnSubmit.mock.calls[0][0];
      expect(submittedData.envVars).toEqual(
        expect.arrayContaining([
          expect.objectContaining({
            key: 'JWT_TOKEN',
            value: 'my_very_long_token',
            isEdited: true,
          }),
        ])
      );
    });

    it('does not capture a pending env var when only the key is filled', async () => {
      const user = userEvent.setup();
      const mockOnSubmit = vi.fn();
      const mockOnClose = vi.fn();

      renderWithIntl(
        <ExtensionModal
          title="Add custom extension"
          initialData={emptyInitialData}
          onClose={mockOnClose}
          onSubmit={mockOnSubmit}
          submitLabel="Add Extension"
          modalType="add"
        />
      );

      await user.type(screen.getByPlaceholderText('Enter extension name...'), 'WooMCP');
      await user.type(screen.getByPlaceholderText(/^e\.g\. npx/), 'npx -y something');

      const { envVarKeyInput } = getEnvVarInputs();
      await user.type(envVarKeyInput, 'LONELY_KEY');
      // Intentionally leaving the value field empty.

      await user.click(screen.getByTestId('extension-submit-btn'));

      await waitFor(() => {
        expect(mockOnSubmit).toHaveBeenCalled();
      });

      expect(mockedUpsertConfig).not.toHaveBeenCalledWith(
        'LONELY_KEY',
        expect.anything(),
        expect.anything()
      );

      const submittedData = mockOnSubmit.mock.calls[0][0];
      expect(submittedData.envVars).not.toEqual(
        expect.arrayContaining([expect.objectContaining({ key: 'LONELY_KEY' })])
      );
    });
  });
});
