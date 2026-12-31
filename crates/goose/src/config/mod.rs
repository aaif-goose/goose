pub mod base;
pub mod commands;
pub mod declarative_providers;
mod experiments;
pub mod extension_install;
pub mod extensions;
mod migrations;
pub mod paths;
pub mod permission;
pub mod providers;
pub mod search_path;
pub mod signup_openrouter;
pub mod signup_tetrate;
pub mod tls;

pub use crate::agents::ExtensionConfig;
pub use base::{merge_config_values, Config, ConfigError};
pub use commands::{load_configured_commands, ConfiguredCommand, COMMANDS_CONFIG_KEY};
pub use declarative_providers::DeclarativeProviderConfig;
pub use experiments::ExperimentManager;
pub use extensions::{
    get_all_extension_names, get_all_extensions, get_available_extensions, get_enabled_extensions,
    get_extension_by_name, get_warnings, is_extension_enabled, remove_extension,
    resolve_extensions_for_new_session, set_extension, set_extension_enabled, ExtensionEntry,
};
pub use oi_kit_providers::goose_mode::GooseMode;
pub use permission::PermissionManager;
pub use signup_openrouter::configure_openrouter;
pub use signup_tetrate::configure_tetrate;

pub use extensions::DEFAULT_DISPLAY_NAME;
pub use extensions::DEFAULT_EXTENSION;
pub use extensions::DEFAULT_EXTENSION_DESCRIPTION;
pub use extensions::DEFAULT_EXTENSION_TIMEOUT;
pub use providers::{
    clear_active_provider, configured_model_for_provider, get_active_model, get_active_provider,
    get_provider_entry, mark_provider_set_up, model_is_selectable, provider_entry_ids,
    provider_is_set_up, remove_provider_entry, set_active_provider, set_provider_entry,
    ProviderEntry,
};
