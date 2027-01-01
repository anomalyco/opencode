//! Shared media route plumbing: multipart uploads, queued job polling, NDJSON/document framing,
//! speech, and transcription.

/// Define an `IntoFuture` call builder carrying `AwaitOptions` (poll config + run options).
#[cfg(any(feature = "image", feature = "video", feature = "transcription"))]
macro_rules! define_media_await_call {
    (
        $(#[$meta:meta])*
        pub struct $Name:ident<'a>($Client:ident, $Req:ty) -> $Out:ty {
            run = $run_method:ident;
        }
    ) => {
        $(#[$meta])*
        #[must_use = "call builders do nothing unless you `.await` them"]
        pub struct $Name<'a> {
            client: $Client<'a>,
            request: $Req,
            options: crate::media::job::AwaitOptions,
        }

        impl<'a> $Name<'a> {
            /// Configure queued-job polling interval and deadline.
            pub fn poll(mut self, poll: crate::media::job::PollOptions) -> Self {
                self.options.poll = poll;
                self
            }

            /// Attach a per-call HTTP middleware to every request made by this operation.
            pub fn middleware(
                mut self,
                middleware: std::sync::Arc<dyn crate::transport::HttpMiddleware>,
            ) -> Self {
                self.options.run = self.options.run.middleware(middleware);
                self
            }

            /// Override the client's retry policy for this call.
            pub fn retry(mut self, options: crate::retry::RetryOptions) -> Self {
                self.options.run = self.options.run.retry(options);
                self
            }

            /// Disable automatic retries for this call, overriding the client's default.
            pub fn no_retry(mut self) -> Self {
                self.options.run = self.options.run.no_retry();
                self
            }

            /// Merge per-call [`crate::RunOptions`] into this call.
            pub fn run_options(mut self, options: crate::client::RunOptions) -> Self {
                self.options.run = self.options.run.merge(options);
                self
            }

            /// Apply a pre-built [`crate::AwaitOptions`] value.
            pub fn await_options(mut self, options: crate::media::job::AwaitOptions) -> Self {
                self.options.poll = options.poll;
                self.options.run = self.options.run.merge(options.run);
                self
            }
        }

        impl<'a> std::future::IntoFuture for $Name<'a> {
            type Output = crate::error::Result<$Out>;
            type IntoFuture = crate::transport::BoxFuture<'a, Self::Output>;

            fn into_future(self) -> Self::IntoFuture {
                Box::pin(async move { self.client.$run_method(self.request, self.options).await })
            }
        }
    };
}

/// Define an `IntoFuture` call builder carrying `RunOptions` (middleware).
#[cfg(any(
    feature = "image",
    feature = "video",
    feature = "speech",
    feature = "transcription"
))]
macro_rules! define_media_run_call {
    (
        $(#[$meta:meta])*
        pub struct $Name:ident<'a>($Client:ident, $Req:ty) -> $Out:ty {
            run = $run_method:ident;
        }
    ) => {
        $(#[$meta])*
        #[must_use = "call builders do nothing unless you `.await` them"]
        pub struct $Name<'a> {
            client: $Client<'a>,
            request: $Req,
            options: crate::client::RunOptions,
        }

        impl<'a> $Name<'a> {
            /// Attach a per-call HTTP middleware to every request made by this operation.
            pub fn middleware(
                mut self,
                middleware: std::sync::Arc<dyn crate::transport::HttpMiddleware>,
            ) -> Self {
                self.options = self.options.middleware(middleware);
                self
            }

            /// Override the client's retry policy for this call.
            pub fn retry(mut self, options: crate::retry::RetryOptions) -> Self {
                self.options = self.options.retry(options);
                self
            }

            /// Disable automatic retries for this call, overriding the client's default.
            pub fn no_retry(mut self) -> Self {
                self.options = self.options.no_retry();
                self
            }

            /// Merge per-call [`crate::RunOptions`] into this call.
            pub fn run_options(mut self, options: crate::client::RunOptions) -> Self {
                self.options = self.options.merge(options);
                self
            }
        }

        impl<'a> std::future::IntoFuture for $Name<'a> {
            type Output = crate::error::Result<$Out>;
            type IntoFuture = crate::transport::BoxFuture<'a, Self::Output>;

            fn into_future(self) -> Self::IntoFuture {
                Box::pin(async move { self.client.$run_method(self.request, self.options).await })
            }
        }
    };
}

