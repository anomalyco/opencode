//! Gateway protocol wrapper — port of `packages/ai/src/protocols/utils/gateway-protocol.ts`.
//!
//! Wraps any [`LanguageProtocol`] with a request `prepare` transform and extracts
//! `provider_metadata.gateway` from streamed wire frames onto the terminal [`StreamEvent::Finish`].

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{Map, Value};

use crate::api::LanguageProtocol;
use crate::error::Result;
use crate::schema::events::{EventStream, StreamEvent};
use crate::schema::options::{NativeMetadata, deep_merge_json};
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

/// Output of a gateway protocol's `prepare` hook.
pub struct PreparedGatewayRequest {
    pub request: Request,
    pub body_overlay: Map<String, Value>,
}

pub type GatewayPrepareFn = Arc<dyn Fn(&Request) -> Result<PreparedGatewayRequest> + Send + Sync>;

/// Wrapper protocol delegating to an inner [`LanguageProtocol`] while applying gateway
/// body transforms and capturing `provider_metadata.gateway` on `Finish`.
pub struct GatewayProtocol {
    id: &'static str,
    inner: Arc<dyn LanguageProtocol>,
    native_keys: &'static [&'static str],
    prepare: GatewayPrepareFn,
}

impl GatewayProtocol {
    pub fn new(
        id: &'static str,
        inner: Arc<dyn LanguageProtocol>,
        native_keys: &'static [&'static str],
        prepare: impl Fn(&Request) -> Result<PreparedGatewayRequest> + Send + Sync + 'static,
    ) -> Self {
        Self {
            id,
            inner,
            native_keys,
            prepare: Arc::new(prepare),
        }
    }
}

impl LanguageProtocol for GatewayProtocol {
    fn id(&self) -> &'static str {
        self.id
    }

    fn path(&self) -> &'static str {
        self.inner.path()
    }

    fn native_keys(&self) -> &'static [&'static str] {
        self.native_keys
    }

    fn native_field(&self) -> Option<&'static str> {
        self.inner.native_field()
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        self.inner.fixed_headers()
    }

    fn extra_headers(
        &self,
        request: &Request,
        body: &Map<String, Value>,
        existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        self.inner.extra_headers(request, body, existing_headers)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let prepared = (self.prepare)(request)?;
        let mut body = self.inner.encode_request(&prepared.request)?;
        for (k, v) in prepared.body_overlay {
            body.insert(k, v);
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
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
