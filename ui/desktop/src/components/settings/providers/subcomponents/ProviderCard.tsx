import { useEffect, useState } from 'react';
import { ArrowUpCircle } from 'lucide-react';
import CardContainer from './CardContainer';
import CardHeader from './CardHeader';
import CardBody from './CardBody';
import DefaultCardButtons from './buttons/DefaultCardButtons';
import type { ProviderDetails } from '../../../../types/providers';
import { isManagedCliProvider } from '../../../../cliProviders/types';
import { defineMessages, useIntl } from '../../../../i18n';

const i18n = defineMessages({
  unknownProvider: {
    id: 'providerCard.unknownProvider',
    defaultMessage: 'Unknown Provider',
  },
  deprecatedReplacement: {
    id: 'providerCard.deprecatedReplacement',
    defaultMessage: 'Deprecated — use {replacement} instead.',
  },
});

type ProviderCardProps = {
  provider: ProviderDetails;
  onConfigure: () => void;
  onLaunch: () => void;
  isOnboarding: boolean;
};

export const ProviderCard = function ProviderCard({
  provider,
  onConfigure,
  onLaunch,
  isOnboarding,
}: ProviderCardProps) {
  const intl = useIntl();
  const metadata = provider.metadata;
  const [updateVersion, setUpdateVersion] = useState<string | null>(null);

  useEffect(() => {
    const cliApi = window.electron?.cliProviders;
    if (isOnboarding || !provider.is_configured || !isManagedCliProvider(provider.name) || !cliApi) {
      setUpdateVersion(null);
      return;
    }
    const providerId = provider.name;
    let cancelled = false;
    const unsubscribe = cliApi.onStateChange((snapshot) => {
      if (!cancelled && snapshot.providerId === providerId) {
        setUpdateVersion(snapshot.updateAvailable ? snapshot.latestVersion : null);
      }
    });
    void cliApi
      .probe(providerId, { checkUpdates: true })
      .then((snapshot) => {
        if (!cancelled) {
          setUpdateVersion(snapshot.updateAvailable ? snapshot.latestVersion : null);
        }
      })
      .catch(() => {
        // non-blocking update check
      });
    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, [isOnboarding, provider.is_configured, provider.name]);

  const handleCardClick = () => {
    if (!isOnboarding) {
      onConfigure();
    }
  };
  const description = provider.deprecated
    ? `${metadata.description} ${intl.formatMessage(i18n.deprecatedReplacement, {
        replacement: provider.replacement ?? intl.formatMessage(i18n.unknownProvider),
      })}`
    : metadata.description;

  return (
    <CardContainer
      testId={`provider-card-${provider.name.toLowerCase()}`}
      grayedOut={!provider.is_configured && isOnboarding} // onboarding page will have grayed out cards if not configured
      onClick={handleCardClick}
      header={
        <CardHeader
          name={metadata.display_name || provider.name || intl.formatMessage(i18n.unknownProvider)}
          description={description}
          isConfigured={provider.is_configured}
        />
      }
      body={
        <CardBody>
          {updateVersion && (
            <div className="mb-2">
              <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-600 dark:text-amber-400">
                <ArrowUpCircle className="h-3 w-3" />
                Update v{updateVersion}
              </span>
            </div>
          )}
          <DefaultCardButtons
            provider={provider}
            onConfigure={onConfigure}
            onLaunch={onLaunch}
            isOnboardingPage={isOnboarding}
          />
        </CardBody>
      }
    />
  );
};
