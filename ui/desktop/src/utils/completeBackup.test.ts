import { createIntl } from 'react-intl';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { saveCompleteBackup } from './completeBackup';

describe('complete backups', () => {
  const intl = createIntl({ locale: 'en' });
  const showMessageBox = vi.fn();
  const showSaveDialog = vi.fn();
  const writeFile = vi.fn();
  const readBackup = vi.fn();

  beforeEach(() => {
    vi.resetAllMocks();
    Object.assign(window.electron, { showMessageBox, showSaveDialog, writeFile });
    readBackup.mockResolvedValue('inert credentials');
    writeFile.mockResolvedValue(true);
  });

  it('does not request credentials when consent is declined', async () => {
    showMessageBox.mockResolvedValue({ response: 0 });
    await expect(saveCompleteBackup(intl, 'session-backup.json', readBackup)).resolves.toBe(false);
    expect(showMessageBox).toHaveBeenCalledWith(
      expect.objectContaining({ defaultId: 0, cancelId: 0 })
    );
    expect(showSaveDialog).not.toHaveBeenCalled();
    expect(readBackup).not.toHaveBeenCalled();
  });

  it('does not request credentials when the save dialog is cancelled', async () => {
    showMessageBox.mockResolvedValue({ response: 1 });
    showSaveDialog.mockResolvedValue({ canceled: true });
    await expect(saveCompleteBackup(intl, 'recipe-backup.yaml', readBackup)).resolves.toBe(false);
    expect(readBackup).not.toHaveBeenCalled();
  });

  it('writes a private file after consent and file selection', async () => {
    showMessageBox.mockResolvedValue({ response: 1 });
    showSaveDialog.mockResolvedValue({ canceled: false, filePath: '/tmp/recipe-backup.yaml' });
    await expect(saveCompleteBackup(intl, 'recipe-backup.yaml', readBackup)).resolves.toBe(true);
    expect(writeFile).toHaveBeenCalledWith('/tmp/recipe-backup.yaml', 'inert credentials', true);
  });
});
