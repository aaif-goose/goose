import { defineMessages, useIntl } from '../../i18n';
import { Button } from '../ui/button';
import { useAiProvider } from './AiProviderContext';

const i18n = defineMessages({
  recipesTitle: {
    id: 'connectProviderNotice.recipesTitle',
    defaultMessage: 'Playbooks and recipes need an AI provider to run',
  },
  recipesDescription: {
    id: 'connectProviderNotice.recipesDescription',
    defaultMessage: 'You can read, save and edit them without it.',
  },
  schedulesTitle: {
    id: 'connectProviderNotice.schedulesTitle',
    defaultMessage: 'Schedules need an AI provider to run',
  },
  schedulesDescription: {
    id: 'connectProviderNotice.schedulesDescription',
    defaultMessage: 'You can create and edit them without it, but each run fails until you connect one.',
  },
  connect: {
    id: 'connectProviderNotice.connect',
    defaultMessage: 'Connect a provider',
  },
});

const messages = {
  recipes: { title: i18n.recipesTitle, description: i18n.recipesDescription },
  schedules: { title: i18n.schedulesTitle, description: i18n.schedulesDescription },
};

export function ConnectProviderNotice({ subject }: { subject: keyof typeof messages }) {
  const intl = useIntl();
  const { missing, connect } = useAiProvider();

  if (!missing) {
    return null;
  }

  return (
    <div className="mt-4 rounded-xl border border-border-primary px-4 py-4">
      <p className="text-sm font-medium text-text-primary">
        {intl.formatMessage(messages[subject].title)}
      </p>
      <p className="mb-3 mt-0.5 text-xs leading-relaxed text-text-secondary">
        {intl.formatMessage(messages[subject].description)}
      </p>
      <Button size="sm" onClick={connect}>
        {intl.formatMessage(i18n.connect)}
      </Button>
    </div>
  );
}
