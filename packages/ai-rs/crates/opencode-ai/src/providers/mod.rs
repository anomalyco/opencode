//! Built-in AI providers, each behind its own Cargo feature flag and standalone file so
//! parallel provider PRs do not conflict.

#[cfg(feature = "alibaba")]
pub mod alibaba;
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
#[cfg(feature = "meta")]
pub mod meta;
#[cfg(feature = "minimax")]
pub mod minimax;
#[cfg(feature = "moonshot")]
pub mod moonshot;
#[cfg(feature = "openai-compatible")]
pub mod openai_compatible;
#[cfg(feature = "opencode")]
pub mod opencode;
#[cfg(feature = "typesafe-ai")]
pub mod typesafe_ai;
#[cfg(feature = "zai")]
pub mod zai;
#[cfg(feature = "zai-coding-plan")]
pub mod zai_coding_plan;
