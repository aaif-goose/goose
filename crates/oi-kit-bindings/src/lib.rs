//! Python and Kotlin bindings for the Open Intelligence Kit (oi-kit).
//!
//! With `--features uniffi` the crate compiles as a `cdylib`/`staticlib` and
//! exposes an in-process API to Python and Kotlin via
//! [uniffi-rs](https://github.com/mozilla/uniffi-rs). The uniffi surface
//! constructs native providers, streams completions, and runs host-driven
//! OAuth device-code login (protocol in `oi-kit-providers`; the host owns UI
//! and token storage).

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!("oi_kit");

#[cfg(feature = "uniffi")]
pub mod bindings;

#[cfg(feature = "uniffi")]
pub mod observability;
