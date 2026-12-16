import { View, ViewOptions } from '../../utils/navigationUtils';
import ExtensionsSection from '../settings/extensions/ExtensionsSection';
import type { ExtensionConfig } from '../../types/extensions';
import { MainPanelLayout } from '../Layout/MainPanelLayout';
import { Button } from '../ui/button';
import { Plus, Compass } from 'lucide-react';
import { useState, useEffect } from 'react';
import kebabCase from 'lodash/kebabCase';
import ExtensionModal from '../settings/extensions/modal/ExtensionModal';
import PatentExtensionsCatalogDialog from './PatentExtensionsCatalogDialog';
import {
  getDefaultFormData,
  ExtensionFormData,
  createExtensionConfig,
} from '../settings/extensions/utils';
import { activateExtensionDefault } from '../settings/extensions';
import { useConfig } from '../ConfigContext';
import { SearchView } from '../conversation/SearchView';
import { getSearchShortcutText } from '../../utils/keyboardShortcuts';
import { defineMessages, useIntl } from '../../i18n';

const i18n = defineMessages({
  heading: {
    id: 'extensionsView.heading',
    defaultMessage: 'Extensions',
  },
  description: {
    id: 'extensionsView.description',
    defaultMessage:
      "These extensions use the Model Context Protocol (MCP) to connect PatBeam to patent offices, firm dockets, and document repositories. {searchShortcut} to search.",
  },
  defaultNote: {
    id: 'extensionsView.defaultNote',
    defaultMessage:
      'Extensions enabled here are used as the default for new chats. You can also toggle active extensions during chat.',
  },
  addCustomExtension: {
    id: 'extensionsView.addCustomExtension',
    defaultMessage: 'Add custom extension',
  },
  browseExtensions: {
    id: 'extensionsView.browseExtensions',
    defaultMessage: 'Patent catalog',
  },
  searchPlaceholder: {
    id: 'extensionsView.searchPlaceholder',
    defaultMessage: 'Search extensions...',
  },
  addExtension: {
    id: 'extensionsView.addExtension',
    defaultMessage: 'Add Extension',
  },
});

export type ExtensionsViewOptions = {
  deepLinkConfig?: ExtensionConfig;
  showEnvVars?: boolean;
};

