//! Pure wire protocol modules.
//!
//! Parallel PRs add one standalone file per protocol (e.g. `openai_responses.rs`,
//! `anthropic_messages.rs`, `gemini.rs`, `bedrock_converse.rs`) and register a single
//! `pub mod` line here.

pub mod anthropic_messages;
pub mod anthropic_threads;
pub mod openai_chat;
pub mod prepare;
pub mod shared;