/// Define an `IntoFuture` call builder for job-by-ID calls (`status`, `result`, `cancel`).
#[cfg(any(feature = "image", feature = "video", feature = "transcription"))]
macro_rules! define_media_job_call {
    (
        $(#[$meta:meta])*
        pub struct $Name:ident<'a>($Client:ident) -> $Out:ty {
            run = $run_method:ident;
        }
    ) => {
        $(#[$meta])*
        #[must_use = "call builders do nothing unless you `.await` them"]
        pub struct $Name<'a> {
            client: $Client<'a>,
            model: crate::provider::Model,
            id: String,
            options: crate::media::job::JobOptions,
        }

        impl<'a> $Name<'a> {
            /// Override the credential used for this job request.
            pub fn api_key(mut self, key: impl Into<crate::secret::Secret>) -> Self {
                self.options.api_key = Some(key.into());
                self
            }

            /// Attach a per-call HTTP middleware to this job request.
            pub fn middleware(
                mut self,
                middleware: std::sync::Arc<dyn crate::transport::HttpMiddleware>,
            ) -> Self {
                self.options.run = self.options.run.middleware(middleware);
                self
            }

            /// Merge per-call [`crate::RunOptions`] into this job request.
            pub fn run_options(mut self, options: crate::client::RunOptions) -> Self {
                self.options.run = self.options.run.merge(options);
                self
            }

            /// Apply a pre-built [`crate::JobOptions`] value.
            pub fn job_options(mut self, options: crate::media::job::JobOptions) -> Self {
                if options.api_key.is_some() {
                    self.options.api_key = options.api_key;
                }
                self.options.run = self.options.run.merge(options.run);
                self
            }
        }

        impl<'a> std::future::IntoFuture for $Name<'a> {
            type Output = crate::error::Result<$Out>;
            type IntoFuture = crate::transport::BoxFuture<'a, Self::Output>;

            fn into_future(self) -> Self::IntoFuture {
                Box::pin(async move {
                    self.client
                        .$run_method(&self.model, &self.id, self.options)
                        .await
                })
            }
        }
    };
}
#[cfg(feature = "decision")]
pub mod decision;
#[cfg(feature = "embedding")]
pub mod embedding;
#[cfg(feature = "experimental")]
pub mod extraction;
#[cfg(feature = "image")]
pub mod image;
pub(crate) mod io;
pub mod job;
#[cfg(any(any_media_modality, feature = "experimental"))]
pub(crate) mod multipart;
#[cfg(any(feature = "image", feature = "video"))]
pub(crate) mod protocol;
#[cfg(feature = "experimental")]
pub mod realtime;
#[cfg(feature = "speech")]
pub mod speech;
#[cfg(feature = "transcription")]
pub mod transcription;
#[cfg(feature = "video")]
pub mod video;

#[cfg(any(feature = "embedding", feature = "decision", feature = "experimental"))]
pub(crate) async fn read_executed_body(
    mut stream: crate::transport::TimedBodyStream,
) -> crate::error::Result<bytes::Bytes> {
    use futures_util::StreamExt;
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        buf.extend_from_slice(&chunk?);
    }
    Ok(bytes::Bytes::from(buf))
}

#[cfg(feature = "speech")]
use std::borrow::Cow;
#[cfg(any_media_http)]
use std::collections::BTreeMap;
#[cfg(feature = "speech")]
use std::collections::VecDeque;
#[cfg(feature = "speech")]
use std::pin::Pin;
#[cfg(feature = "speech")]
use std::task::{Context, Poll};

