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
#[cfg(feature = "transcription")]
pub mod assemblyai_transcription;
#[cfg(feature = "amazon-bedrock")]
pub mod bedrock_converse;
#[cfg(feature = "speech")]
pub mod cartesia_speech;
#[cfg(feature = "decision")]
pub mod cloudflare_run_decisions;
#[cfg(feature = "experimental")]
pub mod cloudflare_run_extraction;
pub mod cohere_chat;
#[cfg(feature = "speech")]
pub mod deepgram_speech;
#[cfg(feature = "transcription")]
pub mod deepgram_transcription;
#[cfg(feature = "speech")]
pub mod elevenlabs_speech;
#[cfg(feature = "transcription")]
pub mod elevenlabs_transcription;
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
#[cfg(any(feature = "speech", feature = "transcription"))]
pub(crate) mod google_media;
#[cfg(feature = "speech")]
pub mod google_speech;
#[cfg(feature = "transcription")]
pub mod google_transcription;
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
#[cfg(feature = "speech")]
pub mod openai_speech;
#[cfg(feature = "transcription")]
pub mod openai_transcription;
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
#[cfg(feature = "transcription")]
pub(crate) mod speaker_turns;
#[cfg(feature = "speech")]
pub(crate) mod speech_common;
#[cfg(feature = "decision")]
pub mod system_one;
pub(crate) mod tool_stream;
pub mod venice_chat;
pub mod xai_responses;
#[cfg(feature = "zai")]
pub mod zai_chat;
#[cfg(feature = "zai-coding-plan")]
pub mod zai_messages;
