//! Built-in AI providers, each behind its own Cargo feature flag and standalone file so
//! parallel provider PRs do not conflict.

#[cfg(feature = "amazon-bedrock")]
pub mod amazon_bedrock;
#[cfg(feature = "anthropic")]
pub mod anthropic;
#[cfg(feature = "anthropic-compatible")]
pub mod anthropic_compatible;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "baseten")]
pub mod baseten;
#[cfg(feature = "decision")]
pub mod decisions;
#[cfg(feature = "embedding")]
pub mod embeddings;
#[cfg(feature = "openai-compatible")]
pub mod openai_compatible;
#[cfg(feature = "opencode")]
pub mod opencode;
#[cfg(feature = "typesafe-ai")]
pub mod typesafe_ai;
