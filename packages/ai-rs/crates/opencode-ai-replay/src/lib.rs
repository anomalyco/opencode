//! In-place cassette replayer for `opencode-ai` matching `@opencode/http-recorder` exactly.
//!
//! Cassettes are loaded strictly read-only from `packages/ai/test/fixtures/recordings/` and
//! hashed with SHA-256 on open so tests can assert recordings are never mutated.

pub mod clock;
pub mod http_replay;
pub mod matcher;
pub mod model;
pub mod redactor;
pub mod ws_replay;

use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use ring::digest::{SHA256, digest};

pub use clock::{InstantClock, ManualClock};
pub use http_replay::{CassetteTransport, ReplayOptions};
pub use matcher::{
    MatchSelection, RequestMatcher, canonical_snapshot, canonicalize_json, default_matcher,
    request_diff,
};
pub use model::{
    BodyEncoding, Cassette, HttpInteraction, Interaction, RequestSnapshot, ResponseSnapshot,
    WebSocketClose, WebSocketConnection, WebSocketEvent, WebSocketInteraction, WsDirection,
};
pub use redactor::{REDACTED, RedactOptions, Redactor};
pub use ws_replay::CassetteWebSocketConnector;

/// A validated cassette loaded read-only from `packages/ai/test/fixtures/recordings/`
/// along with its canonical path and SHA-256 digest captured at open time.
#[derive(Debug, Clone)]
pub struct LoadedCassette {
    pub cassette: Cassette,
    pub path: PathBuf,
    pub sha256: [u8; 32],
}

/// Absolute path to `packages/ai/test/fixtures/recordings` resolved from `CARGO_MANIFEST_DIR`.
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ai/test/fixtures/recordings")
}

/// Open `path` strictly read-only and compute its SHA-256 digest.
pub fn sha256_file(path: &Path) -> Result<[u8; 32], String> {
    let bytes = read_file_readonly(path)?;
    Ok(sha256_bytes(&bytes))
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let hash = digest(&SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(hash.as_ref());
    out
}

fn read_file_readonly(path: &Path) -> Result<Vec<u8>, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(false)
        .open(path)
        .map_err(|err| format!("Failed to open {} read-only: {err}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;
    Ok(bytes)
}

/// Verify that a cassette file on disk still matches the SHA-256 captured when it was opened.
pub fn verify_cassette_unchanged(path: &Path, expected_sha256: &[u8; 32]) -> Result<(), String> {
    let actual = sha256_file(path)?;
    if &actual != expected_sha256 {
        return Err(format!(
            "Cassette {} was mutated during replay (SHA-256 mismatch)",
            path.display()
        ));
    }
    Ok(())
}

/// Read and validate a cassette JSON file (`version == 1`) strictly from
/// `packages/ai/test/fixtures/recordings/<name>.json`.
///
/// Rejects path traversal, absolute paths, Windows separators, and symlinks resolving outside
/// `packages/ai/test/fixtures/recordings/`.
pub fn load_cassette(name: &str) -> Result<LoadedCassette, String> {
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.contains('\\')
        || name.ends_with(".json")
    {
        return Err(format!("Invalid cassette name \"{name}\""));
    }
    let rel = Path::new(name);
    if rel.is_absolute() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("Invalid cassette name \"{name}\""));
    }

    let root = fixtures_dir()
        .canonicalize()
        .map_err(|err| format!("Failed to canonicalize fixtures_dir: {err}"))?;
    let target = root.join(format!("{name}.json"));
    let canonical = target.canonicalize().map_err(|err| {
        format!(
            "Cassette \"{name}\" not found at {}: {err}",
            target.display()
        )
    })?;
    if !canonical.starts_with(&root) {
        return Err(format!(
            "Cassette \"{name}\" resolves outside packages/ai/test/fixtures/recordings"
        ));
    }

    let bytes = read_file_readonly(&canonical)?;
    let sha256 = sha256_bytes(&bytes);
    let raw = std::str::from_utf8(&bytes)
        .map_err(|err| format!("Cassette \"{name}\" is not valid UTF-8: {err}"))?;
    let cassette: Cassette = serde_json::from_str(raw)
        .map_err(|err| format!("Cassette \"{name}\" is invalid JSON: {err}"))?;
    if cassette.version != 1 {
        return Err(format!(
            "Cassette \"{name}\" has unsupported version {}",
            cassette.version
        ));
    }
    Ok(LoadedCassette {
        cassette,
        path: canonical,
        sha256,
    })
}

/// Drain an [`opencode_ai::EventStream`] returned by [`opencode_ai::Client::stream`], returning
/// both the folded [`opencode_ai::TextResponse`] from its terminal finish event and every observed
/// [`opencode_ai::StreamEvent`].
pub async fn collect_stream_events(
    mut stream: opencode_ai::EventStream,
) -> opencode_ai::Result<(opencode_ai::TextResponse, Vec<opencode_ai::StreamEvent>)> {
    use futures_util::StreamExt;
    let mut events = Vec::new();
    let mut response = None;
    while let Some(ev) = stream.next().await {
        let ev = ev?;
        if let opencode_ai::StreamEvent::Finish(ref fin) = ev {
            response = Some(opencode_ai::TextResponse {
                message: fin
                    .message
                    .clone()
                    .unwrap_or_else(|| opencode_ai::AssistantMessage::new(Vec::new())),
                usage: fin.usage.clone(),
                finish: fin.finish.clone(),
            });
        }
        events.push(ev);
    }
    let response = response.ok_or_else(|| {
        opencode_ai::AiError::invalid_output(
            "replay",
            "Stream ended without a terminal Finish event",
            None,
        )
    })?;
    Ok((response, events))
}