#[cfg(any_media_modality)]
use bytes::Bytes;
#[cfg(feature = "speech")]
use futures_core::Stream;
#[cfg(any_media_http)]
use futures_util::StreamExt;
#[cfg(any_media_modality)]
use serde_json::{Map, Value};

#[cfg(any_media_http)]
use crate::client::RunOptions;
#[cfg(any_media_modality)]
use crate::error::{AiError, Result};
#[cfg(any_media_modality)]
use crate::media::multipart::MultipartForm;
#[cfg(any_media_modality)]
use crate::provider::Model;
#[cfg(any_media_modality)]
use crate::schema::options::{HttpOptions, RequestEncoding};
#[cfg(any_media_modality)]
use crate::secret::Secret;
#[cfg(any_media_http)]
use crate::transport::TimedBodyStream;
#[cfg(any_media_modality)]
use crate::transport::{ExecutedResponse, HttpMiddleware, HttpRequest, RequestExecutor};

#[cfg(any(
    any_media_modality,
    feature = "embedding",
    feature = "decision",
    feature = "experimental"
))]
pub(crate) fn merge_native_defaults(
    model: &crate::provider::Model,
    native: &crate::schema::options::NativeMap,
) -> crate::schema::options::NativeMap {
    if model.native_defaults().is_empty() {
        return native.clone();
    }
    let mut merged = model.native_defaults().clone();
    crate::schema::options::deep_merge_json(&mut merged, native.clone());
    merged
}

/// Whether a streaming media protocol was invoked via `generate` or `stream`.
#[cfg(any_media_modality)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaMode {
    Generate,
    Stream,
}

/// Ordered query parameters supporting repeated keys (`keyterm=a&keyterm=b`).
#[cfg(any_media_modality)]
pub(crate) type MediaQuery = Vec<(String, String)>;

/// Encoded outbound media body produced by a protocol.
#[cfg(any_media_modality)]
#[derive(Debug, Clone)]
pub(crate) enum MediaBody {
    Json {
        value: Map<String, Value>,
        query: MediaQuery,
    },
    Multipart {
        form: MultipartForm,
    },
    #[cfg(any_media_http)]
    Binary {
        data: Bytes,
        content_type: String,
        query: MediaQuery,
    },
}

#[cfg(any_media_modality)]
impl MediaBody {
    pub fn json(value: Map<String, Value>) -> Self {
        Self::Json {
            value,
            query: Vec::new(),
        }
    }

    #[cfg(any_media_http)]
    pub fn json_with_query(value: Map<String, Value>, query: MediaQuery) -> Self {
        Self::Json { value, query }
    }

    pub fn multipart(form: MultipartForm) -> Self {
        Self::Multipart { form }
    }

    #[cfg(any_media_http)]
    pub fn binary(data: Bytes, content_type: impl Into<String>, query: MediaQuery) -> Self {
        Self::Binary {
            data,
            content_type: content_type.into(),
            query,
        }
    }

    #[cfg(any_media_http)]
    pub fn query(&self) -> Option<&MediaQuery> {
        match self {
            Self::Json { query, .. } | Self::Binary { query, .. } => Some(query),
            Self::Multipart { .. } => None,
        }
    }

