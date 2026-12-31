//! Gateway protocol wrapper — port of `packages/ai/src/protocols/utils/gateway-protocol.ts`.
//!
//! Wraps any [`LanguageProtocol`] with a request `prepare` transform and extracts
//! `provider_metadata.gateway` from streamed wire frames onto the terminal [`StreamEvent::Finish`].

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::LanguageProtocol;
use crate::error::Result;
use crate::schema::events::{EventStream, StreamEvent};
use crate::schema::options::{
    NativeMetadata, ToolSchemaSanitizer, ToolUpdateKind, deep_merge_json,
};
use crate::schema::request::TextRequest;
use crate::schema::tools::ToolEntry;
use crate::transport::ExecutedResponse;

/// Output of a gateway protocol's `prepare` hook.
pub struct PreparedGatewayRequest {
    pub request: TextRequest,
    pub body_overlay: Map<String, Value>,
}

pub type GatewayPrepareFn =
    Arc<dyn Fn(&TextRequest) -> Result<PreparedGatewayRequest> + Send + Sync>;

/// Wrapper protocol delegating to an inner [`LanguageProtocol`] while applying gateway
/// body transforms and capturing `provider_metadata.gateway` on `Finish`.
pub struct GatewayProtocol {
    id: &'static str,
    inner: Arc<dyn LanguageProtocol>,
    prepare: GatewayPrepareFn,
}

impl GatewayProtocol {
    pub fn new(
        id: &'static str,
        inner: Arc<dyn LanguageProtocol>,
        prepare: impl Fn(&TextRequest) -> Result<PreparedGatewayRequest> + Send + Sync + 'static,
    ) -> Self {
        Self {
            id,
            inner,
            prepare: Arc::new(prepare),
        }
    }
}

impl LanguageProtocol for GatewayProtocol {
    fn id(&self) -> &'static str {
        self.id
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        self.inner.media_support()
    }

    fn path(&self) -> &'static str {
        self.inner.path()
    }

    fn path_for(&self, request: &TextRequest) -> Cow<'static, str> {
        self.inner.path_for(request)
    }

    fn request_path(&self, request: &TextRequest, body: &Map<String, Value>) -> String {
        self.inner.request_path(request, body)
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        self.inner.fixed_headers()
    }

    fn extra_headers(
        &self,
        request: &TextRequest,
        body: &Map<String, Value>,
        existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        self.inner.extra_headers(request, body, existing_headers)
    }

    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        self.inner.sanitizer()
    }

    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        self.inner.supports_effort_updates(request)
    }

    fn supports_async_tools(&self) -> bool {
        self.inner.supports_async_tools()
    }

    fn supports_namespaces(&self) -> bool {
        self.inner.supports_namespaces()
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        self.inner.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &TextRequest, index: usize) -> bool {
        self.inner.tool_update_placeable(request, index)
    }

    fn tool_update_declarable(&self, tool: &ToolEntry) -> bool {
        self.inner.tool_update_declarable(tool)
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let prepared = (self.prepare)(request)?;
        let mut body = self.inner.encode_request(&prepared.request)?;
        for (k, v) in prepared.body_overlay {
            body.insert(k, v);
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        let caller_wants_raw = request.include_raw;
        let mut inner_req = request.clone();
        inner_req.include_raw = true;
        let inner_stream = self.inner.decode_stream(&inner_req, response);

        let stream = futures_util::stream::unfold(
            (
                inner_stream,
                Option::<Map<String, Value>>::None,
                caller_wants_raw,
            ),
            |(mut inner, mut gateway, wants_raw)| async move {
                loop {
                    match inner.next().await {
                        Some(Ok(StreamEvent::Raw(raw))) => {
                            extract_gateway_metadata(&raw.data, &mut gateway);
                            if wants_raw {
                                return Some((
                                    Ok(StreamEvent::Raw(raw)),
                                    (inner, gateway, wants_raw),
                                ));
                            }
                        }
                        Some(Ok(StreamEvent::Finish(mut fin))) => {
                            if let Some(gw) = gateway.clone() {
                                let meta = fin.native.get_or_insert_with(NativeMetadata::new);
                                meta.insert("gateway".into(), gw);
                            }
                            return Some((
                                Ok(StreamEvent::Finish(fin)),
                                (inner, gateway, wants_raw),
                            ));
                        }
                        Some(item) => return Some((item, (inner, gateway, wants_raw))),
                        None => return None,
                    }
                }
            },
        );
        EventStream::new(stream)
    }
}

