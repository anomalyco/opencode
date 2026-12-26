//! Derives crate-internal `cfg` flags from Cargo feature combinations so feature-gated
//! helpers stay in sync without repeating long `#[cfg(any(feature = ...))]` lists.

use std::env;

const ANTHROPIC_MESSAGES_PROVIDERS: &[&str] = &[
    "ALIBABA",
    "AMAZON_BEDROCK",
    "ANTHROPIC",
    "ANTHROPIC_COMPATIBLE",
    "AZURE",
    "CLOUDFLARE_AI_GATEWAY",
    "GOOGLE_VERTEX",
    "META",
    "MINIMAX",
    "MOONSHOT",
    "OPENCODE",
    "VERCEL_AI_GATEWAY",
    "ZAI_CODING_PLAN",
];

const OPENAI_CHAT_PROVIDERS: &[&str] = &[
    "ALIBABA",
    "AMAZON_BEDROCK",
    "AZURE",
    "BASETEN",
    "CEREBRAS",
    "CLOUDFLARE_AI_GATEWAY",
    "CLOUDFLARE_WORKERS_AI",
    "COHERE",
    "DEEPINFRA",
    "DEEPSEEK",
    "DIGITALOCEAN",
    "FIREWORKS",
    "GOOGLE_VERTEX",
    "GROQ",
    "META",
    "MINIMAX",
    "MOONSHOT",
    "OPENAI",
    "OPENAI_COMPATIBLE",
    "OPENCODE",
    "OPENROUTER",
    "TOGETHERAI",
    "VENICE",
    "VERCEL_AI_GATEWAY",
    "XAI",
    "ZAI",
    "ZAI_CODING_PLAN",
];

const OPEN_RESPONSES_PROVIDERS: &[&str] = &[
    "ALIBABA",
    "AMAZON_BEDROCK",
    "CLOUDFLARE_AI_GATEWAY",
    "DIGITALOCEAN",
    "GOOGLE_VERTEX",
    "META",
    "MINIMAX",
    "MOONSHOT",
    "OPENAI_COMPATIBLE",
    "OPENROUTER",
    "VENICE",
    "VERCEL_AI_GATEWAY",
    "XAI",
    "ZAI_CODING_PLAN",
];

const OTHER_LANGUAGE_PROVIDERS: &[&str] = &["GOOGLE", "MISTRAL", "COHERE"];

const MEDIA_ONLY_PROVIDERS: &[&str] = &[
    "ASSEMBLYAI",
    "BYTEPLUS",
    "CARTESIA",
    "DEEPGRAM",
    "ELEVENLABS",
    "TYPESAFE_AI",
    "VOLCENGINE",
];

fn has_feature(name: &str) -> bool {
    env::var_os(format!("CARGO_FEATURE_{name}")).is_some()
}

fn any_feature(names: &[&str]) -> bool {
    names.iter().any(|name| has_feature(name))
}

fn emit(cfg: &str, active: bool) {
    println!("cargo::rustc-check-cfg=cfg({cfg})");
    if active {
        println!("cargo::rustc-cfg={cfg}");
    }
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let proto_anthropic_messages = any_feature(ANTHROPIC_MESSAGES_PROVIDERS);
    let proto_openai_chat = any_feature(OPENAI_CHAT_PROVIDERS);
    let any_open_responses_provider = any_feature(OPEN_RESPONSES_PROVIDERS);
    let proto_open_responses = any_open_responses_provider || has_feature("OPENAI_RESPONSES");
    let any_language_provider = proto_anthropic_messages
        || proto_openai_chat
        || any_open_responses_provider
        || any_feature(OTHER_LANGUAGE_PROVIDERS);
    let any_language_protocol = any_language_provider || has_feature("OPENAI_RESPONSES");
    let any_provider = any_language_provider || any_feature(MEDIA_ONLY_PROVIDERS);
    let any_media_http = any_feature(&["SPEECH", "TRANSCRIPTION"]);
    let any_queued_media = any_feature(&["IMAGE", "VIDEO", "TRANSCRIPTION"]);
    let any_media_modality = any_feature(&["IMAGE", "VIDEO", "SPEECH", "TRANSCRIPTION"]);
    let any_protocol = any_language_protocol
        || any_media_modality
        || any_feature(&["DECISION", "EMBEDDING", "EXPERIMENTAL"]);

    emit("proto_anthropic_messages", proto_anthropic_messages);
    emit("proto_openai_chat", proto_openai_chat);
    emit("proto_open_responses", proto_open_responses);
    emit("any_language_protocol", any_language_protocol);
    emit("any_provider", any_provider);
    emit("any_media_http", any_media_http);
    emit("any_queued_media", any_queued_media);
    emit("any_media_modality", any_media_modality);
    emit("any_protocol", any_protocol);
}