    pub fn json_object(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Json { value, .. } => Some(value),
            _ => None,
        }
    }

    pub(crate) fn apply_to(
        &self,
        req: &mut HttpRequest,
        encoding: Option<RequestEncoding>,
    ) -> Result<()> {
        match self {
            Self::Json { value, .. } => {
                // Prompts reach media routes too (image edits, transcription hints); base64 payloads
                // never hold a NUL, so the clone only happens when plain text needs cleaning.
                let cleaned;
                let value = if crate::protocols::sanitize::has_nul_object(value) {
                    cleaned = {
                        let mut value = value.clone();
                        crate::protocols::sanitize::strip_nul_object(&mut value);
                        value
                    };
                    &cleaned
                } else {
                    value
                };
                let bytes = serde_json::to_vec(value).map_err(|err| {
                    AiError::invalid_request(format!("Failed to serialize request body: {err}"))
                })?;
                if !req.headers.contains_key("content-type") {
                    req.set_header("content-type", "application/json");
                }
                req.body = Some(Bytes::from(bytes));
                req.apply_encoding(encoding)?;
            }
            #[cfg(any_media_http)]
            Self::Binary {
                data, content_type, ..
            } => {
                req.set_header("content-type", content_type.clone());
                req.body = Some(data.clone());
            }
            Self::Multipart { form } => {
                // Multipart owns content-type with its generated boundary; any caller content-type is replaced.
                let (content_type, bytes) = form.encode();
                req.set_header("content-type", content_type);
                req.body = Some(bytes);
            }
        }
        Ok(())
    }
}

/// Lightweight metadata extracted from an encoded [`MediaBody`] before consuming it in transport,
/// avoiding cloning large JSON or multipart payloads.
#[cfg(any_media_http)]
#[derive(Debug, Clone, Default)]
pub(crate) struct SentBodyMeta {
    pub response_format: Option<String>,
    pub stream_format: Option<String>,
}

