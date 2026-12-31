/// Provider-neutral stream events, usage accounting, compaction responses, and `TextResponse`.
pub mod events;
/// Finish reasons, stop details, and partial responses for incomplete answers.
pub mod finish;
pub mod ids;
/// Media asset model (`MediaAsset`, `MediaSource`, `MediaKind`) and MIME-type sniffing helpers.
pub mod media;
/// Conversation messages (`Message`) and typed content parts.
pub mod messages;
pub mod native_options;
/// Request options, HTTP configuration, timeouts, caching policies, capabilities, and compatibility flags.
pub mod options;
/// Language-model `TextRequest` builder enforcing prompt-xor-messages at compile time.
pub mod request;
/// Wire tool declarations, namespaces, choices, mid-conversation tool changes, and freeform grammars.
pub mod tools;
