//! Pure wire protocol modules.
//!
//! Parallel PRs add one standalone file per protocol (e.g. `openai_responses.rs`,
//! `anthropic_messages.rs`, `gemini.rs`, `bedrock_converse.rs`) and register a single
//! `pub mod` line here.

pub mod anthropic_messages;
pub mod anthropic_threads;
#[cfg(feature = "amazon-bedrock")]
pub mod bedrock_converse;
#[cfg(feature = "decision")]
pub mod cloudflare_run_decisions;
#[cfg(feature = "experimental")]
pub mod cloudflare_run_extraction;
#[cfg(feature = "decision")]
pub mod google_decisions;
#[cfg(feature = "embedding")]
pub mod google_embed_content;
#[cfg(feature = "embedding")]
pub mod google_vertex_embed_content;
#[cfg(feature = "embedding")]
pub mod google_vertex_predict_embeddings;
pub mod openai_chat;
#[cfg(feature = "decision")]
pub mod openai_decisions;
#[cfg(feature = "embedding")]
pub mod openai_embeddings;
pub mod prepare;
pub mod shared;
#[cfg(feature = "decision")]
pub mod system_one;
