import { useCallback, useEffect, useState } from 'react';
import {
  CheckCircle2,
  Circle,
  ExternalLink,
  Eye,
  EyeOff,
  KeyRound,
  Lock,
  Sparkles,
  Trash2,
} from 'lucide-react';
import { toast } from 'react-toastify';
import { hasConfiguredSecret } from '../../../acp/config';
import { defineMessages, useIntl } from '../../../i18n';
import type { ExtensionConfig } from '../../../types/extensions';
import { useConfig } from '../../ConfigContext';
import { Button } from '../../ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '../../ui/card';
import { Input } from '../../ui/input';

interface KeyFieldSpec {
  envKey: string;
  label: string;
  placeholder: string;
  sensitive: boolean;
}

interface PatentDataProviderSpec {
  id: string;
  name: string;
  subtitle: string;
  optional?: boolean;
  portalLabel?: string;
  portalUrl?: string;
  fields: KeyFieldSpec[];
}

const PATENT_DATA_EXTENSION_NAME = 'patbeam-patent-data';

const PATENT_DATA_PROVIDERS: PatentDataProviderSpec[] = [
  {
    id: 'epo',
    name: 'European Patent Office (EPO OPS)',
    subtitle: 'Full EP/WO patent search, bibliographic data, full text, claims, figures, and register.',
    portalLabel: 'Free developer key at developers.epo.org',
    portalUrl: 'https://developers.epo.org/',
    fields: [
      {
        envKey: 'EPO_CLIENT_ID',
        label: 'Consumer Key',
        placeholder: 'Paste your EPO OPS Consumer Key',
        sensitive: false,
      },
      {
        envKey: 'EPO_CLIENT_SECRET',
        label: 'Consumer Secret',
        placeholder: 'Paste your EPO OPS Consumer Secret',
        sensitive: true,
      },
    ],
  },
  {
    id: 'uspto',
    name: 'U.S. Patent & Trademark Office (USPTO ODP)',
    subtitle: 'US application search, prosecution file wrapper, examiner baseline, continuity, and documents.',
    portalLabel: 'Free API key at data.uspto.gov',
    portalUrl: 'https://data.uspto.gov/',
    fields: [
      {
        envKey: 'USPTO_ODP_API_KEY',
        label: 'API Key',
        placeholder: 'Paste your USPTO Open Data Portal API key',
        sensitive: true,
      },
    ],
  },
  {
    id: 'mistral',
    name: 'Mistral OCR',
    subtitle: 'Optional high-accuracy OCR for scanned office actions, foreign PDFs, and patent drawings.',
    optional: true,
    portalLabel: 'Get key at console.mistral.ai',
    portalUrl: 'https://console.mistral.ai/',
    fields: [
      {
        envKey: 'MISTRAL_API_KEY',
        label: 'API Key',
        placeholder: 'Paste your Mistral API key',
        sensitive: true,
      },
    ],
  },
  {
    id: 'dpma',
    name: 'German Patent & Trade Mark Office (DPMAconnectPlus)',
    subtitle: 'Optional DE patent/utility model register and document retrieval (requires DPMA account).',
    optional: true,
    portalLabel: 'DPMAconnectPlus portal',
    portalUrl: 'https://www.dpma.de/english/services/online_services/dpmaconnectplus/index.html',
    fields: [
      {
        envKey: 'DPMA_CONNECT_PLUS_USERNAME',
        label: 'Username',
        placeholder: 'DPMAconnectPlus username',
        sensitive: false,
      },
      {
        envKey: 'DPMA_CONNECT_PLUS_PASSWORD',
        label: 'Password',
        placeholder: 'DPMAconnectPlus password',
        sensitive: true,
      },
    ],
  },
];

const ALL_PATENT_DATA_ENV_KEYS = PATENT_DATA_PROVIDERS.flatMap((provider) =>
  provider.fields.map((field) => field.envKey)
);

