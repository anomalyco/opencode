//! Wire API definitions and the non-conflicting extension seam for protocols and custom formats.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::RunOptions;
use crate::error::Result;
use crate::provider::AuthSource;
use crate::schema::events::EventStream;
use crate::schema::options::{
    Capabilities, Compatibility, HttpOptions, NativeOptions, TimeoutConfig, ToolUpdateKind,
};
use crate::schema::request::Request;
use crate::transport::{BoxFuture, ExecutedResponse, HttpRequest, RequestExecutor};

/// Modality served by an [`Api`].
///
/// All kinds from `@opencode/ai` are declared up front so parallel modality PRs add routes
/// without altering `Api`, `Provider`, or `Model`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiKind {
    Language,
    Image,
    Video,
    Speech,
    Transcription,
    Embedding,
    Decision,
    Extraction,
}

/// A compiled outbound language request before transport execution.
#[derive(Debug, Clone)]
pub struct CompiledRequest {
    pub api: String,
    pub protocol: String,
    pub http_request: HttpRequest,
    pub body: Map<String, Value>,
}

/// Pure wire protocol implemented by every built-in language API (`openai_chat`, `openai_responses`,
/// `anthropic_messages`, `gemini`, `bedrock_converse`, etc.).
pub trait LanguageProtocol: Send + Sync {
    /// Stable protocol identifier (e.g. `"openai-chat"`, `"openai-responses"`, `"anthropic-messages"`).
    fn id(&self) -> &'static str;

    /// Default endpoint path appended to `base_url` (e.g. `"/chat/completions"`).
    fn path(&self) -> &'static str;

    /// Typed `native` keys this protocol maps or consumes; every other key in `request.native`
    /// is merged unchanged into the wire JSON body (`with_native`).
    fn native_keys(&self) -> &'static [&'static str];

    /// Optional body field where unknown `native` keys are nested instead of the top level.
    fn native_field(&self) -> Option<&'static str> {
        None
    }

    /// Dynamic endpoint path computed from the request (defaults to [`Self::path`]).
    fn path_for(&self, _request: &Request) -> Cow<'static, str> {
        Cow::Borrowed(self.path())
    }

    /// Fixed headers every host on this protocol requires (e.g. `anthropic-version`).
    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }

    /// Dynamic headers computed after body encoding (e.g. `anthropic-beta` merging).
    fn extra_headers(
        &self,
        _request: &Request,
        _body: &Map<String, Value>,
        _existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Whether this protocol lowers mid-conversation `Message::effort(...)` markers natively.
    fn supports_effort_updates(&self, _request: &Request) -> bool {
        false
    }

    /// Mid-conversation tool update kinds this protocol can emit in place.
    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        &[]
    }

    /// Whether a tool update marker at `index` can be emitted in place on this protocol.
    fn tool_update_placeable(&self, _request: &Request, _index: usize) -> bool {
        true
    }

    /// Encode the canonical [`Request`] into the protocol's wire JSON object.
    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>>;

    /// Convert a checked HTTP response stream into provider-neutral [`StreamEvent`]s.
    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream;

    /// Execute a compiled request over HTTP (or a protocol-specific stateful transport such as
    /// Anthropic message threads) and return its decoded [`EventStream`].
    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutConfig,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        Box::pin(async move {
            let response = executor
                .execute(compiled.http_request, timeouts, &options.middlewares)
                .await?;
            Ok(self.decode_stream(request, response))
        })
    }
}

/// Custom user-defined streaming format (`Api::custom`).
pub type CustomStreamFn = Arc<dyn Fn(Request) -> Result<EventStream> + Send + Sync>;

#[derive(Clone)]
pub(crate) enum ApiImpl {
    Language(Arc<dyn LanguageProtocol>),
    CustomLanguage(CustomStreamFn),
}

/// Host-bound overrides attached to an [`Api`] via [`Api::with`].
#[derive(Debug, Clone, Default)]
pub struct ApiOverrides {
    pub base_url: Option<String>,
    pub path: Option<String>,
    pub auth: Option<AuthSource>,
    pub metadata_key: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub http: HttpOptions,
    pub capabilities: Capabilities,
    pub compatibility: Compatibility,
    pub native_defaults: NativeOptions,
}

/// Opaque handle to a wire API (`ChatCompletions`, `Responses`, `Messages`, `Gemini`, ...).
///
/// Built-in protocols keep their encode/decode internals modular; users bind them into providers
/// with `Provider::builder(...)` or override per-host settings with [`Api::with`].
#[derive(Clone)]
pub struct Api {
    name: String,
    kind: ApiKind,
    pub(crate) overrides: ApiOverrides,
    pub(crate) implementation: ApiImpl,
}

impl Api {
    /// Construct a language API backed by a built-in or crate-internal [`LanguageProtocol`].
    pub fn language(name: impl Into<String>, protocol: Arc<dyn LanguageProtocol>) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Language,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::Language(protocol),
        }
    }

    /// Construct a custom language API from a single `Request -> EventStream` function.
    pub fn custom_language(
        name: impl Into<String>,
        stream: impl Fn(Request) -> Result<EventStream> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            kind: ApiKind::Language,
            overrides: ApiOverrides::default(),
            implementation: ApiImpl::CustomLanguage(Arc::new(stream)),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn kind(&self) -> ApiKind {
        self.kind
    }

    pub fn base_url(&self) -> Option<&str> {
        self.overrides.base_url.as_deref()
    }

    pub fn metadata_key(&self) -> Option<&str> {
        self.overrides.metadata_key.as_deref()
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.overrides.capabilities
    }

    pub fn compatibility(&self) -> &Compatibility {
        &self.overrides.compatibility
    }

    /// Return a copy of this API with host-specific overrides applied.
    pub fn with(&self, configure: impl FnOnce(&mut ApiOverrides)) -> Self {
        let mut next = self.clone();
        configure(&mut next.overrides);
        next
    }
}

impl fmt::Debug for Api {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Api")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("base_url", &self.overrides.base_url)
            .finish()
    }
}
