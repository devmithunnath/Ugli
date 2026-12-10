//! Provider-neutral AI boundary. No provider is enabled or called by this module.
pub mod cut_analysis;
pub mod limiter;
pub mod mapping;
pub mod provider;
pub mod schemas;
pub mod validation;

#[cfg(any(test, feature = "test-support"))]
pub mod mock;