#[cfg(any_media_http)]
impl SentBodyMeta {
    pub fn from_body(body: &MediaBody) -> Self {
        let obj = body.json_object();
        Self {
            response_format: obj
                .and_then(|o| o.get("response_format"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            stream_format: obj
                .and_then(|o| o.get("stream_format"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    }
}

/// Convert a JSON object of scalars / scalar arrays into a [`MediaQuery`].
///
/// Mirrors `MediaInput.query` in `packages/ai/src/protocols/utils/media-input.ts`.
#[cfg(any(feature = "speech", feature = "transcription"))]
pub(crate) fn query_from_map(route: &str, values: &Map<String, Value>) -> Result<MediaQuery> {
    fn scalar(route: &str, key: &str, value: &Value) -> Result<String> {
        match value {
            Value::String(s) => Ok(s.clone()),
            Value::Bool(b) => Ok(b.to_string()),
            Value::Number(n) => Ok(n.to_string()),
            _ => Err(AiError::invalid_request(format!(
                "{route} cannot send \"{key}\" as a query parameter"
            ))),
        }
    }

    values
        .iter()
        .filter(|(_, v)| !v.is_null())
        .try_fold(Vec::new(), |mut acc, (key, value)| {
            match value {
                Value::Array(items) => {
                    for item in items {
                        acc.push((key.clone(), scalar(route, key, item)?));
                    }
                }
                other => acc.push((key.clone(), scalar(route, key, other)?)),
            }
            Ok(acc)
        })
}

/// Join `base_url` and `path` (which may itself contain query params like `?alt=sse` or be an
/// absolute URL), then apply protocol, model, and request query overlays.
#[cfg(any_media_http)]
pub(crate) fn build_media_url(
    base_url: &str,
    path: &str,
    protocol_query: Option<&MediaQuery>,
    model_query: &BTreeMap<String, String>,
    http_query: &BTreeMap<String, String>,
) -> Result<String> {
    let combined = if path.starts_with("http://") || path.starts_with("https://") {
        path.to_owned()
    } else {
        let base_trimmed = base_url.trim_end_matches('/');
        let path_trimmed = path.trim_start_matches('/');
        if path_trimmed.is_empty() {
            base_trimmed.to_owned()
        } else {
            format!("{base_trimmed}/{path_trimmed}")
        }
    };
    let mut parsed = url::Url::parse(&combined).map_err(|err| {
        AiError::invalid_request(format!("Invalid request URL `{combined}`: {err}"))
    })?;

    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if let Some(pq) = protocol_query {
        let keys: std::collections::HashSet<&str> = pq.iter().map(|(k, _)| k.as_str()).collect();
        pairs.retain(|(existing, _)| !keys.contains(existing.as_str()));
        pairs.extend(pq.iter().cloned());
    }

    for (k, v) in model_query.iter().chain(http_query.iter()) {
        pairs.retain(|(existing, _)| existing != k);
        pairs.push((k.clone(), v.clone()));
    }

    if pairs.is_empty() {
        parsed.set_query(None);
    } else {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
    }
    Ok(parsed.to_string())
}

/// Helper passed to queued protocols' `prepare` hook (e.g. AssemblyAI `/v2/upload`).
#[derive(Clone)]
#[cfg(any_media_http)]
pub(crate) struct MediaSender {
    pub(crate) executor: RequestExecutor,
    pub(crate) model: Model,
    pub(crate) http: HttpOptions,
    pub(crate) api_key: Option<Secret>,
    pub(crate) fixed_headers: Vec<(String, String)>,
    pub(crate) run: RunOptions,
}

#[cfg(any_media_http)]
impl MediaSender {
    pub async fn post(&self, path: &str, body: MediaBody) -> Result<ExecutedResponse> {
        let fixed: Vec<(&str, &str)> = self
            .fixed_headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        execute_media_http(
            &self.executor,
            &self.model,
            "POST",
            path,
            Some(body),
            &fixed,
            &self.http,
            self.api_key.as_ref(),
            &self.run,
        )
        .await
    }
}

/// Shared outbound media HTTP request specification for [`send_media_request`].
#[cfg(any_media_modality)]
pub(crate) struct MediaHttpRequest<'a> {
    pub model: &'a Model,
    pub method: &'a str,
    pub url: String,
    pub body: Option<&'a MediaBody>,
    pub fixed_headers: &'a [(&'a str, &'a str)],
    pub merged_http: &'a HttpOptions,
    pub api_key: Option<&'a Secret>,
    pub middlewares: &'a [std::sync::Arc<dyn HttpMiddleware>],
}

/// Apply standard header precedence, auth, [`MediaBody`] encoding, and `apply_custom` signing, then
/// execute through [`RequestExecutor`].
#[cfg(any_media_modality)]
pub(crate) async fn send_media_request(
    executor: &RequestExecutor,
    spec: MediaHttpRequest<'_>,
) -> Result<ExecutedResponse> {
    let auth_headers = spec
        .model
        .auth()
        .resolve_async(spec.model.provider(), spec.api_key)
        .await?;
    let mut http_request = HttpRequest::new(spec.method, spec.url);
    crate::protocols::shared::apply_request_headers(
        &mut http_request,
        spec.model,
        spec.fixed_headers,
        None,
        auth_headers,
        spec.merged_http,
    );
    if let Some(body) = spec.body {
        body.apply_to(&mut http_request, spec.merged_http.encoding)?;
    }
    spec.model
        .auth()
        .apply_custom(&mut http_request, spec.api_key)?;
    let timeouts = spec.merged_http.timeout.unwrap_or_default();
    executor
        .execute(http_request, timeouts, spec.middlewares)
        .await
}

/// Build and execute one media HTTP request through [`RequestExecutor`].
#[allow(clippy::too_many_arguments)]
#[cfg(any_media_http)]
pub(crate) async fn execute_media_http(
    executor: &RequestExecutor,
    model: &Model,
    method: &str,
    path: &str,
    body: Option<MediaBody>,
    fixed_headers: &[(&str, &str)],
    request_http: &HttpOptions,
    api_key: Option<&Secret>,
    run: &RunOptions,
) -> Result<ExecutedResponse> {
    let base_url = model.require_base_url()?;
    let merged_http = model.http().merge(request_http);
    let url = build_media_url(
        base_url,
        path,
        body.as_ref().and_then(MediaBody::query),
        model.query(),
        &merged_http.query,
    )?;
    send_media_request(
        executor,
        MediaHttpRequest {
            model,
            method,
            url,
            body: body.as_ref(),
            fixed_headers,
            merged_http: &merged_http,
            api_key,
            middlewares: &run.middlewares,
        },
    )
    .await
}

/// Incremental UTF-8 newline-delimited frame stream (`Framing.lines` in TS) with zero-copy fast path.
#[cfg(feature = "speech")]
pub(crate) struct LinesStream<S> {
    inner: Pin<Box<S>>,
    utf8_tail: Vec<u8>,
    line_buf: String,
    buffer: VecDeque<String>,
    done: bool,
}

#[cfg(feature = "speech")]
impl<S> LinesStream<S>
where
    S: Stream<Item = Result<Bytes>> + Send + 'static,
{
    pub fn new(inner: S) -> Self {
        Self {
            inner: Box::pin(inner),
            utf8_tail: Vec::new(),
            line_buf: String::new(),
            buffer: VecDeque::new(),
            done: false,
        }
    }

    fn push_bytes(&mut self, chunk: &[u8]) -> Result<()> {
        let combined: Cow<'_, [u8]> = if self.utf8_tail.is_empty() {
            Cow::Borrowed(chunk)
        } else {
            let mut buf = std::mem::take(&mut self.utf8_tail);
            buf.extend_from_slice(chunk);
            Cow::Owned(buf)
        };
        let valid: &str = match std::str::from_utf8(&combined) {
            Ok(s) => s,
            Err(err) if err.error_len().is_none() => {
                let valid_up_to = err.valid_up_to();
                self.utf8_tail.extend_from_slice(&combined[valid_up_to..]);
                std::str::from_utf8(&combined[..valid_up_to]).unwrap_or("")
            }
            Err(err) => {
                let preview = String::from_utf8_lossy(&combined).into_owned();
                return Err(AiError::invalid_output(
                    "lines",
                    format!("Invalid UTF-8 in line stream: {err}"),
                    Some(preview),
                ));
            }
        };
        for ch in valid.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut self.line_buf);
                let trimmed = line.trim_end_matches('\r');
                if !trimmed.trim().is_empty() {
                    self.buffer.push_back(trimmed.to_owned());
                }
            } else {
                self.line_buf.push(ch);
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if !self.utf8_tail.is_empty() {
            let bad = String::from_utf8_lossy(&self.utf8_tail).into_owned();
            self.utf8_tail.clear();
            return Err(AiError::invalid_output(
                "lines",
                "Incomplete UTF-8 sequence at end of stream",
                Some(bad),
            ));
        }
        let tail = std::mem::take(&mut self.line_buf);
        let trimmed = tail.trim_end_matches('\r');
        if !trimmed.trim().is_empty() {
            self.buffer.push_back(trimmed.to_owned());
        }
        Ok(())
    }
}

#[cfg(feature = "speech")]
impl<S> Stream for LinesStream<S>
where
    S: Stream<Item = Result<Bytes>> + Send + 'static,
{
    type Item = Result<String>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(line) = self.buffer.pop_front() {
                return Poll::Ready(Some(Ok(line)));
            }
            if self.done {
                return Poll::Ready(None);
            }
            match self.inner.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    if let Err(err) = self.push_bytes(&chunk) {
                        self.done = true;
                        return Poll::Ready(Some(Err(err)));
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    self.done = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    self.done = true;
                    if let Err(err) = self.finish() {
                        return Poll::Ready(Some(Err(err)));
                    }
                }
            }
        }
    }
}

/// Read an entire [`TimedBodyStream`] into one UTF-8 string (`Framing.document` in TS).
#[cfg(any(feature = "speech", feature = "transcription"))]
pub(crate) async fn read_document(mut body: TimedBodyStream) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = body.next().await {
        buf.extend_from_slice(&chunk?);
    }
    String::from_utf8(buf).map_err(|err| {
        let preview = String::from_utf8_lossy(err.as_bytes()).into_owned();
        AiError::invalid_output(
            "document",
            format!("Invalid UTF-8 in response document: {err}"),
            Some(preview),
        )
    })
}
