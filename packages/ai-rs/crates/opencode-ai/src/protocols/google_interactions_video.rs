//! Google Interactions Video protocol (`/interactions`, `/interactions/{id}`, `POST /interactions/{id}/cancel`).
//!
//! Mirrors `packages/ai/src/protocols/google-interactions-video.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::error::Result;
use crate::generation::GenerationStatus;
use crate::media::protocol::{
    DecodeContext, MediaBody, MediaIdentity, MediaProtocolKind, PollContext, StartedToken,
    VideoRouteProtocol, format_seconds_tag,
};
use crate::media::video::{VideoRequest, VideoResponse};
use crate::protocols::interactions_job::{
    self, InteractionDoc, interactions_media_content, is_blocked, job_status, model_outputs,
    reported_errors, to_usage,
};
use crate::schema::options::{NativeMap, NativeMetadata, deep_merge_json};
use crate::transport::{BoxFuture, ExecutedResponse};

pub use crate::protocols::interactions_job::PATH;

const ROUTE: MediaIdentity = MediaIdentity::new(
    "google-interactions-video",
    "Google Interactions Video",
    "google",
);

/// Typed native options for Google Interactions Video.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GoogleVideoOptions {
    /// Previous interaction ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_interaction_id: Option<String>,
    /// Generation config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<Value>,
    /// Response format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    /// Service tier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Webhook config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_config: Option<Value>,
}

impl GoogleVideoOptions {
    /// Create a new `GoogleVideoOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set previous interaction id.
    pub fn previous_interaction_id(mut self, previous_interaction_id: impl Into<String>) -> Self {
        self.previous_interaction_id = Some(previous_interaction_id.into());
        self
    }

    /// Set generation config.
    pub fn generation_config(mut self, generation_config: Value) -> Self {
        self.generation_config = Some(generation_config);
        self
    }

    /// Set response format.
    pub fn response_format(mut self, response_format: Value) -> Self {
        self.response_format = Some(response_format);
        self
    }

    /// Set service tier.
    pub fn service_tier(mut self, service_tier: impl Into<String>) -> Self {
        self.service_tier = Some(service_tier.into());
        self
    }

    /// Set webhook config.
    pub fn webhook_config(mut self, webhook_config: Value) -> Self {
        self.webhook_config = Some(webhook_config);
        self
    }
}

impl From<GoogleVideoOptions> for NativeMap {
    fn from(options: GoogleVideoOptions) -> Self {
        match serde_json::to_value(options) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

pub struct GoogleInteractionsVideoProtocol;

pub fn api() -> Api {
    Api::video(
        "google-interactions-video",
        Arc::new(GoogleInteractionsVideoProtocol),
    )
}

impl VideoRouteProtocol for GoogleInteractionsVideoProtocol {
    fn id(&self) -> &'static str {
        ROUTE.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Queued
    }

    fn start_path(&self, _request: &VideoRequest) -> String {
        PATH.to_owned()
    }

    fn encode_start(&self, request: &VideoRequest) -> Result<MediaBody> {
        if request.end.is_some() && request.start.is_none() {
            return Err(ROUTE.unsupported(
                "video.end",
                format!(
                    "{} reads a lone image as the start frame; send start too",
                    ROUTE.name
                ),
            ));
        }

        let mut input = Vec::new();
        for asset in request
            .start
            .iter()
            .chain(request.end.iter())
            .chain(&request.references)
        {
            input.push(Value::Object(interactions_media_content(asset, None)?));
        }
        input.push(json!({ "type": "text", "text": request.prompt }));

        let mut rf = Map::new();
        if let Some(aspect) = &request.aspect
            && aspect != "auto"
        {
            rf.insert(
                "aspect_ratio".into(),
                Value::String(aspect.as_str().to_owned()),
            );
        }
        if let Some(res) = &request.resolution {
            rf.insert(
                "resolution".into(),
                Value::String(res.as_str().to_ascii_lowercase()),
            );
        }
        if let Some(dur) = request.duration {
            rf.insert(
                "duration".into(),
                Value::String(format_seconds_tag(dur.as_secs_f64())),
            );
        }

        let frames = request.start.is_some() || request.end.is_some();
        let has_refs = !request.references.is_empty();
        let video_task = if frames && !has_refs {
            Some("image_to_video")
        } else if has_refs && !frames {
            Some("reference_to_video")
        } else {
            None
        };

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("input".into(), Value::Array(input));
        body.insert("background".into(), Value::Bool(true));
        if !rf.is_empty() {
            let mut rf_full = Map::new();
            rf_full.insert("type".into(), Value::String("video".into()));
            rf_full.extend(rf);
            body.insert("response_format".into(), Value::Object(rf_full));
        }
        if let Some(task) = video_task {
            body.insert(
                "generation_config".into(),
                json!({ "video_config": { "task": task } }),
            );
        }

        let mut native_out = Map::new();
        for (k, v) in &request.native_raw {
            if !v.is_null() {
                native_out.insert(k.clone(), v.clone());
            }
        }
        deep_merge_json(&mut body, native_out);
        request.http.merge_body_into(&mut body)?;
        Ok(MediaBody::json(body))
    }

    fn decode_start(
        &self,
        response: ExecutedResponse,
        _context: DecodeContext<VideoRequest>,
    ) -> BoxFuture<'static, Result<StartedToken>> {
        Box::pin(interactions_job::decode_start(&ROUTE, response))
    }

