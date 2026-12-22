import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router';
import { useConfig } from '../ConfigContext';
import { modelAndProviderMessages, useModelAndProvider } from '../ModelAndProviderContext';
import { acpGetProviderDetails, acpReadDefaults, acpSaveDefaults } from '../../acp/providers';
import { Goose } from '../icons';
import { Button } from '../ui/button';
import BackButton from '../ui/BackButton';
import { Input } from '../ui/input';
import type { ProviderDetails } from '../../types/providers';
import { toastError } from '../../toasts';
import { errorMessage } from '../../utils/conversionUtils';
import ProviderSelector from './ProviderSelector';
import OnboardingSuccess from './OnboardingSuccess';
import {
  trackOnboardingStarted,
  trackOnboardingCompleted,
  trackOnboardingProviderSelected,
  trackTelemetryPreference,
  setTelemetryEnabled as setAnalyticsTelemetryEnabled,
} from '../../utils/analytics';
import { defineMessages, useIntl } from '../../i18n';
import { AiProviderContext } from './AiProviderContext';

const i18n = defineMessages({
  welcomeTitle: {
    id: 'onboardingGuard.welcomeTitle',
    defaultMessage: 'Welcome to PatBeam',
  },
  welcomeDescription: {
    id: 'onboardingGuard.welcomeDescription',
    defaultMessage: 'Your open-source Patent AI agent. Connect an AI model provider to get started.',
  },
  checkProviderErrorTitle: {
    id: 'onboardingGuard.checkProviderErrorTitle',
    defaultMessage: 'Unable to connect to PatBeam server',
  },
  checkProviderErrorDescription: {
    id: 'onboardingGuard.checkProviderErrorDescription',
    defaultMessage: 'The server may be starting up or temporarily unavailable.',
  },
  retry: {
    id: 'onboardingGuard.retry',
    defaultMessage: 'Retry',
  },
  withoutAi: {
    id: 'onboardingGuard.withoutAi',
    defaultMessage: 'Open a matter without AI',
  },
  withoutAiDescription: {
    id: 'onboardingGuard.withoutAiDescription',
    defaultMessage:
      'You can read documents and check the basis of claims. The chat needs a provider, and you can connect one later.',
  },
});

const TELEMETRY_CONFIG_KEY = 'GOOSE_TELEMETRY_ENABLED';
const WITHOUT_AI_STORAGE_KEY = 'patbeam_without_ai';

interface OnboardingGuardProps {
  children: React.ReactNode;
}

