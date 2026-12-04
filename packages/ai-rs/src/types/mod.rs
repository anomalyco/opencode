//! The data model, mirroring the JSON the TypeScript package encodes.

mod content;
mod error;
mod event;
mod message;
mod tool;
mod usage;

pub use content::*;
pub use error::*;
pub use event::*;
pub use message::*;
pub use tool::*;
pub use usage::*;

/// Provider-specific data on parts, events and usage, keyed by the provider's metadata key (`openai`,
/// `anthropic`, ...).
pub type ProviderMetadata = indexmap::IndexMap<String, serde_json::Map<String, serde_json::Value>>;
