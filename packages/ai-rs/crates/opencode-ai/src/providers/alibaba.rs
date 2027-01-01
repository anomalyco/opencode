//! Alibaba Cloud Model Studio provider ([`Alibaba`]).
//!
//! Port of `packages/ai/src/providers/alibaba.ts`.

use serde_json::{Map, json};

use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::{alibaba_chat, alibaba_messages, alibaba_responses};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::Compatibility;
use crate::schema::tools::ToolDefinition;

#[cfg(feature = "image")]
pub use crate::protocols::alibaba_images::AlibabaImageOptions;
#[cfg(feature = "video")]
pub use crate::protocols::alibaba_video::AlibabaVideoOptions;
pub use crate::schema::native_options::{AlibabaChatOptions, AlibabaResponsesOptions};

/// Alibaba Cloud region identifier (`ap-southeast-1`).
pub const REGION_AP_SOUTHEAST_1: &str = "ap-southeast-1";
/// Alibaba Cloud region identifier (`cn-beijing`).
pub const REGION_CN_BEIJING: &str = "cn-beijing";
/// Alibaba Cloud region identifier (`cn-hongkong`).
pub const REGION_CN_HONGKONG: &str = "cn-hongkong";
/// Alibaba Cloud region identifier (`us-east-1`).
pub const REGION_US_EAST_1: &str = "us-east-1";
/// Alibaba Cloud region identifier (`eu-central-1`).
pub const REGION_EU_CENTRAL_1: &str = "eu-central-1";
/// Alibaba Cloud region identifier (`ap-northeast-1`).
pub const REGION_AP_NORTHEAST_1: &str = "ap-northeast-1";

fn shared_host(region: &str) -> Option<&'static str> {
    match region {
        REGION_AP_SOUTHEAST_1 => Some("dashscope-intl.aliyuncs.com"),
        REGION_CN_BEIJING => Some("dashscope.aliyuncs.com"),
        REGION_CN_HONGKONG => Some("cn-hongkong.dashscope.aliyuncs.com"),
        REGION_US_EAST_1 => Some("dashscope-us.aliyuncs.com"),
        _ => None,
    }
}

/// Endpoint placement configuration for Alibaba Model Studio.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct AlibabaConfig {
    /// Region.
    pub region: Option<String>,
    /// Workspace ID.
    pub workspace_id: Option<String>,
    /// Replaces every API's complete base URL, including its version prefix.
    pub base_url: Option<String>,
}

impl std::fmt::Debug for AlibabaConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlibabaConfig")
            .field("region", &self.region)
            .field("workspace_id", &self.workspace_id)
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.base_url.as_deref()),
            )
            .finish()
    }
}

impl AlibabaConfig {
    /// Region.
    pub fn region(region: impl Into<String>) -> Self {
        Self {
            region: Some(region.into()),
            workspace_id: None,
            base_url: None,
        }
    }

    /// Base URL.
    pub fn base_url(base_url: impl Into<String>) -> Self {
        Self {
            region: None,
            workspace_id: None,
            base_url: Some(base_url.into()),
        }
    }

    /// Set workspace ID.
    pub fn workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    /// Return a copy with updated base URL.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }
}

/// Build an Alibaba Model Studio [`Provider`] from explicit placement [`AlibabaConfig`].
///
/// Auth resolves from explicit `.api_key(...)` / `.auth(...)`, then `DASHSCOPE_API_KEY`,
/// then `ALIBABA_API_KEY`.
///
/// Serves `chat-completions` (default), `messages`, and `responses`.
struct AlibabaUrls {
    compatible: String,
    messages: String,
    #[cfg(feature = "image")]
    images: String,
    #[cfg(feature = "video")]
    videos: String,
}

fn urls_for_base(base_url: String) -> AlibabaUrls {
    AlibabaUrls {
        compatible: base_url.clone(),
        messages: base_url.clone(),
        #[cfg(feature = "image")]
        images: base_url.clone(),
        #[cfg(feature = "video")]
        videos: base_url,
    }
}

fn try_build_provider(config: AlibabaConfig) -> Result<Provider> {
    let urls = if let Some(base_url) = config.base_url {
        urls_for_base(base_url)
    } else {
        let region = config.region.as_deref().ok_or_else(|| {
            AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "alibaba".into(),
                },
                "Alibaba requires region or baseURL",
            )
        })?;
        let host = match config.workspace_id.as_deref() {
            Some(ws) => format!("{ws}.{region}.maas.aliyuncs.com"),
            None => shared_host(region)
                .ok_or_else(|| {
                    AiError::new(
                        AiErrorReason::ProviderConfiguration {
                            provider: "alibaba".into(),
                        },
                        format!("Alibaba region {region} requires workspaceID or baseURL"),
                    )
                })?
                .to_owned(),
        };
        urls_for_host(&host)
    };

    Ok(build_alibaba_provider(urls))
}

