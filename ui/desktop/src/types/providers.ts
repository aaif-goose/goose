import type { ProviderInventoryModelDto } from '@aaif/goose-acp-client';

export type ProviderType = 'Builtin' | 'Declarative' | 'Custom' | 'Catalog';

export type ThinkingEffort = 'off' | 'low' | 'medium' | 'high' | 'max';

export type ConfigKey = {
  default?: string | null;
  device_code_flow?: boolean;
  name: string;
  oauth_flow: boolean;
  primary?: boolean;
  required: boolean;
  secret: boolean;
};

export type ProviderMetadata = {
  config_keys: ConfigKey[];
  provider_managed_model?: string | null;
  suggested_model?: string | null;
  description: string;
  display_name: string;
  model_doc_link: string;
  name: string;
  setup_steps?: string[];
};

export type ProviderDetails = {
  is_configured: boolean;
  is_available: boolean;
  is_refreshing?: boolean;
  last_refresh_error?: string | null;
  supports_refresh?: boolean;
  visible_in_setup: boolean;
  deprecated: boolean;
  replacement?: string | null;
  metadata: ProviderMetadata;
  models?: ProviderInventoryModelDto[];
  name: string;
  provider_type: ProviderType;
  featured: boolean;
  uses_acp: boolean;
  saved_model?: string | null;
};

export type UpdateCustomProviderRequest = {
  api_key: string;
  api_url: string;
  base_path?: string | null;
  catalog_provider_id?: string | null;
  display_name: string;
  engine: string;
  headers?: Record<string, string> | null;
  models: string[];
  preserves_thinking?: boolean | null;
  requires_auth: boolean;
  supports_streaming?: boolean | null;
  toolshim: boolean;
};
