import React, { memo, useEffect, useMemo, useCallback, useRef, useState } from 'react';
import { ProviderCard } from './subcomponents/ProviderCard';
import CardContainer from './subcomponents/CardContainer';
import ProviderConfigurationModal from './modal/ProviderConfigurationModal';
import type { CustomProviderConfigDto } from '@aaif/goose-acp-client';
import type { ProviderDetails, UpdateCustomProviderRequest } from '../../../types/providers';
import {
  acpAuthenticateProvider,
  acpCreateCustomProviderFromRequest,
  acpGetCustomProvider,
  acpGetProviderDetails,
  acpDeleteCustomProvider,
  acpListCatalogProviderDetails,
  acpUpdateCustomProviderFromRequest,
} from '../../../acp/providers';
import { Plus, Search } from 'lucide-react';
import { Input } from '../../ui/input';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '../../ui/dialog';
import CustomProviderForm from './modal/subcomponents/forms/CustomProviderForm';
import { SwitchModelModal } from '../models/subcomponents/SwitchModelModal';
import { useModelAndProvider } from '../../ModelAndProviderContext';
import type { View } from '../../../utils/navigationUtils';
import { defineMessages, useIntl } from '../../../i18n';

const i18n = defineMessages({
  addProvider: {
    id: 'providerGrid.addProvider',
    defaultMessage: 'Add Provider',
  },
  editProvider: {
    id: 'providerGrid.editProvider',
    defaultMessage: 'Edit  Provider',
  },
  configureProvider: {
    id: 'providerGrid.configureProvider',
    defaultMessage: 'Configure  Provider',
  },
  addProviderTitle: {
    id: 'providerGrid.addProviderTitle',
    defaultMessage: 'Add  Provider',
  },
  chooseModel: {
    id: 'providerGrid.chooseModel',
    defaultMessage: 'Choose Model',
  },
  searchPlaceholder: {
    id: 'providerGrid.searchPlaceholder',
    defaultMessage: 'Search providers...',
  },
  noMatch: {
    id: 'providerGrid.noMatch',
    defaultMessage: 'No providers match "{query}"',
  },
});

const GridLayout = memo(function GridLayout({ children }: { children: React.ReactNode }) {
  return (
    <div
      className="grid gap-4 [&_*]:z-20 p-1"
      style={{
        gridTemplateColumns: 'repeat(auto-fill, minmax(200px, 200px))',
        justifyContent: 'center',
      }}
    >
      {children}
    </div>
  );
});

const CustomProviderCard = memo(function CustomProviderCard({ onClick }: { onClick: () => void }) {
  const intl = useIntl();
  return (
    <CardContainer
      testId="add-custom-provider-card"
      onClick={onClick}
      header={null}
      body={
        <div className="flex flex-col items-center justify-center min-h-[200px]">
          <Plus className="w-8 h-8 text-gray-400 mb-2" />
          <div className="text-sm text-gray-600 dark:text-gray-400 text-center">
            <div className="font-medium">{intl.formatMessage(i18n.addProvider)}</div>
          </div>
        </div>
      }
      grayedOut={false}
      borderStyle="dashed"
    />
  );
});