const i18n = defineMessages({
  introTitle: {
    id: 'patentDataKeys.introTitle',
    defaultMessage: 'Direct-to-Office Patent Data',
  },
  introDescription: {
    id: 'patentDataKeys.introDescription',
    defaultMessage:
      'PatBeam connects directly from your machine to patent offices — no FlowLeap login required. Keys are stored encrypted in your system keychain.',
  },
  keylessTitle: {
    id: 'patentDataKeys.keylessTitle',
    defaultMessage: 'Always active without keys',
  },
  keylessDescription: {
    id: 'patentDataKeys.keylessDescription',
    defaultMessage:
      'OpenAlex non-patent literature, arXiv & Semantic Scholar academic search, and local Word (.docx) / PDF craft tools work out of the box.',
  },
  firmNote: {
    id: 'patentDataKeys.firmNote',
    defaultMessage:
      'Working at a firm using PatLeap? Connect the PatLeap MCP extension to use your firm’s shared EPO, USPTO, and DPMA keys automatically without distributing individual credentials.',
  },
  configured: {
    id: 'patentDataKeys.configured',
    defaultMessage: 'Configured',
  },
  notSet: {
    id: 'patentDataKeys.notSet',
    defaultMessage: 'Not set',
  },
  optionalBadge: {
    id: 'patentDataKeys.optionalBadge',
    defaultMessage: 'Optional',
  },
  save: {
    id: 'patentDataKeys.save',
    defaultMessage: 'Save to Keychain',
  },
  saving: {
    id: 'patentDataKeys.saving',
    defaultMessage: 'Saving…',
  },
  clear: {
    id: 'patentDataKeys.clear',
    defaultMessage: 'Remove',
  },
  savedPlaceholder: {
    id: 'patentDataKeys.savedPlaceholder',
    defaultMessage: 'Stored in system keychain — enter a new value to replace',
  },
  savedToast: {
    id: 'patentDataKeys.savedToast',
    defaultMessage: '{name} credentials saved to system keychain.',
  },
  clearedToast: {
    id: 'patentDataKeys.clearedToast',
    defaultMessage: '{name} credentials removed.',
  },
  saveFailed: {
    id: 'patentDataKeys.saveFailed',
    defaultMessage: 'Failed to update credentials for {name}.',
  },
  missingRequired: {
    id: 'patentDataKeys.missingRequired',
    defaultMessage: 'Enter all fields for {name} before saving.',
  },
});

