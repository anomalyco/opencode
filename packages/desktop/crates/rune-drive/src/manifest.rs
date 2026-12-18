//! The drive manifest `OPENCODE_DRIVE` names: `$DRIVE_REGISTRY_DIR/<name>.json`.

use std::net::SocketAddr;
use std::path::PathBuf;

use serde_json::Value;

/// Where the UI endpoint listens and how the app is drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    /// The UI endpoint's loopback address (`endpoints.ui`).
    pub ui: SocketAddr,
    /// The viewport in points (`viewport.cols` by `viewport.rows`), 1280 by 800 when absent.
    pub size: (f32, f32),
    /// Device pixels per point (`display.scale`), 2 when absent.
    pub scale: f32,
    /// The system appearance (`display.theme`, `dark` or `light`), dark when absent.
    pub dark: bool,
    /// The MP4 video Drive asks this run to record, when `recording` is present.
    pub recording: Option<Recording>,
}

/// A video recording requested by the manifest (`recording`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    /// Where the MP4 is written.
    pub video: PathBuf,
    /// Frames per second, 30 when absent, clamped to 1 through 60.
    pub fps: u32,
}

impl Manifest {
    /// The manifest `OPENCODE_DRIVE` names, or `None` when it is unset or empty.
    pub fn from_env() -> Option<Result<Manifest, String>> {
        let name = std::env::var_os("OPENCODE_DRIVE").and_then(|name| name.into_string().ok()).filter(|name| !name.is_empty())?;
        Some(resolve(&name))
    }
}

fn resolve(name: &str) -> Result<Manifest, String> {
    let valid = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !valid {
        return Err(format!("Invalid Drive configuration: OPENCODE_DRIVE: expected a valid Drive instance name, got {name:?}"));
    }
    let set = |key: &str| std::env::var_os(key).filter(|value| !value.is_empty()).map(PathBuf::from);
    let directory = set("DRIVE_REGISTRY_DIR").unwrap_or_else(|| {
        set("XDG_STATE_HOME")
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local").join("state"))
            .join("opencode-drive")
            .join("instances")
    });
    let file = directory.join(format!("{name}.json"));
    let contents = std::fs::read_to_string(&file).map_err(|error| format!("Drive manifest {}: {error}", file.display()))?;
    decode(&contents).map_err(|message| format!("Invalid Drive manifest: {}: {message}", file.display()))
}

fn decode(contents: &str) -> Result<Manifest, String> {
    let raw: Value = serde_json::from_str(contents).map_err(|error| error.to_string())?;
    let ui = raw["endpoints"]["ui"].as_str().ok_or("endpoints.ui: expected a string")?;
    let ui = endpoint(ui).ok_or_else(|| format!("endpoints.ui: expected a loopback WebSocket endpoint with a port, got {ui:?}"))?;
    let positive = |value: &Value, key: &str| match value {
        Value::Null => Ok(None),
        value => value.as_f64().filter(|v| v.is_finite() && *v > 0.0).map(Some).ok_or_else(|| format!("{key}: expected a positive number")),
    };
    let cols = positive(&raw["viewport"]["cols"], "viewport.cols")?;
    let rows = positive(&raw["viewport"]["rows"], "viewport.rows")?;
    let scale = positive(&raw["display"]["scale"], "display.scale")?;
    let dark = match raw["display"]["theme"].as_str() {
        None | Some("dark") => true,
        Some("light") => false,
        Some(other) => return Err(format!("display.theme: expected dark or light, got {other:?}")),
    };
    let recording = match raw.get("recording") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let video = value
                .get("video")
                .and_then(Value::as_str)
                .ok_or("recording.video: expected a string path")?;
            let fps = match value.get("fps") {
                None | Some(Value::Null) => 30,
                Some(value) => value
                    .as_u64()
                    .filter(|fps| *fps > 0)
                    .ok_or("recording.fps: expected a positive integer")?
                    .clamp(1, 60) as u32,
            };
            Some(Recording { video: PathBuf::from(video), fps })
        }
    };
    Ok(Manifest {
        ui,
        size: (cols.unwrap_or(1280.0) as f32, rows.unwrap_or(800.0) as f32),
        scale: scale.unwrap_or(2.0) as f32,
        dark,
        recording,
    })
}

/// `ws://127.0.0.1:<port>` only.
fn endpoint(value: &str) -> Option<SocketAddr> {
    let port = value.strip_prefix("ws://127.0.0.1:")?.trim_end_matches('/');
    port.parse::<u16>().ok().map(|port| SocketAddr::from(([127, 0, 0, 1], port)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"{"endpoints":{"ui":"ws://127.0.0.1:4123"}}"#;

    #[test]
    fn manifest_without_recording_has_none() {
        let manifest = decode(BASE).expect("manifest without recording");
        assert_eq!(manifest.recording, None);
    }

    #[test]
    fn manifest_with_null_recording_has_none() {
        let manifest = decode(r#"{"endpoints":{"ui":"ws://127.0.0.1:4123"},"recording":null}"#).expect("manifest with null recording");
        assert_eq!(manifest.recording, None);
    }

    #[test]
    fn manifest_with_recording_decodes_video_and_fps() {
        let manifest = decode(
            r#"{"endpoints":{"ui":"ws://127.0.0.1:4123"},"recording":{"video":"/tmp/run/video.mp4","fps":15}}"#,
        )
        .expect("manifest with recording");
        assert_eq!(
            manifest.recording,
            Some(Recording { video: PathBuf::from("/tmp/run/video.mp4"), fps: 15 })
        );
    }

    #[test]
    fn manifest_recording_defaults_and_clamps_fps() {
        let default = decode(r#"{"endpoints":{"ui":"ws://127.0.0.1:4123"},"recording":{"video":"out.mp4"}}"#).expect("default fps");
        assert_eq!(default.recording, Some(Recording { video: PathBuf::from("out.mp4"), fps: 30 }));
        let clamped = decode(r#"{"endpoints":{"ui":"ws://127.0.0.1:4123"},"recording":{"video":"out.mp4","fps":120}}"#).expect("clamped fps");
        assert_eq!(clamped.recording, Some(Recording { video: PathBuf::from("out.mp4"), fps: 60 }));
        assert!(decode(r#"{"endpoints":{"ui":"ws://127.0.0.1:4123"},"recording":{"video":"out.mp4","fps":0}}"#).is_err());
    }
}