function ProviderCards({
  providers,
  isOnboarding,
  refreshProviders,
  setView,
}: {
  providers: ProviderDetails[];
  isOnboarding: boolean;
  refreshProviders: () => void;
  setView: (view: View) => void;
}) {
  const intl = useIntl();
  const [searchQuery, setSearchQuery] = useState('');
  const [catalogProviders, setCatalogProviders] = useState<ProviderDetails[]>([]);
  const [configuringProvider, setConfiguringProvider] = useState<ProviderDetails | null>(null);
  const [showCustomProviderModal, setShowCustomProviderModal] = useState(false);
  // The browser sign-in can outlast the form it started from, which the user may close.
  const customProviderFormCloses = useRef(0);
  const [showSwitchModelModal, setShowSwitchModelModal] = useState(false);
  const [switchModelProvider, setSwitchModelProvider] = useState<string | null>(null);
  const [isActiveProvider, setIsActiveProvider] = useState(false);
  const { getCurrentModelAndProvider } = useModelAndProvider();
  const [editingProvider, setEditingProvider] = useState<{
    id: string;
    config: CustomProviderConfigDto;
    isEditable: boolean;
    providerType: string;
    signsIn: boolean;
  } | null>(null);

  useEffect(() => {
    acpListCatalogProviderDetails().then(setCatalogProviders);
  }, []);

  const handleProviderLaunchWithModelSelection = useCallback((provider: ProviderDetails) => {
    setSwitchModelProvider(provider.name);
    setShowSwitchModelModal(true);
  }, []);

  const openModal = useCallback(
    (provider: ProviderDetails) => setConfiguringProvider(provider),
    []
  );

  const configureProviderViaModal = useCallback(
    async (provider: ProviderDetails) => {
      if (provider.provider_type === 'Custom') {
        const result = await acpGetCustomProvider(provider.name);

        if (result) {
          setEditingProvider({
            id: provider.name,
            config: result.provider,
            isEditable: result.editable,
            providerType: provider.provider_type,
            signsIn: provider.metadata.config_keys.some((key) => key.oauth_flow),
          });

          // Check if this is the active provider
          try {
            const providerModel = await getCurrentModelAndProvider();
            setIsActiveProvider(provider.name === providerModel.provider);
          } catch {
            setIsActiveProvider(false);
          }

          setShowCustomProviderModal(true);
        }
      } else if (provider.provider_type === 'Catalog') {
        openModal(await acpGetProviderDetails(provider.name));
      } else {
        openModal(provider);
      }
    },
    [openModal, getCurrentModelAndProvider]
  );

  const handleUpdateCustomProvider = useCallback(
    async (data: UpdateCustomProviderRequest) => {
      if (!editingProvider) return;

      await acpUpdateCustomProviderFromRequest(editingProvider.id, data);
      const providerId = editingProvider.id;
      setShowCustomProviderModal(false);
      setEditingProvider(null);
      refreshProviders();
      setSwitchModelProvider(providerId);
      setShowSwitchModelModal(true);
    },
    [editingProvider, refreshProviders]
  );

  const handleSignInCustomProvider = useCallback(
    async (edits?: UpdateCustomProviderRequest) => {
      if (!editingProvider) return;

      const providerId = editingProvider.id;
      const formCloses = customProviderFormCloses.current;
      if (edits && editingProvider.isEditable) {
        await acpUpdateCustomProviderFromRequest(providerId, edits);
      }
      await acpAuthenticateProvider(providerId);
      if (formCloses !== customProviderFormCloses.current) {
        refreshProviders();
        return;
      }
      setShowCustomProviderModal(false);
      setEditingProvider(null);
      await refreshProviders();
      setSwitchModelProvider(providerId);
      setShowSwitchModelModal(true);
    },
    [editingProvider, refreshProviders]
  );

  const handleDeleteCustomProvider = useCallback(async () => {
    if (!editingProvider) return;

    await acpDeleteCustomProvider(editingProvider.id);
    setShowCustomProviderModal(false);
    setEditingProvider(null);
    setIsActiveProvider(false);
    refreshProviders();
  }, [editingProvider, refreshProviders]);

  const handleCloseModal = useCallback(() => {
    customProviderFormCloses.current += 1;
    setShowCustomProviderModal(false);
    setEditingProvider(null);
    setIsActiveProvider(false);
  }, []);

  const onCloseProviderConfig = useCallback(() => {
    setConfiguringProvider(null);
    refreshProviders();
  }, [refreshProviders]);

  const onProviderConfigured = useCallback(
    async (provider: ProviderDetails) => {
      setConfiguringProvider(null);
      await refreshProviders();
      setSwitchModelProvider(provider.name);
      setShowSwitchModelModal(true);
    },
    [refreshProviders]
  );

  const onCloseSwitchModelModal = useCallback(() => {
    setShowSwitchModelModal(false);
  }, []);

  const handleSetView = useCallback(
    (view: View) => {
      setShowSwitchModelModal(false);
      setView(view);
    },
    [setView]
  );

  const handleCreateCustomProvider = useCallback(
    async (data: UpdateCustomProviderRequest) => {
      const result = await acpCreateCustomProviderFromRequest(data);
      const providerId = result.provider_name;
      setShowCustomProviderModal(false);
      await refreshProviders();
      setSwitchModelProvider(providerId);
      setShowSwitchModelModal(true);
    },
    [refreshProviders]
  );

  const query = searchQuery.trim().toLowerCase();

  const providerCards = useMemo(() => {
    // providers needs to be an array
    const providersArray = Array.isArray(providers) ? providers : [];
    const sortedProviders = [...providersArray].sort(
      (a, b) =>
        Number(b.is_configured) - Number(a.is_configured) ||
        a.metadata.display_name.localeCompare(b.metadata.display_name)
    );
    const listed = new Set(providersArray.map((provider) => provider.name));
    const filteredProviders = query
      ? [
          ...sortedProviders,
          ...catalogProviders.filter((provider) => !listed.has(provider.name)),
        ].filter(
          (provider) =>
            provider.metadata.display_name.toLowerCase().includes(query) ||
            provider.metadata.description.toLowerCase().includes(query)
        )
      : sortedProviders.filter((provider) => provider.featured || provider.is_configured);
    const cards = filteredProviders.map((provider) => (
      <ProviderCard
        key={provider.name}
        provider={provider}
        onConfigure={() => configureProviderViaModal(provider)}
        onLaunch={() => handleProviderLaunchWithModelSelection(provider)}
        isOnboarding={isOnboarding}
      />
    ));

    cards.push(
      <CustomProviderCard key="add-custom" onClick={() => setShowCustomProviderModal(true)} />
    );

    return cards;
  }, [
    providers,
    catalogProviders,
    query,
    isOnboarding,
    configureProviderViaModal,
    handleProviderLaunchWithModelSelection,
  ]);

  const hasNoMatches =
    query.length > 0 &&
    providerCards.length === 1 &&
    (Array.isArray(providers) ? providers.length : 0) > 0;

  const initialData = editingProvider && {
    engine: editingProvider.config.engine,
    display_name: editingProvider.config.displayName,
    api_url: editingProvider.config.apiUrl,
    base_path: editingProvider.config.basePath ?? undefined,
    api_key: '',
    models: editingProvider.config.models ?? [],
    supports_streaming: editingProvider.config.supportsStreaming ?? true,
    requires_auth: editingProvider.config.requiresAuth,
    headers: editingProvider.config.headers ?? undefined,
    catalog_provider_id: editingProvider.config.catalogProviderId ?? undefined,
    toolshim: editingProvider.config.toolshim,
  };

  const editable = editingProvider ? editingProvider.isEditable : true;
  const title = editingProvider
    ? editable
      ? intl.formatMessage(i18n.editProvider)
      : intl.formatMessage(i18n.configureProvider)
    : intl.formatMessage(i18n.addProviderTitle);
  return (
    <>
      <div className="mx-auto mb-4 max-w-md px-1">
        <div className="relative">
          <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-text-secondary" />
          <Input
            type="search"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder={intl.formatMessage(i18n.searchPlaceholder)}
            className="pl-9"
            data-testid="provider-search-input"
          />
        </div>
      </div>
      <GridLayout>{providerCards}</GridLayout>
      {hasNoMatches && (
        <div className="mt-2 text-center text-sm text-text-secondary">
          {intl.formatMessage(i18n.noMatch, { query: searchQuery.trim() })}
        </div>
      )}
      <Dialog open={showCustomProviderModal} onOpenChange={handleCloseModal}>
        <DialogContent className="sm:max-w-[600px] max-h-[90vh] overflow-y-auto">
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
          </DialogHeader>
          <CustomProviderForm
            initialData={initialData}
            isEditable={editable}
            onSubmit={editingProvider ? handleUpdateCustomProvider : handleCreateCustomProvider}
            onCancel={handleCloseModal}
            onDelete={
              editingProvider?.providerType === 'Custom' ? handleDeleteCustomProvider : undefined
            }
            isActiveProvider={isActiveProvider}
            onSignIn={editingProvider?.signsIn ? handleSignInCustomProvider : undefined}
          />
        </DialogContent>
      </Dialog>
      {configuringProvider && (
        <ProviderConfigurationModal
          provider={configuringProvider}
          removable={
            configuringProvider.provider_type === 'Catalog' &&
            providers.some((provider) => provider.name === configuringProvider.name)
          }
          onClose={onCloseProviderConfig}
          onConfigured={onProviderConfigured}
        />
      )}
      {showSwitchModelModal && (
        <SwitchModelModal
          sessionId={null}
          onClose={onCloseSwitchModelModal}
          setView={handleSetView}
          initialProvider={switchModelProvider}
          titleOverride={intl.formatMessage(i18n.chooseModel)}
        />
      )}
    </>
  );
}

export default function ProviderGrid({
  providers,
  isOnboarding,
  refreshProviders,
  setView,
}: {
  providers: ProviderDetails[];
  isOnboarding: boolean;
  refreshProviders: () => void;
  setView: (view: View) => void;
}) {
  return (
    <ProviderCards
      providers={providers}
      isOnboarding={isOnboarding}
      refreshProviders={refreshProviders}
      setView={setView}
    />
  );
}
