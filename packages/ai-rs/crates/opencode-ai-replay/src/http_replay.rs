//! HTTP cassette replay transport implementing `opencode_ai::transport::Transport`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use opencode_ai::transport::{BoxFuture, HttpRequest, HttpResponse, Transport, TransportError};

use crate::matcher::{MatchSelection, RequestMatcher, default_matcher, select_first_matching};
use crate::model::{
    BodyEncoding, Cassette, HttpInteraction, Interaction, RequestSnapshot, ResponseSnapshot,
};
use crate::redactor::{RedactOptions, Redactor};

/// Configuration for [`CassetteTransport`].
#[derive(Clone, Default)]
pub struct ReplayOptions {
    pub redact: RedactOptions,
    pub matcher: Option<RequestMatcher>,
    /// Optional byte chunk size used to split replayed response bodies for incremental framing tests.
    pub chunk_size: Option<usize>,
}

#[derive(Default)]
struct ReplayState {
    used: HashSet<usize>,
    attempted: bool,
}

fn lock_state(state: &Mutex<ReplayState>) -> MutexGuard<'_, ReplayState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Replay-only HTTP [`Transport`] backed by a recorded `@opencode/http-recorder` cassette.
#[derive(Clone)]
pub struct CassetteTransport {
    name: String,
    source: Option<(PathBuf, [u8; 32])>,
    interactions: Arc<Vec<HttpInteraction>>,
    state: Arc<Mutex<ReplayState>>,
    redactor: Redactor,
    matcher: RequestMatcher,
    chunk_size: Option<usize>,
}

impl CassetteTransport {
    /// Load a cassette by relative name (without `.json`) from `packages/ai/test/fixtures/recordings/`.
    pub fn load(name: impl Into<String>, options: ReplayOptions) -> Result<Self, String> {
        let name = name.into();
        let loaded = crate::load_cassette(&name)?;
        let mut transport = Self::from_cassette(
            name,
            loaded.cassette,
            options.redact,
            options.matcher,
            options.chunk_size,
        );
        transport.source = Some((loaded.path, loaded.sha256));
        Ok(transport)
    }

    pub fn from_cassette(
        name: impl Into<String>,
        cassette: Cassette,
        redact: RedactOptions,
        matcher: Option<RequestMatcher>,
        chunk_size: Option<usize>,
    ) -> Self {
        let interactions: Vec<HttpInteraction> = cassette
            .interactions
            .into_iter()
            .filter_map(|ix| match ix {
                Interaction::Http(h) => Some(h),
                Interaction::Websocket(_) => None,
            })
            .collect();
        Self {
            name: name.into(),
            source: None,
            interactions: Arc::new(interactions),
            state: Arc::new(Mutex::new(ReplayState::default())),
            redactor: Redactor::new(redact),
            matcher: matcher.unwrap_or_else(|| Arc::new(default_matcher)),
            chunk_size,
        }
    }

    /// Assert that every recorded HTTP interaction in the cassette was consumed and the source
    /// recording file on disk is bit-for-bit unchanged.
    pub fn assert_exhausted(&self) {
        if let Some((path, expected_sha256)) = &self.source
            && let Err(err) = crate::verify_cassette_unchanged(path, expected_sha256)
        {
            panic!("{err}");
        }
        let guard = lock_state(&self.state);
        let used = guard.used.len();
        if used == 0 && guard.attempted {
            return;
        }
        assert_eq!(
            used,
            self.interactions.len(),
            "Unused recorded interactions in {}: used {} of {}",
            self.name,
            used,
            self.interactions.len()
        );
    }

    pub fn used_count(&self) -> usize {
        lock_state(&self.state).used.len()
    }

    pub fn total_count(&self) -> usize {
        self.interactions.len()
    }
}

impl Transport for CassetteTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let body_str = request
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            let raw_snapshot = RequestSnapshot {
                method: request.method.clone(),
                url: request.url.clone(),
                headers: request.headers.clone(),
                body: body_str,
            };
            let incoming = self.redactor.redact_request(&raw_snapshot);

            let response_snapshot = {
                let mut guard = lock_state(&self.state);
                guard.attempted = true;
                match select_first_matching(
                    &self.interactions,
                    &incoming,
                    self.matcher.as_ref(),
                    &guard.used,
                ) {
                    MatchSelection::Matched(idx) => {
                        guard.used.insert(idx);
                        self.interactions[idx].response.clone()
                    }
                    MatchSelection::Unmatched(detail) => {
                        return Err(TransportError::new(format!(
                            "Fixture \"{}\" does not match the current request:\n{detail}",
                            self.name
                        )));
                    }
                }
            };

            response_from_snapshot(&request.method, response_snapshot, self.chunk_size)
        })
    }
}

fn response_from_snapshot(
    method: &str,
    snapshot: ResponseSnapshot,
    chunk_size: Option<usize>,
) -> Result<HttpResponse, TransportError> {
    let raw_bytes =
        if method.eq_ignore_ascii_case("HEAD") || matches!(snapshot.status, 204 | 205 | 304) {
            Bytes::new()
        } else if snapshot.body_encoding == Some(BodyEncoding::Base64) {
            let decoded = STANDARD.decode(&snapshot.body).map_err(|err| {
                TransportError::new(format!("Invalid base64 response body in cassette: {err}"))
            })?;
            Bytes::from(decoded)
        } else {
            Bytes::from(snapshot.body.into_bytes())
        };

    // Zero-copy Bytes::slice keeps refcounted sub-slices instead of copying every chunk.
    let chunks: Vec<Result<Bytes, TransportError>> = match chunk_size {
        Some(size) if size > 0 && !raw_bytes.is_empty() => (0..raw_bytes.len())
            .step_by(size)
            .map(|start| Ok(raw_bytes.slice(start..(start + size).min(raw_bytes.len()))))
            .collect(),
        _ if raw_bytes.is_empty() => Vec::new(),
        _ => vec![Ok(raw_bytes)],
    };

    Ok(HttpResponse {
        status: snapshot.status,
        headers: snapshot.headers,
        body: Box::pin(futures_util::stream::iter(chunks)),
    })
}
