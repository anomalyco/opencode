//! Wire protocols — each protocol lives in its own file so parallel PRs do not conflict.

#[cfg(feature = "alibaba")]
pub mod alibaba_chat;
#[cfg(feature = "image")]
pub mod alibaba_images;
#[cfg(feature = "alibaba")]
pub mod alibaba_messages;
#[cfg(feature = "alibaba")]
pub mod alibaba_responses;
#[cfg(any(
    feature = "alibaba",
    feature = "amazon-bedrock",
    feature = "anthropic",
    feature = "anthropic-compatible",
    feature = "azure",
    feature = "cloudflare-ai-gateway",
    feature = "google-vertex",
    feature = "meta",
    feature = "minimax",
    feature = "moonshot",
    feature = "opencode",
    feature = "vercel-ai-gateway",
    feature = "zai-coding-plan"
))]
pub mod anthropic_messages;
#[cfg(any(
    feature = "alibaba",
    feature = "amazon-bedrock",
    feature = "anthropic",
    feature = "anthropic-compatible",
    feature = "azure",
    feature = "cloudflare-ai-gateway",
    feature = "google-vertex",
    feature = "meta",
    feature = "minimax",
    feature = "moonshot",
    feature = "opencode",
    feature = "vercel-ai-gateway",
    feature = "zai-coding-plan"
))]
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
#[cfg(feature = "image")]
pub mod cloudflare_workers_ai_images;
#[cfg(feature = "cohere")]
pub mod cohere_chat;
#[cfg(any(feature = "openai-responses", feature = "xai"))]
pub mod compaction;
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
#[cfg(feature = "image")]
pub mod google_images;
#[cfg(feature = "google")]
pub mod google_interactions;
#[cfg(feature = "image")]
pub mod google_interactions_images;
#[cfg(feature = "video")]
pub mod google_interactions_video;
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
#[cfg(feature = "image")]
pub mod image_sizing;
#[cfg(any(feature = "image", feature = "video"))]
pub(crate) mod interactions_job;
#[cfg(feature = "image")]
pub mod meta_images;
#[cfg(feature = "meta")]
pub mod meta_messages;
#[cfg(feature = "meta")]
pub mod meta_responses;
#[cfg(feature = "video")]
pub mod meta_video;
#[cfg(feature = "image")]
pub mod minimax_images;
#[cfg(feature = "video")]
pub mod minimax_video;
#[cfg(any(feature = "mistral", feature = "google-vertex"))]
pub mod mistral_chat;
#[cfg(any(feature = "mistral", feature = "google-vertex"))]
pub(crate) mod mistral_content;
#[cfg(any(
    feature = "alibaba",
    feature = "amazon-bedrock",
    feature = "cloudflare-ai-gateway",
    feature = "digitalocean",
    feature = "google-vertex",
    feature = "meta",
    feature = "minimax",
    feature = "moonshot",
    feature = "openai-compatible",
    feature = "openrouter",
    feature = "venice",
    feature = "vercel-ai-gateway",
    feature = "xai",
    feature = "zai-coding-plan"
))]
pub mod open_responses;
#[cfg(any(feature = "openai-responses", feature = "xai"))]
pub(crate) mod open_responses_channel;
#[cfg(any(
    feature = "alibaba",
    feature = "amazon-bedrock",
    feature = "azure",
    feature = "baseten",
    feature = "cerebras",
    feature = "cloudflare-ai-gateway",
    feature = "cloudflare-workers-ai",
    feature = "cohere",
    feature = "deepinfra",
    feature = "deepseek",
    feature = "digitalocean",
    feature = "fireworks",
    feature = "google-vertex",
    feature = "groq",
    feature = "meta",
    feature = "minimax",
    feature = "moonshot",
    feature = "openai",
    feature = "openai-compatible",
    feature = "opencode",
    feature = "openrouter",
    feature = "togetherai",
    feature = "venice",
    feature = "vercel-ai-gateway",
    feature = "xai",
    feature = "zai",
    feature = "zai-coding-plan"
))]
pub mod openai_chat;
#[cfg(feature = "decision")]
pub mod openai_decisions;
#[cfg(feature = "embedding")]
pub mod openai_embeddings;
#[cfg(any(
    test,
    feature = "alibaba",
    feature = "amazon-bedrock",
    feature = "azure",
    feature = "baseten",
    feature = "cerebras",
    feature = "cloudflare-ai-gateway",
    feature = "cloudflare-workers-ai",
    feature = "cohere",
    feature = "deepinfra",
    feature = "deepseek",
    feature = "digitalocean",
    feature = "fireworks",
    feature = "google-vertex",
    feature = "groq",
    feature = "meta",
    feature = "minimax",
    feature = "moonshot",
    feature = "openai",
    feature = "openai-compatible",
    feature = "openai-responses",
    feature = "opencode",
    feature = "openrouter",
    feature = "togetherai",
    feature = "venice",
    feature = "vercel-ai-gateway",
    feature = "xai",
    feature = "zai",
    feature = "zai-coding-plan"
))]
pub(crate) mod openai_freeform;
#[cfg(feature = "image")]
pub mod openai_images;
#[cfg(feature = "openai-responses")]
pub mod openai_responses;

#[cfg(feature = "speech")]
pub mod openai_speech;
#[cfg(feature = "transcription")]
pub mod openai_transcription;
#[cfg(feature = "video")]
pub mod openrouter_video;

pub mod prepare;
#[cfg(any(
    feature = "alibaba",
    feature = "meta",
    feature = "minimax",
    feature = "moonshot",
    feature = "zai",
    feature = "zai-coding-plan"
))]
pub(crate) mod regional_shared;
#[cfg(any(proto_open_responses, feature = "openai-responses"))]
mod responses_reasoning;
#[cfg(feature = "video")]
pub mod seedance_video;
pub mod shared;
#[cfg(feature = "transcription")]
pub(crate) mod speaker_turns;
#[cfg(feature = "speech")]
pub(crate) mod speech_common;
#[cfg(feature = "decision")]
pub mod system_one;
#[cfg(feature = "venice")]
pub mod venice_chat;
#[cfg(feature = "image")]
pub mod xai_images;
#[cfg(feature = "xai")]
pub mod xai_responses;
#[cfg(feature = "speech")]
pub mod xai_speech;
#[cfg(feature = "video")]
pub mod xai_video;
#[cfg(feature = "zai")]
pub mod zai_chat;
#[cfg(feature = "image")]
pub mod zai_images;
#[cfg(feature = "zai-coding-plan")]
pub mod zai_messages;