fn urls_for_host(host: &str) -> AlibabaUrls {
    AlibabaUrls {
        compatible: format!("https://{host}/compatible-mode/v1"),
        messages: format!("https://{host}/apps/anthropic/v1"),
        #[cfg(feature = "image")]
        images: format!("https://{host}/api/v1"),
        // The video API takes the host root; its paths carry the `/api/v1` prefix.
        #[cfg(feature = "video")]
        videos: format!("https://{host}"),
    }
}

fn build_alibaba_provider(urls: AlibabaUrls) -> Provider {
    let pb = Provider::builder("alibaba")
        .auth(AuthSource::bearer_env([
            "DASHSCOPE_API_KEY",
            "ALIBABA_API_KEY",
        ]))
        .api(alibaba_chat::api().with(|o| {
            o.base_url = Some(urls.compatible.clone());
        }))
        .api(alibaba_messages::api().with(|o| {
            o.base_url = Some(urls.messages);
            o.compatibility = Compatibility {
                require_signature: Some(false),
                ..Compatibility::default()
            };
        }))
        .api(alibaba_responses::api().with(|o| {
            o.base_url = Some(urls.compatible.clone());
        }));
    #[cfg(feature = "image")]
    let pb = pb.api(crate::protocols::alibaba_images::api().with(|o| {
        o.base_url = Some(urls.images);
    }));
    #[cfg(feature = "video")]
    let pb = pb.api(crate::protocols::alibaba_video::api().with(|o| {
        o.base_url = Some(urls.videos);
    }));
    #[cfg(feature = "embedding")]
    let pb = pb.api(crate::protocols::openai_embeddings::api().with(|o| {
        o.base_url = Some(urls.compatible);
    }));
    #[cfg(feature = "catalog")]
    let pb = pb.catalog(crate::catalog::alibaba());
    pb.build_builtin()
}

define_provider_handle! {
    /// Typed Alibaba Cloud Model Studio provider handle serving Chat Completions (default),
    /// Messages, Responses, images, videos, and embeddings.
    pub struct Alibaba;
}
impl_provider_language!(Alibaba);
impl_provider_named_api!(
    Alibaba,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an Alibaba Chat Completions model."
);
impl_provider_named_api!(
    Alibaba,
    messages,
    crate::api::ApiKind::Language,
    "messages",
    "Build an Alibaba Anthropic Messages model."
);
impl_provider_named_api!(
    Alibaba,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an Alibaba Open Responses model."
);
impl_provider_image!(Alibaba);
impl_provider_video!(Alibaba);
impl_provider_embedding!(Alibaba);

impl Alibaba {
    /// Build an Alibaba Model Studio provider from explicit placement [`AlibabaConfig`].
    ///
    /// Auth resolves from explicit `.api_key(...)` / `.auth(...)`, then `DASHSCOPE_API_KEY`,
    /// then `ALIBABA_API_KEY`.
    pub fn from_config(config: AlibabaConfig) -> Result<Self> {
        try_build_provider(config).map(Self::from_provider)
    }

    /// Build an Alibaba Model Studio provider for a shared region (e.g. `ap-southeast-1`).
    pub fn region(region: impl Into<String>) -> Result<Self> {
        Self::from_config(AlibabaConfig::region(region))
    }

    /// Build an Alibaba Model Studio provider for a workspace-dedicated host.
    pub fn workspace(region: impl Into<String>, workspace_id: impl Into<String>) -> Self {
        let host = format!(
            "{}.{}.maas.aliyuncs.com",
            workspace_id.into(),
            region.into()
        );
        Self::from_provider(build_alibaba_provider(urls_for_host(&host)))
    }

    /// Build an Alibaba Model Studio provider with a complete base URL override across all APIs.
    pub fn from_base_url(base_url: impl Into<String>) -> Self {
        Self::from_provider(build_alibaba_provider(urls_for_base(base_url.into())))
    }
}

/// Alibaba's hosted `web_search` tool for Responses.
pub fn web_search() -> ToolDefinition {
    hosted_tool(
        "web_search",
        "Search the web with Alibaba's hosted search tool.",
    )
}

/// Alibaba's hosted `web_extractor` tool for Responses.
pub fn web_extractor() -> ToolDefinition {
    hosted_tool(
        "web_extractor",
        "Extract web page content with Alibaba's hosted tool.",
    )
}

/// Alibaba's hosted `code_interpreter` tool for Responses.
pub fn code_interpreter() -> ToolDefinition {
    hosted_tool(
        "code_interpreter",
        "Execute code with Alibaba's hosted interpreter.",
    )
}

fn hosted_tool(tool_type: &str, description: &str) -> ToolDefinition {
    let mut native = Map::new();
    native.insert("alibaba".into(), json!({ "type": tool_type }));
    ToolDefinition::new(
        tool_type,
        description,
        json!({ "type": "object", "properties": {} }),
    )
    .with_hosted_native(native)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_debug_redacts_base_url_credentials() {
        let cfg = AlibabaConfig::base_url("https://proxy.example.com/v1?api_key=secret123");
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("secret123"),
            "leaked secret in {rendered}"
        );
    }
}
