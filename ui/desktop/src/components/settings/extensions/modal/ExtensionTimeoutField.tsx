import { Input } from '../../../ui/input';
import { defineMessages, useIntl } from '../../../../i18n';

const i18n = defineMessages({
  defaultTimeout: {
    id: 'extensionTimeoutField.defaultTimeout',
    defaultMessage: 'Use default timeout',
  },
  timeoutLabel: {
    id: 'extensionTimeoutField.timeoutLabel',
    defaultMessage: 'Timeout',
  },
});

interface ExtensionTimeoutFieldProps {
  timeout?: number;
  onChange: (key: string, value: string | undefined) => void;
  invalid: boolean;
}

export default function ExtensionTimeoutField({
  timeout,
  onChange,
  invalid,
}: ExtensionTimeoutFieldProps) {
  const intl = useIntl();

  return (
    <div className="flex flex-col gap-4 mb-6">
      {/* Row with Timeout and timeout input side by side */}
      <div className="flex flex-col">
        <div className="flex-1">
          <label className="text-sm font-medium mb-2 block text-text-primary">
            {intl.formatMessage(i18n.timeoutLabel)}
          </label>
        </div>

        <Input
          value={timeout ?? ''}
          placeholder={intl.formatMessage(i18n.defaultTimeout)}
          onChange={(e) => onChange('timeout', e.target.value || undefined)}
          className={`${invalid ? 'border-red-500' : 'border-border-primary'} text-text-primary focus:border-border-primary`}
        />
        {invalid && <div className="absolute text-xs text-red-500 mt-1">Timeout </div>}
      </div>
    </div>
  );
}
