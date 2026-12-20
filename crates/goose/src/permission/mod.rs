pub mod permission_inspector;
pub mod permission_judge;
pub mod permission_store;
pub(crate) mod shell_policy;

/// Identifies a shell-policy prompt that must not be answered automatically.
pub fn is_shell_policy_confirmation(prompt: Option<&str>) -> bool {
    prompt == Some(shell_policy::APPROVAL_PROMPT)
}

pub use oi_kit_providers::permission::{Permission, PermissionConfirmation};
pub mod permission_confirmation {
    pub use oi_kit_providers::permission::PrincipalType;
}
pub use permission_inspector::PermissionInspector;
pub use permission_store::ToolPermissionStore;