export default function PatentDataKeysSection() {
  const intl = useIntl();
  const { read, upsert, remove, extensionsList, addExtension, getExtensions } = useConfig();

  const [configuredMap, setConfiguredMap] = useState<Record<string, boolean>>({});
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const [busyProviderId, setBusyProviderId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const loadKeyStatuses = useCallback(async () => {
    setLoading(true);
    try {
      const entries = await Promise.all(
        ALL_PATENT_DATA_ENV_KEYS.map(async (envKey) => {
          const val = await read(envKey, true);
          return [envKey, hasConfiguredSecret(val)] as const;
        })
      );
      setConfiguredMap(Object.fromEntries(entries));
    } finally {
      setLoading(false);
    }
  }, [read]);

  useEffect(() => {
    void loadKeyStatuses();
  }, [loadKeyStatuses]);

  const syncPatBeamExtensionEnvKeys = useCallback(
    async (nextConfiguredMap: Record<string, boolean>) => {
      const currentExtensions =
        extensionsList.length > 0 ? extensionsList : await getExtensions(true);
      const existing = currentExtensions.find((ext) => ext.name === PATENT_DATA_EXTENSION_NAME);

      const configuredPatentKeys = ALL_PATENT_DATA_ENV_KEYS.filter((k) => nextConfiguredMap[k]);
      const preservedExtraKeys =
        existing && 'env_keys' in existing && Array.isArray(existing.env_keys)
          ? existing.env_keys.filter((k) => !ALL_PATENT_DATA_ENV_KEYS.includes(k))
          : [];
      const nextEnvKeys = [...preservedExtraKeys, ...configuredPatentKeys];

      const updatedConfig: ExtensionConfig =
        existing && existing.type === 'stdio'
          ? {
              type: 'stdio',
              name: existing.name,
              description: existing.description,
              cmd: existing.cmd,
              args: existing.args,
              env_keys: nextEnvKeys,
              timeout: existing.timeout,
              bundled: existing.bundled,
              available_tools: existing.available_tools,
            }
          : {
              type: 'stdio',
              name: PATENT_DATA_EXTENSION_NAME,
              description:
                'Local zero-login patent tools: EPO OPS, USPTO ODP, optional DPMA, keyless OpenAlex NPL & arXiv, patent figures, examiner baseline, and local Word (.docx) / PDF craft tools.',
              cmd: 'patbeam-mcp',
              args: [],
              env_keys: nextEnvKeys,
              timeout: 300,
              bundled: true,
            };

      await addExtension(PATENT_DATA_EXTENSION_NAME, updatedConfig, existing?.enabled ?? true);
    },
    [addExtension, extensionsList, getExtensions]
  );

  const handleSaveProvider = async (provider: PatentDataProviderSpec) => {
    const missingField = provider.fields.find(
      (field) => !(drafts[field.envKey]?.trim()) && !configuredMap[field.envKey]
    );
    if (missingField) {
      toast.error(intl.formatMessage(i18n.missingRequired, { name: provider.name }));
      return;
    }

    const fieldsToSave = provider.fields.filter((field) => drafts[field.envKey]?.trim());
    if (fieldsToSave.length === 0) {
      return;
    }

    setBusyProviderId(provider.id);
    try {
      for (const field of fieldsToSave) {
        await upsert(field.envKey, drafts[field.envKey].trim(), true);
      }

      const nextConfigured = { ...configuredMap };
      for (const field of fieldsToSave) {
        nextConfigured[field.envKey] = true;
      }

      await syncPatBeamExtensionEnvKeys(nextConfigured);
      setConfiguredMap(nextConfigured);
      setDrafts((prev) => {
        const next = { ...prev };
        for (const field of fieldsToSave) {
          delete next[field.envKey];
        }
        return next;
      });
      toast.success(intl.formatMessage(i18n.savedToast, { name: provider.name }));
    } catch (error) {
      console.error(`Failed to save credentials for ${provider.id}:`, error);
      toast.error(intl.formatMessage(i18n.saveFailed, { name: provider.name }));
    } finally {
      setBusyProviderId(null);
    }
  };

  const handleClearProvider = async (provider: PatentDataProviderSpec) => {
    setBusyProviderId(provider.id);
    try {
      const nextConfigured = { ...configuredMap };
      for (const field of provider.fields) {
        nextConfigured[field.envKey] = false;
      }

      // Update extension env_keys BEFORE removing from keychain so Goose never
      // tries to spawn patbeam-mcp with a missing required env_key.
      await syncPatBeamExtensionEnvKeys(nextConfigured);

      for (const field of provider.fields) {
        if (configuredMap[field.envKey]) {
          await remove(field.envKey, true);
        }
      }

      setConfiguredMap(nextConfigured);
      setDrafts((prev) => {
        const next = { ...prev };
        for (const field of provider.fields) {
          delete next[field.envKey];
        }
        return next;
      });
      toast.success(intl.formatMessage(i18n.clearedToast, { name: provider.name }));
    } catch (error) {
      console.error(`Failed to clear credentials for ${provider.id}:`, error);
      toast.error(intl.formatMessage(i18n.saveFailed, { name: provider.name }));
    } finally {
      setBusyProviderId(null);
    }
  };

  return (
    <div className="space-y-4 pr-4 pb-8 mt-1">
      <Card className="rounded-lg border-border-primary">
        <CardHeader className="pb-3">
          <div className="flex items-start gap-3">
            <KeyRound className="h-5 w-5 text-text-secondary flex-shrink-0 mt-0.5" />
            <div className="space-y-1">
              <CardTitle className="text-base">{intl.formatMessage(i18n.introTitle)}</CardTitle>
              <CardDescription>{intl.formatMessage(i18n.introDescription)}</CardDescription>
            </div>
          </div>
        </CardHeader>
        <CardContent className="space-y-3 pt-0">
          <div className="flex items-start gap-2.5 rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2.5 text-sm">
            <Sparkles className="h-4 w-4 text-emerald-600 dark:text-emerald-400 flex-shrink-0 mt-0.5" />
            <div>
              <span className="font-medium text-text-primary">
                {intl.formatMessage(i18n.keylessTitle)}:
              </span>{' '}
              <span className="text-text-secondary">
                {intl.formatMessage(i18n.keylessDescription)}
              </span>
            </div>
          </div>
          <p className="text-xs text-text-secondary flex items-start gap-2 px-1">
            <Lock className="h-3.5 w-3.5 flex-shrink-0 mt-0.5" />
            <span>{intl.formatMessage(i18n.firmNote)}</span>
          </p>
        </CardContent>
      </Card>

      <div className="space-y-3">
        {PATENT_DATA_PROVIDERS.map((provider) => {
          const allConfigured = provider.fields.every((field) => configuredMap[field.envKey]);
          const anyConfigured = provider.fields.some((field) => configuredMap[field.envKey]);
          const hasDraftInput = provider.fields.some((field) => Boolean(drafts[field.envKey]?.trim()));
          const isBusy = busyProviderId === provider.id;

          return (
            <Card key={provider.id} className="rounded-lg border-border-primary">
              <CardHeader className="pb-3">
                <div className="flex items-start justify-between gap-4">
                  <div className="min-w-0">
                    <div className="flex items-center gap-2 flex-wrap">
                      <CardTitle className="text-base">{provider.name}</CardTitle>
                      {provider.optional && (
                        <span className="px-2 py-0.5 text-[11px] font-medium rounded-full bg-background-secondary text-text-secondary border border-border-primary">
                          {intl.formatMessage(i18n.optionalBadge)}
                        </span>
                      )}
                    </div>
                    <CardDescription className="mt-1">{provider.subtitle}</CardDescription>
                    {provider.portalUrl && provider.portalLabel && (
                      <button
                        type="button"
                        onClick={() => void window.electron.openExternal(provider.portalUrl!)}
                        className="mt-1.5 inline-flex items-center gap-1 text-xs text-blue-600 dark:text-blue-400 hover:underline"
                      >
                        {provider.portalLabel}
                        <ExternalLink className="h-3 w-3" />
                      </button>
                    )}
                  </div>

                  <div className="flex-shrink-0">
                    {loading ? (
                      <span className="text-xs text-text-secondary">…</span>
                    ) : allConfigured ? (
                      <span className="inline-flex items-center gap-1.5 rounded-full bg-emerald-500/15 px-2.5 py-1 text-xs font-medium text-emerald-700 dark:text-emerald-300">
                        <CheckCircle2 className="h-3.5 w-3.5" />
                        {intl.formatMessage(i18n.configured)}
                      </span>
                    ) : (
                      <span className="inline-flex items-center gap-1.5 rounded-full bg-background-secondary px-2.5 py-1 text-xs font-medium text-text-secondary">
                        <Circle className="h-3 w-3" />
                        {intl.formatMessage(i18n.notSet)}
                      </span>
                    )}
                  </div>
                </div>
              </CardHeader>

              <CardContent className="space-y-3 pt-0">
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  {provider.fields.map((field) => {
                    const isSet = Boolean(configuredMap[field.envKey]);
                    const isVisible = Boolean(revealed[field.envKey]);
                    return (
                      <div key={field.envKey} className="space-y-1">
                        <label
                          htmlFor={`patent-key-${field.envKey}`}
                          className="text-xs font-medium text-text-secondary flex items-center justify-between"
                        >
                          <span>{field.label}</span>
                          <span className="font-mono text-[10px] opacity-70">{field.envKey}</span>
                        </label>
                        <div className="relative">
                          <Input
                            id={`patent-key-${field.envKey}`}
                            type={field.sensitive && !isVisible ? 'password' : 'text'}
                            value={drafts[field.envKey] ?? ''}
                            onChange={(e) =>
                              setDrafts((prev) => ({
                                ...prev,
                                [field.envKey]: e.target.value,
                              }))
                            }
                            placeholder={
                              isSet
                                ? intl.formatMessage(i18n.savedPlaceholder)
                                : field.placeholder
                            }
                            disabled={isBusy}
                            autoComplete="off"
                            className={field.sensitive ? 'pr-9 font-mono text-xs' : 'font-mono text-xs'}
                          />
                          {field.sensitive && (
                            <button
                              type="button"
                              onClick={() =>
                                setRevealed((prev) => ({
                                  ...prev,
                                  [field.envKey]: !prev[field.envKey],
                                }))
                              }
                              className="absolute right-2.5 top-1/2 -translate-y-1/2 text-text-secondary hover:text-text-primary"
                              aria-label={isVisible ? 'Hide value' : 'Show value'}
                            >
                              {isVisible ? (
                                <EyeOff className="h-3.5 w-3.5" />
                              ) : (
                                <Eye className="h-3.5 w-3.5" />
                              )}
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>

                <div className="flex items-center justify-end gap-2 pt-1">
                  {anyConfigured && (
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={isBusy}
                      onClick={() => void handleClearProvider(provider)}
                      className="text-text-secondary hover:text-red-600 dark:hover:text-red-400"
                    >
                      <Trash2 className="h-3.5 w-3.5 mr-1.5" />
                      {intl.formatMessage(i18n.clear)}
                    </Button>
                  )}
                  <Button
                    size="sm"
                    disabled={isBusy || !hasDraftInput}
                    onClick={() => void handleSaveProvider(provider)}
                  >
                    {isBusy
                      ? intl.formatMessage(i18n.saving)
                      : intl.formatMessage(i18n.save)}
                  </Button>
                </div>
              </CardContent>
            </Card>
          );
        })}
      </div>
    </div>
  );
}
