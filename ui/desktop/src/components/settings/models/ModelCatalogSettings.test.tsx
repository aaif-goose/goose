import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { IntlTestWrapper } from '../../../i18n/test-utils';
import ModelCatalogSettings from './ModelCatalogSettings';

const upsert = vi.fn();
const remove = vi.fn();
const getAcpConnectionInfo = vi.fn();
const selectModelCatalogFile = vi.fn();
const originalConnectionInfo = window.electron.getAcpConnectionInfo;
const originalSelectCatalogFile = window.electron.selectModelCatalogFile;
const catalogPath = '/tmp/team models.json';
let config: Record<string, unknown>;

vi.mock('../../ConfigContext', () => ({
  useConfig: () => ({ config, upsert, remove }),
}));

describe('ModelCatalogSettings', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    config = {};
    getAcpConnectionInfo.mockResolvedValue({ isManagedBackend: true });
    window.electron.getAcpConnectionInfo = getAcpConnectionInfo;
    window.electron.selectModelCatalogFile = selectModelCatalogFile;
  });

  afterEach(() => {
    window.electron.getAcpConnectionInfo = originalConnectionInfo;
    window.electron.selectModelCatalogFile = originalSelectCatalogFile;
  });

  it('saves the selected path as a shared configuration value', async () => {
    selectModelCatalogFile.mockResolvedValue(catalogPath);
    render(<ModelCatalogSettings />, { wrapper: IntlTestWrapper });

    fireEvent.click(await screen.findByRole('button', { name: 'Choose JSON File' }));

    await waitFor(() =>
      expect(upsert).toHaveBeenCalledWith('GOOSE_MODEL_CATALOG_PATH', catalogPath, false)
    );
  });

  it('keeps the saved path when the picker is cancelled and clears it on request', async () => {
    config = { GOOSE_MODEL_CATALOG_PATH: catalogPath };
    selectModelCatalogFile.mockResolvedValue(null);
    render(<ModelCatalogSettings />, { wrapper: IntlTestWrapper });

    const choose = await screen.findByRole('button', { name: 'Choose JSON File' });
    await act(async () => {
      fireEvent.click(choose);
    });
    expect(upsert).not.toHaveBeenCalled();
    expect(screen.getByText(catalogPath)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Clear' }));
    await waitFor(() => expect(remove).toHaveBeenCalledWith('GOOSE_MODEL_CATALOG_PATH', false));
  });

  it('keeps the local picker out of external backend windows', async () => {
    getAcpConnectionInfo.mockResolvedValue({ isManagedBackend: false });
    await act(async () => {
      render(<ModelCatalogSettings />, { wrapper: IntlTestWrapper });
    });

    expect(getAcpConnectionInfo).toHaveBeenCalled();
    expect(screen.queryByRole('button', { name: 'Choose JSON File' })).not.toBeInTheDocument();
  });
});
