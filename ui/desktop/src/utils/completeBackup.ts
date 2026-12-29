import type { IntlShape } from 'react-intl';
import { defineMessages } from '../i18n';

export const backupMessages = defineMessages({
  title: { id: 'artifactBackup.title', defaultMessage: 'Save complete backup' },
  warning: {
    id: 'artifactBackup.warning',
    defaultMessage:
      'This backup includes any literal extension credentials. Save it somewhere private.',
  },
  confirm: { id: 'artifactBackup.confirm', defaultMessage: 'Include credentials' },
  cancel: { id: 'artifactBackup.cancel', defaultMessage: 'Cancel' },
  saved: { id: 'artifactBackup.saved', defaultMessage: 'Complete backup saved' },
  failed: {
    id: 'artifactBackup.failed',
    defaultMessage: 'Could not save the backup. Choose a new file in a writable folder.',
  },
});

export async function saveCompleteBackup(
  intl: IntlShape,
  defaultPath: string,
  readBackup: () => Promise<string>
): Promise<boolean> {
  const title = intl.formatMessage(backupMessages.title);
  const { response } = await window.electron.showMessageBox({
    type: 'warning',
    title,
    message: intl.formatMessage(backupMessages.warning),
    buttons: [
      intl.formatMessage(backupMessages.cancel),
      intl.formatMessage(backupMessages.confirm),
    ],
    defaultId: 0,
    cancelId: 0,
  });
  if (response !== 1) return false;

  const { canceled, filePath } = await window.electron.showSaveDialog({ title, defaultPath });
  if (canceled || !filePath) return false;

  const content = await readBackup();
  if (!(await window.electron.writeFile(filePath, content, true))) {
    throw new Error(intl.formatMessage(backupMessages.failed));
  }
  return true;
}