    fn status_path(&self, token: &str) -> String {
        interactions_job::item_path(token)
    }

    fn decode_status(
        &self,
        response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, Result<GenerationStatus>> {
        Box::pin(interactions_job::decode_status(&ROUTE, response))
    }

    fn result_path(&self, token: &str) -> String {
        interactions_job::item_path(token)
    }

    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, Result<VideoResponse>> {
        Box::pin(async move {
            let (output, decoded): (_, InteractionDoc) = ROUTE.decode_json(response).await?;
            let status = job_status(&ROUTE, &output, &decoded)?;
            if !status.is_completed() {
                return Err(output.unfinished(status, &context.token, None));
            }
            let (codes, messages) = reported_errors(&decoded);
            let contents = model_outputs(&decoded);
            let videos = interactions_job::decode_assets(
                &ROUTE,
                &output,
                &contents,
                "video",
                &context,
                ROUTE.provider,
            )
            .await?;

            if videos.is_empty() {
                if is_blocked(&codes) {
                    let detail = if messages.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", messages.join("\n"))
                    };
                    return Err(
                        output.content_policy(format!("{} withheld the video{detail}", ROUTE.name))
                    );
                }
                return Err(
                    output.invalid(format!("{} {} without a video", ROUTE.name, decoded.status))
                );
            }

            let usage = decoded
                .usage
                .as_ref()
                .and_then(Value::as_object)
                .map(|raw| to_usage(raw, "google"));
            let mut g_meta = Map::new();
            g_meta.insert("interactionId".into(), Value::String(decoded.id));
            if let Some(m) = decoded.model {
                g_meta.insert("model".into(), Value::String(m));
            }
            g_meta.insert("status".into(), Value::String(decoded.status));
            let mut native = NativeMetadata::new();
            native.insert("google".into(), g_meta);

            Ok(VideoResponse {
                videos,
                usage,
                native: Some(native),
            })
        })
    }

    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)> {
        interactions_job::cancel_request(token)
    }
}

#[cfg(all(test, feature = "google"))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bytes::Bytes;

    use crate::Client;
    use crate::providers::google::Google;
    use crate::schema::media::MediaSource;
    use crate::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};

    struct StaticTransport(String);

    impl Transport for StaticTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
            let body = Bytes::from(self.0.clone());
            Box::pin(async move {
                let mut headers = BTreeMap::new();
                headers.insert("content-type".to_owned(), "application/json".to_owned());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::pin(futures_util::stream::iter(vec![Ok(body)])),
                })
            })
        }
    }

    #[tokio::test]
    async fn decode_result_accepts_case_insensitive_http_scheme() {
        let payload = serde_json::json!({
            "id": "int_1",
            "status": "completed",
            "steps": [{
                "type": "model_output",
                "content": [
                    { "type": "video", "uri": "HTTPS://example.com/a.mp4", "mime_type": "video/mp4" },
                    { "type": "video", "uri": "Http://example.com/b.mp4", "mime_type": "video/mp4" },
                    { "type": "video", "uri": "files/abc", "mime_type": "video/mp4" },
                    { "type": "video", "uri": "éééééééé", "mime_type": "video/mp4" }
                ]
            }]
        })
        .to_string();
        let client = Client::builder()
            .transport(Arc::new(StaticTransport(payload)))
            .build()
            .unwrap();
        let model = Google::from_env().api_key("test").video("veo-3.0");
        let resp = client
            .video()
            .result(&model, "int_1")
            .await
            .expect("decode video result");
        assert_eq!(resp.videos.len(), 4);
        assert!(matches!(
            &resp.videos[0].source,
            MediaSource::Url { url } if url == "HTTPS://example.com/a.mp4"
        ));
        assert!(matches!(
            &resp.videos[1].source,
            MediaSource::Url { url } if url == "Http://example.com/b.mp4"
        ));
        assert!(matches!(
            &resp.videos[2].source,
            MediaSource::Ref { id, .. } if id == "files/abc"
        ));
        assert!(matches!(
            &resp.videos[3].source,
            MediaSource::Ref { id, .. } if id == "éééééééé"
        ));

        let input = crate::schema::media::MediaAsset::from_url("HTTPS://example.com/in.mp4")
            .media_type("video/mp4");
        let lowered = super::interactions_media_content(&input, None).expect("lower video url");
        assert_eq!(
            lowered.get("uri").and_then(serde_json::Value::as_str),
            Some("HTTPS://example.com/in.mp4")
        );
    }

    #[test]
    fn accepts_dotx_document_mime_type() {
        let asset = crate::schema::media::MediaAsset::from_bytes(
            Bytes::from_static(b"PK"),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
        );
        let lowered = super::interactions_media_content(&asset, None).expect("lower dotx");
        assert_eq!(
            lowered.get("type").and_then(serde_json::Value::as_str),
            Some("document")
        );
    }
}