export default function ExtensionsView({
  setView,
  viewOptions,
}: {
  onClose: () => void;
  setView: (view: View, viewOptions?: ViewOptions) => void;
  viewOptions: ExtensionsViewOptions;
}) {
  const intl = useIntl();
  const [isAddModalOpen, setIsAddModalOpen] = useState(false);
  const [isCatalogOpen, setIsCatalogOpen] = useState(false);
  const [modalInitialData, setModalInitialData] = useState<ExtensionFormData>(getDefaultFormData);
  const [refreshKey, setRefreshKey] = useState(0);
  const [searchTerm, setSearchTerm] = useState('');
  const { addExtension, extensionsList } = useConfig();

  // Only trigger refresh when deep link config changes AND we don't need to show env vars
  useEffect(() => {
    if (viewOptions.deepLinkConfig && !viewOptions.showEnvVars) {
      setRefreshKey((prevKey) => prevKey + 1);
    }
  }, [viewOptions.deepLinkConfig, viewOptions.showEnvVars]);

  const scrollToExtension = (extensionName: string) => {
    setTimeout(() => {
      const element = document.getElementById(`extension-${kebabCase(extensionName)}`);
      if (element) {
        element.scrollIntoView({
          behavior: 'smooth',
          block: 'center',
        });
        // Add a subtle highlight effect
        element.style.boxShadow = '0 0 0 2px rgba(59, 130, 246, 0.5)';
        setTimeout(() => {
          element.style.boxShadow = '';
        }, 2000);
      }
    }, 200);
  };

  // Scroll to extension whenever extensionId is provided (after refresh)
  useEffect(() => {
    if (viewOptions.deepLinkConfig?.name && refreshKey > 0) {
      scrollToExtension(viewOptions.deepLinkConfig?.name);
    }
  }, [viewOptions.deepLinkConfig?.name, refreshKey]);

  const handleModalClose = () => {
    setIsAddModalOpen(false);
  };

  const handleAddExtension = async (formData: ExtensionFormData) => {
    // Close the modal immediately
    handleModalClose();

    const extensionConfig = createExtensionConfig(formData);

    try {
      await activateExtensionDefault({
        addToConfig: addExtension,
        extensionConfig: extensionConfig,
      });
      // Trigger a refresh of the extensions list
      setRefreshKey((prevKey) => prevKey + 1);
    } catch (error) {
      console.error('Failed to activate extension:', error);
      setRefreshKey((prevKey) => prevKey + 1);
    }
  };

  return (
    <MainPanelLayout>
      <div
        className="flex flex-col min-w-0 flex-1 overflow-y-auto relative"
        data-search-scroll-area
      >
        <div className="bg-background-primary px-8 pb-4 pt-16">
          <div className="flex flex-col page-transition">
            <div className="flex justify-between items-center mb-1">
              <h1 className="text-4xl font-light">{intl.formatMessage(i18n.heading)}</h1>
            </div>
            <p className="text-sm text-text-secondary mb-2">
              {intl.formatMessage(i18n.description, { searchShortcut: getSearchShortcutText() })}
            </p>
            <p className="text-sm text-text-secondary mb-6">
              {intl.formatMessage(i18n.defaultNote)}
            </p>

            {/* Action Buttons */}
            <div className="flex gap-4 mb-8">
              <Button
                className="flex items-center gap-2 justify-center"
                variant="default"
                onClick={() => setIsCatalogOpen(true)}
              >
                <Compass className="h-4 w-4" />
                {intl.formatMessage(i18n.browseExtensions)}
              </Button>
              <Button
                className="flex items-center gap-2 justify-center"
                variant="secondary"
                onClick={() => {
                  setModalInitialData(getDefaultFormData());
                  setIsAddModalOpen(true);
                }}
              >
                <Plus className="h-4 w-4" />
                {intl.formatMessage(i18n.addCustomExtension)}
              </Button>
            </div>
          </div>
        </div>

        <div className="px-8 pb-16">
          <SearchView
            onSearch={(term) => setSearchTerm(term)}
            placeholder={intl.formatMessage(i18n.searchPlaceholder)}
          >
            <ExtensionsSection
              key={refreshKey}
              deepLinkConfig={viewOptions.deepLinkConfig}
              showEnvVars={viewOptions.showEnvVars}
              hideButtons={true}
              searchTerm={searchTerm}
              onModalClose={(extensionName: string) => {
                scrollToExtension(extensionName);
              }}
            />
          </SearchView>
        </div>

        {/* Bottom padding space - same as in hub.tsx */}
        <div className="block h-8" />
      </div>

      {/* Curated Patent Extensions Catalog */}
      <PatentExtensionsCatalogDialog
        open={isCatalogOpen}
        onOpenChange={setIsCatalogOpen}
        installedExtensions={extensionsList}
        onSelectTemplate={(template) => {
          setModalInitialData(template);
          setIsAddModalOpen(true);
        }}
        onOpenPatentDataSettings={() => setView('settings', { section: 'patent-data' })}
        onOpenCustomExtension={() => {
          setModalInitialData(getDefaultFormData());
          setIsAddModalOpen(true);
        }}
      />

      {/* Modal for adding a new extension */}
      {isAddModalOpen && (
        <ExtensionModal
          title={intl.formatMessage(i18n.addCustomExtension)}
          initialData={modalInitialData}
          onClose={handleModalClose}
          onSubmit={handleAddExtension}
          submitLabel={intl.formatMessage(i18n.addExtension)}
          modalType={'add'}
        />
      )}
    </MainPanelLayout>
  );
}
