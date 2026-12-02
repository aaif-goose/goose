import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { GooseExtensionEntry } from '@aaif/goose-acp-client';
import { getAcpClient } from '../../../acp/acpConnection';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import { ConfigProvider } from '../../ConfigContext';
import ExtensionsSection from './ExtensionsSection';

vi.mock('../../../acp/acpConnection', () => ({ getAcpClient: vi.fn() }));
vi.mock('../../../acp/config', () => ({ acpReadAllConfig: vi.fn().mockResolvedValue({}) }));
vi.mock('../../../acp/providers', () => ({
  acpListProviderDetails: vi.fn().mockResolvedValue([]),
}));
vi.mock('./bundled-extensions.json', () => ({ default: [] }));

function configured(configKey: string, name: string, command: string): GooseExtensionEntry {
  return {
    configKey,
    enabled: true,
    extension: {
      type: 'mcp',
      description: 'Test extension',
      timeout: 300,
      server: { name, command, args: [], env: [] },
    },
  };
}

function renderSettings() {
  return render(
    <ConfigProvider>
      <ExtensionsSection hideButtons searchTerm="" onModalClose={vi.fn()} />
    </ConfigProvider>,
    { wrapper: IntlTestWrapper }
  );
}

describe('configured extension identity in settings', () => {
  const add = vi.fn();
  const remove = vi.fn();
  let entries: GooseExtensionEntry[];

  beforeEach(() => {
    vi.clearAllMocks();
    entries = [
      configured('my-tool', 'My Tool', 'selected-tool'),
      configured('mytool', 'mytool', 'other-tool'),
    ];
    remove.mockImplementation(async ({ configKey }: { configKey: string }) => {
      entries = entries.filter((entry) => entry.configKey !== configKey);
    });
    vi.mocked(getAcpClient).mockResolvedValue({
      goose: {
        configExtensionsList_unstable: async () => ({ extensions: entries }),
        configExtensionsAdd_unstable: add,
        configExtensionsRemove_unstable: remove,
      },
    } as unknown as Awaited<ReturnType<typeof getAcpClient>>);
  });

  it('removes the selected entry after its draft name is changed to the neighbor name', async () => {
    const user = userEvent.setup();
    renderSettings();
    await user.click(await screen.findByRole('button', { name: 'Configure My Tool Extension' }));
    const name = screen.getByPlaceholderText('Enter extension name...');
    await user.clear(name);
    await user.type(name, 'mytool');
    await user.click(screen.getByRole('button', { name: 'Remove extension' }));
    expect(screen.getByRole('dialog', { name: /My Tool/ })).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Confirm removal' }));

    expect(remove).toHaveBeenCalledExactlyOnceWith({ configKey: 'my-tool' });
    await waitFor(() => expect(screen.queryByText('selected-tool')).not.toBeInTheDocument());
    expect(screen.getByText('other-tool')).toBeInTheDocument();
  });

  it('passes an empty storage key through an edit', async () => {
    entries = [configured('', 'Empty Key', 'selected-tool')];
    const user = userEvent.setup();
    renderSettings();
    await user.click(await screen.findByRole('button', { name: 'Configure Empty Key Extension' }));
    await user.click(screen.getByRole('button', { name: 'Save Changes' }));

    await waitFor(() =>
      expect(add).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ configKey: '' }))
    );
    expect(remove).not.toHaveBeenCalled();
  });
});
