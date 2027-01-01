import { useEffect, useState } from 'react';
import { defineMessages, useIntl } from '../../../i18n';
import { toastError } from '../../../toasts';
import { errorMessage } from '../../../utils/conversionUtils';
import { useConfig } from '../../ConfigContext';
import { Button } from '../../ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '../../ui/card';

const catalogPathKey = 'GOOSE_MODEL_CATALOG_PATH';

const i18n = defineMessages({
  title: {
    id: 'modelCatalogSettings.title',
    defaultMessage: 'Local Model Catalog',
  },
  description: {
    id: 'modelCatalogSettings.description',
    defaultMessage:
      'Use a models.dev JSON file for model metadata. Changes take effect after restart.',
  },
  choose: {
    id: 'modelCatalogSettings.choose',
    defaultMessage: 'Choose JSON File',
  },
  clear: {
    id: 'modelCatalogSettings.clear',
    defaultMessage: 'Clear',
  },
  saveFailed: {
    id: 'modelCatalogSettings.saveFailed',
    defaultMessage: 'Could not update the model catalog setting',
  },
});

export default function ModelCatalogSettings() {
  const intl = useIntl();
  const { config, upsert, remove } = useConfig();
  const [isManagedBackend, setIsManagedBackend] = useState(false);
  const [saving, setSaving] = useState(false);
  const value = config[catalogPathKey];
  const catalogPath = typeof value === 'string' ? value : undefined;

  useEffect(() => {
    window.electron.getAcpConnectionInfo().then(
      (backend) => setIsManagedBackend(backend?.isManagedBackend === true),
      () => setIsManagedBackend(false)
    );
  }, []);

  if (!isManagedBackend) return null;

  const update = async (clear: boolean) => {
    setSaving(true);
    try {
      if (clear) {
        await remove(catalogPathKey, false);
      } else {
        const selectedPath = await window.electron.selectModelCatalogFile();
        if (selectedPath) {
          await upsert(catalogPathKey, selectedPath, false);
        }
      }
    } catch (error) {
      toastError({
        title: intl.formatMessage(i18n.saveFailed),
        msg: errorMessage(error),
      });
    } finally {
      setSaving(false);
    }
  };

  return (
    <Card className="pb-2">
      <CardHeader className="pb-0">
        <CardTitle>{intl.formatMessage(i18n.title)}</CardTitle>
        <CardDescription>{intl.formatMessage(i18n.description)}</CardDescription>
      </CardHeader>
      <CardContent className="space-y-2 px-2">
        {catalogPath && <p className="break-all text-sm text-text-secondary">{catalogPath}</p>}
        <div className="flex flex-wrap gap-2">
          <Button variant="outline" disabled={saving} onClick={() => update(false)}>
            {intl.formatMessage(i18n.choose)}
          </Button>
          {catalogPath && (
            <Button variant="ghost" disabled={saving} onClick={() => update(true)}>
              {intl.formatMessage(i18n.clear)}
            </Button>
          )}
        </div>
      </CardContent>
    </Card>
  );
}
