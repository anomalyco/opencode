//! Pure wire protocol modules.
//!
//! Parallel PRs add one standalone file per protocol (e.g. `openai_responses.rs`,
//! `anthropic_messages.rs`, `gemini.rs`, `bedrock_converse.rs`) and register a single
//! `pub mod` line here.

#[cfg(feature = "alibaba")]
pub mod alibaba_chat;
#[cfg(feature = "alibaba")]
pub mod alibaba_messages;
#[cfg(feature = "alibaba")]
pub mod alibaba_responses;
pub mod anthropic_messages;
pub mod anthropic_threads;
#[cfg(feature = "amazon-bedrock")]
pub mod bedrock_converse;
#[cfg(feature = "decision")]
pub mod cloudflare_run_decisions;
#[cfg(feature = "experimental")]
pub mod cloudflare_run_extraction;
pub mod cohere_chat;
#[cfg(feature = "vercel-ai-gateway")]
pub(crate) mod gateway;
#[cfg(feature = "google")]
pub mod gemini;
#[cfg(feature = "decision")]
pub mod google_decisions;
#[cfg(feature = "embedding")]
pub mod google_embed_content;
#[cfg(feature = "google")]
pub mod google_interactions;
#[cfg(feature = "embedding")]
pub mod google_vertex_embed_content;
#[cfg(feature = "embedding")]
pub mod google_vertex_predict_embeddings;
#[cfg(feature = "meta")]
pub mod meta_messages;
#[cfg(feature = "meta")]
pub mod meta_responses;
pub mod mistral_chat;
pub mod open_responses;
pub mod openai_chat;
#[cfg(feature = "decision")]
pub mod openai_decisions;
#[cfg(feature = "embedding")]
pub mod openai_embeddings;
pub(crate) mod openai_freeform;
pub mod prepare;
#[cfg(any(
    feature = "alibaba",
    feature = "meta",
    feature = "minimax",
    feature = "moonshot",
    feature = "zai-coding-plan"
))]
pub(crate) mod regional_responses;
pub(crate) mod regional_shared;
pub mod shared;
#[cfg(feature = "decision")]
pub mod system_one;
pub mod venice_chat;
pub mod xai_responses;
#[cfg(feature = "zai")]
pub mod zai_chat;
#[cfg(feature = "zai-coding-plan")]
pub mod zai_messages;