export default function OnboardingGuard({ children }: OnboardingGuardProps) {
  const intl = useIntl();
  const navigate = useNavigate();
  const { upsert } = useConfig();
  const { currentProvider, getFallbackModelAndProvider, refreshCurrentModelAndProvider } =
    useModelAndProvider();

  const [isCheckingProvider, setIsCheckingProvider] = useState(true);
  const [hasProvider, setHasProvider] = useState(false);
  const [withoutAi, setWithoutAi] = useState(
    () => localStorage.getItem(WITHOUT_AI_STORAGE_KEY) === 'true'
  );
  const [checkProviderError, setCheckProviderError] = useState(false);
  const [hasSelection, setHasSelection] = useState(false);
  const [configuredProvider, setConfiguredProvider] = useState<string | null>(null);
  const [configuredProviderDisplayName, setConfiguredProviderDisplayName] = useState<string | null>(
    null
  );
  const [configuredModel, setConfiguredModel] = useState<string | null>(null);
  const [pendingProvider, setPendingProvider] = useState<ProviderDetails | null>(null);
  const [modelInput, setModelInput] = useState('');
  const [savingModel, setSavingModel] = useState(false);
  const hasTrackedOnboardingStart = useRef(false);

  const checkProvider = async (retries = 3, delay = 1000) => {
    setIsCheckingProvider(true);
    setCheckProviderError(false);
    for (let attempt = 0; attempt <= retries; attempt++) {
      try {
        const { providerId: provider } = await acpReadDefaults();
        if (provider?.trim()) {
          setHasProvider(true);
          setIsCheckingProvider(false);
          return;
        }

        const fallback = await getFallbackModelAndProvider();
        if (fallback.provider?.trim() && fallback.model?.trim()) {
          const { providerId: configuredProvider, modelId: configuredModel } =
            await acpReadDefaults();
          if (configuredProvider?.trim() && configuredModel?.trim()) {
            await refreshCurrentModelAndProvider();
            setHasProvider(true);
            setIsCheckingProvider(false);
            return;
          }
        }

        setHasProvider(false);
        setIsCheckingProvider(false);
        return;
      } catch (error) {
        console.error(`Error checking provider (attempt ${attempt + 1}/${retries + 1}):`, error);
        if (attempt < retries) {
          await new Promise((resolve) => setTimeout(resolve, delay));
        }
      }
    }
    setCheckProviderError(true);
    setIsCheckingProvider(false);
  };

  useEffect(() => {
    checkProvider();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (
      !isCheckingProvider &&
      !hasProvider &&
      !checkProviderError &&
      !hasTrackedOnboardingStart.current
    ) {
      trackOnboardingStarted();
      hasTrackedOnboardingStart.current = true;
    }
  }, [isCheckingProvider, hasProvider, checkProviderError]);

  const saveModel = async (provider: ProviderDetails, model: string) => {
    await acpSaveDefaults(provider.name, model);
    setConfiguredModel(model);
    await refreshCurrentModelAndProvider();
    setConfiguredProvider(provider.name);
    setConfiguredProviderDisplayName(provider.metadata.display_name || provider.name);
  };

  const handleConfigured = async (providerName: string, modelId?: string) => {
    trackOnboardingProviderSelected({ provider: providerName });
    const provider = await acpGetProviderDetails(providerName, { discoverModels: !modelId });
    const resolvedModel = modelId ?? provider.metadata.configured_model;
    if (resolvedModel) {
      await saveModel(provider, resolvedModel);
    } else {
      setModelInput(provider.metadata.suggested_model ?? '');
      setPendingProvider(provider);
    }
  };

  const finishOnboarding = async (telemetryEnabled: boolean) => {
    try {
      await upsert(TELEMETRY_CONFIG_KEY, telemetryEnabled, false);
    } catch (error) {
      console.error('Failed to save telemetry preference:', error);
    }
    trackTelemetryPreference(telemetryEnabled, 'onboarding');
    if (configuredProvider) {
      trackOnboardingCompleted(configuredProvider, configuredModel ?? undefined);
    }
    if (!telemetryEnabled) {
      setAnalyticsTelemetryEnabled(false);
    }
    navigate('/', { replace: true });
    setHasProvider(true);
  };

  const openWithoutAi = () => {
    localStorage.setItem(WITHOUT_AI_STORAGE_KEY, 'true');
    setWithoutAi(true);
  };

  const connectProvider = useCallback(() => {
    localStorage.removeItem(WITHOUT_AI_STORAGE_KEY);
    setWithoutAi(false);
  }, []);

  // The provider can also come from Settings, while the workbench is open.
  const aiProvider = useMemo(
    () => ({ missing: !hasProvider && !currentProvider, connect: connectProvider }),
    [hasProvider, currentProvider, connectProvider]
  );

  if (isCheckingProvider) {
    return null;
  }

  if (checkProviderError) {
    return (
      <div className="h-screen w-full bg-background-default flex flex-col items-center justify-center">
        <div className="text-center max-w-md">
          <div className="mb-4">
            <Goose className="size-8 mx-auto" />
          </div>
          <h1 className="text-xl font-light mb-3">
            {intl.formatMessage(i18n.checkProviderErrorTitle)}
          </h1>
          <p className="text-text-muted mb-6">
            {intl.formatMessage(i18n.checkProviderErrorDescription)}
          </p>
          <Button onClick={() => checkProvider()}>{intl.formatMessage(i18n.retry)}</Button>
        </div>
      </div>
    );
  }

  if (hasProvider || withoutAi) {
    return <AiProviderContext.Provider value={aiProvider}>{children}</AiProviderContext.Provider>;
  }

  if (configuredProviderDisplayName) {
    return (
      <OnboardingSuccess providerName={configuredProviderDisplayName} onFinish={finishOnboarding} />
    );
  }

  if (pendingProvider) {
    const selectModel = intl.formatMessage(modelAndProviderMessages.selectModel);
    return (
      <div className="flex h-screen w-full items-center justify-center bg-background-default p-4">
        <div className="flex w-full max-w-md flex-col items-start gap-4">
          <BackButton
            onClick={() => {
              if (!savingModel) setPendingProvider(null);
            }}
          />
          <form
            className="flex w-full flex-col gap-4"
            onSubmit={async (event) => {
              event.preventDefault();
              const model = modelInput.trim();
              if (!model || savingModel) return;
              setSavingModel(true);
              try {
                await saveModel(pendingProvider, model);
              } catch (error) {
                toastError({ title: selectModel, msg: errorMessage(error) });
              } finally {
                setSavingModel(false);
              }
            }}
          >
            <h1 className="text-xl font-medium">{pendingProvider.metadata.display_name}</h1>
            <label htmlFor="onboarding-model">{selectModel}</label>
            <Input
              id="onboarding-model"
              list="onboarding-models"
              value={modelInput}
              onChange={(event) => setModelInput(event.target.value)}
              required
            />
            <datalist id="onboarding-models">
              {pendingProvider.models?.map((model) => (
                <option key={model.id} value={model.id} label={model.name} />
              ))}
            </datalist>
            <Button type="submit" disabled={!modelInput.trim() || savingModel}>
              {selectModel}
            </Button>
          </form>
        </div>
      </div>
    );
  }

  return (
    <div className="h-screen w-full bg-background-default overflow-hidden">
      <div className="h-full overflow-y-auto">
        <div
          className={`flex flex-col items-center p-4 pb-8 transition-all duration-500 ease-in-out ${hasSelection ? 'pt-8' : 'pt-[15vh]'}`}
        >
          <div className="max-w-2xl w-full mx-auto">
            <div
              className={`text-left transition-all duration-500 ease-in-out overflow-hidden ${hasSelection ? 'max-h-0 opacity-0 mb-0' : 'max-h-60 opacity-100 mb-8'}`}
            >
              <div className="mb-4">
                <Goose className="size-8" />
              </div>
              <h1 className="text-2xl sm:text-4xl font-light mb-3">
                {intl.formatMessage(i18n.welcomeTitle)}
              </h1>
              <p className="text-text-muted text-base sm:text-lg">
                {intl.formatMessage(i18n.welcomeDescription)}
              </p>
            </div>

            <ProviderSelector
              onConfigured={handleConfigured}
              onFirstSelection={() => setHasSelection(true)}
            />

            <Button variant="outline" onClick={openWithoutAi}>
              {intl.formatMessage(i18n.withoutAi)}
            </Button>
            <p className="mt-2 text-sm text-text-muted">
              {intl.formatMessage(i18n.withoutAiDescription)}
            </p>
          </div>
        </div>
      </div>
    </div>
  );
}
