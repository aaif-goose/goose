import { useState } from 'react';
import { Button } from '../../../ui/button';
import { defineMessages, useIntl } from '../../../../i18n';
import { testConfigExtension } from '../../../../acp/extensions';
import { createExtensionConfig, type ExtensionFormData } from '../utils';

const i18n = defineMessages({
  test: { id: 'extensionConnectionTest.test', defaultMessage: 'Test connection' },
  testing: { id: 'extensionConnectionTest.testing', defaultMessage: 'Testing connection…' },
  connected: {
    id: 'extensionConnectionTest.connected',
    defaultMessage: 'Connection successful (MCP {version})',
  },
  signIn: { id: 'extensionConnectionTest.signIn', defaultMessage: 'Sign-in required' },
  failed: { id: 'extensionConnectionTest.failed', defaultMessage: 'Connection failed' },
  requestFailed: {
    id: 'extensionConnectionTest.requestFailed',
    defaultMessage: 'PatBeam could not complete the connection test.',
  },
  copy: { id: 'extensionConnectionTest.copy', defaultMessage: 'Copy error' },
});

type TestResult = Awaited<ReturnType<typeof testConfigExtension>>;

export default function ExtensionConnectionTest({
  draft,
  disabled,
}: {
  draft: ExtensionFormData;
  disabled: boolean;
}) {
  const intl = useIntl();
  const [test, setTest] = useState<{ draft: ExtensionFormData; result?: TestResult }>();
  const current = !disabled && test?.draft === draft ? test : undefined;
  const pending = current !== undefined && current.result === undefined;
  const result = current?.result;

  async function testConnection() {
    setTest({ draft });
    const envOverrides = Object.fromEntries(
      draft.envVars
        .filter(({ key, isEdited }) => key && isEdited)
        .map(({ key, value }) => [key, value])
    );
    let result: TestResult;
    try {
      result = await testConfigExtension(
        createExtensionConfig(draft),
        envOverrides,
        draft.configKey
      );
    } catch {
      result = { status: 'failed', message: intl.formatMessage(i18n.requestFailed) };
    }
    setTest((latest) => (latest?.draft === draft ? { draft, result } : latest));
  }

  return (
    <div className="space-y-2">
      <Button variant="outline" onClick={testConnection} disabled={disabled || pending}>
        {intl.formatMessage(pending ? i18n.testing : i18n.test)}
      </Button>
      <div role="status" className="text-sm">
        {result?.status === 'connected' &&
          intl.formatMessage(i18n.connected, { version: result.protocolVersion })}
        {result?.status === 'signInRequired' && intl.formatMessage(i18n.signIn)}
        {result?.status === 'failed' && (
          <>
            <p className="font-medium">{intl.formatMessage(i18n.failed)}</p>
            <p className="select-text whitespace-pre-wrap break-words">{result.message}</p>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => navigator.clipboard.writeText(result.message)}
            >
              {intl.formatMessage(i18n.copy)}
            </Button>
          </>
        )}
      </div>
    </div>
  );
}