fn merge_gateway_holder(holder: Option<&Value>, acc: &mut Option<Map<String, Value>>) {
    let Some(gw) = holder
        .and_then(Value::as_object)
        .and_then(|o| o.get("provider_metadata"))
        .and_then(Value::as_object)
        .and_then(|pm| pm.get("gateway"))
        .and_then(Value::as_object)
    else {
        return;
    };
    match acc {
        Some(existing) => deep_merge_json(existing, gw.clone()),
        None => *acc = Some(gw.clone()),
    }
}

fn extract_gateway_metadata(frame: &Value, acc: &mut Option<Map<String, Value>>) {
    merge_gateway_holder(Some(frame), acc);
    merge_gateway_holder(frame.get("response"), acc);
    if let Some(choices) = frame.get("choices").and_then(Value::as_array) {
        for choice in choices {
            merge_gateway_holder(choice.get("delta"), acc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::LanguageProtocol;
    use crate::protocols::{anthropic_messages, open_responses};
    use crate::provider::{ModelDefinition, Provider};
    use crate::schema::options::Capabilities;
    use crate::schema::request::TextRequest;

    fn model_with_updates(api: crate::api::Api, id: &str, updates: bool) -> TextRequest {
        let provider = Provider::builder("test")
            .base_url("https://example.test/v1")
            .api(api)
            .build()
            .unwrap();
        let def = ModelDefinition::default().capabilities(Capabilities {
            reasoning_updates: Some(updates),
            ..Capabilities::default()
        });
        TextRequest::prompt(provider.try_model_with(id, def).unwrap(), "hi")
    }

    #[test]
    fn open_responses_and_gateway_forward_effort_updates_and_tool_updates() {
        let req_enabled = model_with_updates(open_responses::api(), "model-1", true);
        let req_disabled = model_with_updates(open_responses::api(), "model-1", false);
        assert!(open_responses::OpenResponsesProtocol.supports_effort_updates(&req_enabled));
        assert!(!open_responses::OpenResponsesProtocol.supports_effort_updates(&req_disabled));

        let gw_resp = GatewayProtocol::new(
            "gw-responses",
            Arc::new(open_responses::OpenResponsesProtocol),
            |req| {
                Ok(PreparedGatewayRequest {
                    request: req.clone(),
                    body_overlay: Map::new(),
                })
            },
        );
        assert!(gw_resp.supports_effort_updates(&req_enabled));
        assert!(!gw_resp.supports_effort_updates(&req_disabled));

        let gw_anth = GatewayProtocol::new(
            "gw-messages",
            Arc::new(anthropic_messages::AnthropicMessagesProtocol),
            |req| {
                Ok(PreparedGatewayRequest {
                    request: req.clone(),
                    body_overlay: Map::new(),
                })
            },
        );
        let anth_req = model_with_updates(anthropic_messages::api(), "claude-opus-5-1", true);
        assert!(gw_anth.supports_effort_updates(&anth_req));
        assert_eq!(
            gw_anth.tool_update_kinds(),
            anthropic_messages::AnthropicMessagesProtocol.tool_update_kinds()
        );
        assert!(!gw_anth.supports_async_tools());
        assert!(!gw_anth.supports_namespaces());
        #[cfg(feature = "openai-responses")]
        {
            let gw_openai = GatewayProtocol::new(
                "gw-openai-responses",
                Arc::new(crate::protocols::openai_responses::OpenAiResponsesProtocol),
                |req| {
                    Ok(PreparedGatewayRequest {
                        request: req.clone(),
                        body_overlay: Map::new(),
                    })
                },
            );
            assert!(gw_openai.supports_async_tools());
            assert!(gw_openai.supports_namespaces());
        }
    }
}
