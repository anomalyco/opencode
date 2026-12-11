//! In-place cassette replayer for `opencode-ai` matching `@opencode/http-recorder` exactly.

pub mod http_replay;
pub mod matcher;
pub mod model;
pub mod redactor;
pub mod ws_replay;

use std::path::{Path, PathBuf};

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

/// Absolute path to `packages/ai/test/fixtures/recordings` resolved from `CARGO_MANIFEST_DIR`.
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ai/test/fixtures/recordings")
}

/// Read and validate a cassette JSON file (`version == 1`) from `directory/<name>.json`.
pub fn load_cassette(directory: &Path, name: &str) -> Result<Cassette, String> {
    if name.is_empty() || name.starts_with('/') || name.contains("..") {
        return Err(format!("Invalid cassette name \"{name}\""));
    }
    let path = directory.join(format!("{name}.json"));
    let raw = std::fs::read_to_string(&path)
        .map_err(|err| format!("Cassette \"{name}\" not found at {}: {err}", path.display()))?;
    let cassette: Cassette = serde_json::from_str(&raw)
        .map_err(|err| format!("Cassette \"{name}\" is invalid JSON: {err}"))?;
    if cassette.version != 1 {
        return Err(format!(
            "Cassette \"{name}\" has unsupported version {}",
            cassette.version
        ));
    }
    Ok(cassette)
}
