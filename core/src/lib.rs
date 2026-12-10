//! Ugli's platform-neutral editing engine.
//!
//! Host capabilities belong behind interfaces at the UniFFI boundary. This crate
//! must not import UI or Apple frameworks; future editing modules remain usable
//! by other host applications.

pub mod agent_server;
pub mod ai;
pub mod api;
pub mod audio;
pub mod catalog;
pub mod cutlist;
pub mod engine;
pub mod events;
pub mod export;
pub mod graphics;
pub mod history;
pub mod lifecycle;
pub mod media;
pub mod memory;
pub mod model;
pub mod onnx_runtime;
pub mod physics;
pub mod pipeline;
pub mod project;
pub mod recording;
pub mod render;
pub mod rulebook;
pub mod rules;
pub mod settings;
pub mod setup_wizard;
pub mod time;
pub mod tools;
pub mod transcribe;
pub mod typography;

#[cfg(feature = "ffi")]
uniffi::setup_scaffolding!();

/// The engine crate's semantic version, available to every host through UniFFI.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

/// User-facing release version for `ugli-mcp` binaries (set via
/// `UGLI_RELEASE_VERSION` at release build time, falling back to `CARGO_PKG_VERSION`).
pub fn release_version() -> &'static str {
    match option_env!("UGLI_RELEASE_VERSION") {
        Some(v) if !v.is_empty() => v,
        _ => env!("CARGO_PKG_VERSION"),
    }
}

#[cfg(test)]
mod tests {
    use super::core_version;

    #[test]
    fn reports_the_crate_version() {
        assert_eq!(core_version(), env!("CARGO_PKG_VERSION"));
    }
}

pub mod captions;
