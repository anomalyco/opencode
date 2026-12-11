//! Convenience subpath alias for Anthropic Messages on Google Vertex AI.
//!
//! Mirrors `@opencode/ai/providers/google-vertex-messages`
//! (`packages/ai/src/providers/google-vertex-messages.ts`).

use crate::error::Result;
use crate::provider::{Model, ModelDefinition};

pub use crate::providers::google_vertex::{VertexProviderBuilder, provider};

/// Build an Anthropic Messages [`Model`] on Google Vertex AI from a configured
/// [`VertexProviderBuilder`].
pub fn model(
    builder: VertexProviderBuilder,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Result<Model> {
    builder.model_with(model_id, ModelDefinition::api("messages"))
}
