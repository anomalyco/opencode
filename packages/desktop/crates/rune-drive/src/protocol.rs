//! JSON-RPC 2.0 requests of the simulation protocol's frontend portion, and its handshake: the core
//! protocol (`packages/protocol/src/simulation.ts`) and the image surface
//! (`packages/protocol/src/simulation/image.ts`), decoded as `packages/cli-rs/crates/drive` does.

use serde_json::{Value, json};

/// Builds an error message out of line, so the happy path keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn fail(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// The surface this endpoint declares: it draws pixels, so coordinates and sizes are logical points
/// and its frame is `ui.captureImage`. It records video through `ui.recording.finish`.
pub(crate) const SURFACE: &str = "image";

/// What this endpoint offers: the core capabilities, then the image surface's, in protocol order.
pub(crate) const CAPABILITIES: &[&str] = &[
    "ui.type",
    "ui.press",
    "ui.enter",
    "ui.arrow",
    "ui.focus",
    "ui.click",
    "ui.click.semantic",
    "ui.mouse",
    "ui.resize",
    "ui.matches",
    "ui.state",
    "ui.snapshot",
    "ui.captureImage",
    "ui.recording.finish",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Modifiers {
    pub(crate) ctrl: bool,
    pub(crate) shift: bool,
    /// The protocol's `meta`, as a terminal's Meta is Alt.
    pub(crate) alt: bool,
    pub(crate) logo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MouseAction {
    Move,
    Down(Button),
    Up(Button),
    Scroll(Direction),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mouse {
    pub(crate) action: MouseAction,
    pub(crate) x: f32,
    pub(crate) y: f32,
    /// Held while the event happens (`modifiers.shift`, `.alt`, `.ctrl`).
    pub(crate) modifiers: Modifiers,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Request {
    Handshake(Value),
    Type(String),
    Press(String, Modifiers),
    Enter,
    Arrow(Direction),
    Focus(u64),
    Click { target: u64, x: f32, y: f32, semantic: Option<String> },
    Mouse(Mouse),
    Resize(f32, f32),
    Matches(String),
    State,
    Snapshot,
    CaptureImage,
    FinishRecording,
}

/// A request and its id; `None` for a notification, which is answered only when it fails.
pub(crate) struct Envelope {
    pub(crate) id: Option<Value>,
    pub(crate) request: Request,
}

pub(crate) fn decode(input: &str) -> Result<Envelope, String> {
    let value: Value = serde_json::from_str(input).map_err(|error| fail(format_args!("invalid JSON: {error}")))?;
    if value["jsonrpc"] != json!("2.0") {
        return Err("jsonrpc: expected \"2.0\"".into());
    }
    let id = value.get("id").cloned();
    if id.as_ref().is_some_and(|id| !(id.is_string() || id.is_number() || id.is_null())) {
        return Err("id: expected a string, a number, or null".into());
    }
    let method = value["method"].as_str().ok_or("method: expected a string")?;
    let params = &value["params"];
    let object = || params.as_object().ok_or_else(|| fail(format_args!("{method}: params: expected an object")));
    let text = |key: &str| -> Result<String, String> {
        object()?;
        params[key].as_str().map(str::to_owned).ok_or_else(|| fail(format_args!("{method}: params.{key}: expected a string")))
    };
    let number = |key: &str| -> Result<f64, String> {
        params[key].as_f64().filter(|v| v.is_finite()).ok_or_else(|| fail(format_args!("{method}: params.{key}: expected a number")))
    };
    let request = match method {
        "simulation.handshake" => Request::Handshake(params.clone()),
        "ui.type" => Request::Type(text("text")?),
        "ui.matches" => Request::Matches(text("text")?),
        "ui.press" => Request::Press(text("key")?, modifiers(&params["modifiers"])),
        "ui.enter" => Request::Enter,
        "ui.arrow" => Request::Arrow(direction(&params["direction"]).ok_or("ui.arrow: params.direction: expected up, down, left or right")?),
        "ui.focus" => Request::Focus(target(params).ok_or("ui.focus: params.target: expected a positive integer")?),
        "ui.click" => {
            object()?;
            Request::Click {
                target: target(params).ok_or("ui.click: params.target: expected a positive integer")?,
                x: number("x")? as f32,
                y: number("y")? as f32,
                semantic: params["semantic"]["id"].as_str().map(str::to_owned),
            }
        }
        "ui.mouse" => Request::Mouse(mouse(params)?),
        "ui.resize" => Request::Resize(number("cols")? as f32, number("rows")? as f32),
        "ui.state" => Request::State,
        "ui.snapshot" => Request::Snapshot,
        "ui.captureImage" => Request::CaptureImage,
        "ui.recording.finish" => Request::FinishRecording,
        other => return Err(fail(format_args!("method: unknown simulation UI method {other:?}"))),
    };
    Ok(Envelope { id, request })
}

fn target(params: &Value) -> Option<u64> {
    params["target"].as_u64().filter(|target| *target > 0)
}

fn modifiers(value: &Value) -> Modifiers {
    let on = |key: &str| value[key].as_bool().unwrap_or(false);
    Modifiers { ctrl: on("ctrl"), shift: on("shift"), alt: on("meta"), logo: on("super") || on("hyper") }
}

fn direction(value: &Value) -> Option<Direction> {
    match value.as_str()? {
        "up" => Some(Direction::Up),
        "down" => Some(Direction::Down),
        "left" => Some(Direction::Left),
        "right" => Some(Direction::Right),
        _ => None,
    }
}

fn mouse(params: &Value) -> Result<Mouse, String> {
    let position = |key: &str| {
        params[key].as_u64().map(|v| v as f32).ok_or_else(|| fail(format_args!("ui.mouse: params.{key}: expected a non-negative integer")))
    };
    let button = || match params["button"].as_str() {
        None | Some("left") => Ok(Button::Left),
        Some("middle") => Ok(Button::Middle),
        Some("right") => Ok(Button::Right),
        Some(other) => Err(fail(format_args!("ui.mouse: params.button: unknown button {other:?}"))),
    };
    let action = match params["action"].as_str() {
        Some("move") => MouseAction::Move,
        Some("down") => MouseAction::Down(button()?),
        Some("up") => MouseAction::Up(button()?),
        Some("scroll") => MouseAction::Scroll(direction(&params["direction"]).ok_or("ui.mouse: params.direction: expected up, down, left or right")?),
        _ => return Err("ui.mouse: params.action: expected move, down, up or scroll".into()),
    };
    let held = &params["modifiers"];
    let on = |key: &str| held[key].as_bool().unwrap_or(false);
    let modifiers = Modifiers { ctrl: on("ctrl"), shift: on("shift"), alt: on("alt"), logo: false };
    Ok(Mouse { action, x: position("x")?, y: position("y")?, modifiers })
}

pub(crate) fn success(id: Option<Value>, result: Value) -> Option<Value> {
    id.map(|id| json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

pub(crate) fn failure(id: Option<Value>, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": -32000, "message": message } })
}

/// `Handshake.dispatch` for the `ui` role.
pub(crate) fn handshake(params: &Value, version: &str) -> Result<Value, String> {
    let client = &params["client"];
    if client["name"].as_str().is_none_or(str::is_empty) || client["version"].as_str().is_none_or(str::is_empty) {
        return Err("simulation.handshake: params.client: expected a non-empty name and version".into());
    }
    let offered_versions = params["offeredVersions"].as_array();
    let versions: Vec<u64> = offered_versions.map(|v| v.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    let offered = offered_versions.map_or(0, Vec::len);
    if versions.is_empty() || versions.len() != offered || versions.contains(&0) || (1..versions.len()).any(|i| versions[..i].contains(&versions[i])) {
        return Err("simulation.handshake: params.offeredVersions: expected unique positive integers".into());
    }
    if params["expectedRole"].as_str() != Some("ui") {
        return Err(fail(format_args!("Expected simulation endpoint role {}, received ui", params["expectedRole"].as_str().unwrap_or("?"))));
    }
    if !versions.contains(&1) {
        return Err("No mutually supported simulation protocol version".into());
    }
    // One pass over the required capabilities, collecting only the missing ones.
    let missing: Vec<&str> = params["requiredCapabilities"]
        .as_array()
        .map(|v| v.iter().filter_map(Value::as_str).filter(|c| !CAPABILITIES.contains(c)).collect())
        .unwrap_or_default();
    if !missing.is_empty() {
        return Err(fail(format_args!("Simulation endpoint is missing required capabilities: {}", missing.join(", "))));
    }
    Ok(json!({
        "protocolVersion": 1,
        "role": "ui",
        "server": { "name": "opencode-rune", "version": if version.is_empty() { "unknown" } else { version } },
        "capabilities": CAPABILITIES,
        "surface": SURFACE,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_advertises_image_surface_and_recording_finish() {
        let params = json!({
            "client": { "name": "test", "version": "1" },
            "expectedRole": "ui",
            "offeredVersions": [1],
            "requiredCapabilities": ["ui.captureImage", "ui.recording.finish"],
            "optionalCapabilities": [],
        });
        let result = handshake(&params, "1.0.0").expect("handshake");
        assert_eq!(result["surface"], "image");
        assert!(result["capabilities"].as_array().expect("capabilities").iter().any(|c| c == "ui.recording.finish"));
    }

    #[test]
    fn decodes_finish_recording() {
        let envelope = decode(r#"{"jsonrpc":"2.0","id":1,"method":"ui.recording.finish"}"#).expect("finish recording decodes");
        assert_eq!(envelope.request, Request::FinishRecording);
    }
}
