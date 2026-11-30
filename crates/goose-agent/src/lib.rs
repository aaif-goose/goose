//! **Renamed:** This crate has moved to [`oi-kit-agent`](https://crates.io/crates/oi-kit-agent). This final release retains the existing API; update your dependency and imports to migrate.

pub mod bang_command;
pub mod command;
pub mod empty_response;
pub mod events;
pub mod exit_on_error;
#[cfg(not(target_arch = "wasm32"))]
pub mod extension;
pub mod inference;
pub mod machine;
pub mod max_turns;
pub mod operation;
pub mod skills;
pub mod slash_command;
pub mod steer;
pub mod subagent;
pub mod tool;
pub mod tool_approval;
pub mod tool_call_state;
pub mod unhandled_tool_calls;

#[cfg(not(target_arch = "wasm32"))]
pub mod action_required_manager;
#[cfg(not(target_arch = "wasm32"))]
pub mod subprocess;
#[cfg(not(target_arch = "wasm32"))]
pub mod tool_visibility;
