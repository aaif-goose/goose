//! **Renamed:** This crate has moved to [`goose-acp-types`](https://crates.io/crates/goose-acp-types). This final release retains the existing API; update your dependency and imports to migrate.
//!
//! Shared Goose ACP wire types.
//!
//! These wire types keep a single source of truth for Goose's custom
//! `_goose/*` JSON-RPC methods.

pub mod custom_notifications;
pub mod custom_requests;
