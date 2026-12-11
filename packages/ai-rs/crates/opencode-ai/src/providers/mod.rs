//! Built-in AI providers, each behind its own Cargo feature flag and standalone file so
//! parallel provider PRs do not conflict.

#[cfg(feature = "anthropic")]
pub mod anthropic;
#[cfg(feature = "anthropic-compatible")]
pub mod anthropic_compatible;
#[cfg(feature = "openai-compatible")]
pub mod openai_compatible;
#[cfg(feature = "opencode")]
pub mod opencode;
