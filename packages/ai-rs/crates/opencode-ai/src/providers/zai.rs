//! Z.AI standard API provider ([`Zai`]).
//!
//! Port of `packages/ai/src/providers/zai.ts`.

use crate::api::ApiKind;
use crate::protocols::zai_chat;
use crate::provider::{AuthSource, Provider};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.z.ai/api/paas/v4";

#[cfg(feature = "image")]
pub use crate::protocols::zai_images::ZaiImageOptions;
pub use crate::schema::provider_options::ZaiChatOptions;

define_provider_handle! {
    /// Typed Z.AI standard provider handle serving Chat Completions and Z.AI images.
    pub struct Zai;
}
impl_provider_default_from_env!(Zai);
impl_provider_language!(Zai);
impl_provider_named_api!(
    Zai,
    chat,
    ApiKind::Language,
    "chat-completions",
    "Build a Z.AI Chat Completions model."
);
impl_provider_image!(Zai);

impl Zai {
    /// Build the Z.AI standard provider reading `ZAI_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        let mut pb = Provider::builder("zai")
            .auth(AuthSource::bearer_env(["ZAI_API_KEY"]))
            .api(zai_chat::api().with(|o| {
                o.base_url = Some(DEFAULT_BASE_URL.to_owned());
            }));
        #[cfg(feature = "image")]
        {
            pb = pb.api(crate::protocols::zai_images::api().with(|o| {
                o.base_url = Some(DEFAULT_BASE_URL.to_owned());
            }));
        }
        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::zai().clone());
        }
        Self::from_provider(pb.build_builtin())
    }
}
