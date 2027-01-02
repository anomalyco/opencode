//! Crisp SVG QR code icon builder for Settings › Devices (`@opencode/util/qr` compatible:
//! UTF-8 byte mode, error correction L, 4-module quiet zone).

use qrcode::bits::Bits;
use qrcode::{EcLevel, QrCode, Version};
use rune::OwnedIcon;

const BORDER: usize = 4;
const DEFAULT_RELAY_URL: &str = "wss://p2p.anoma.ly/ws";

pub fn build_qr_icon(payload: &str) -> Option<OwnedIcon> {
    let code = (1..=40).find_map(|v| {
        let mut bits = Bits::new(Version::Normal(v));
        bits.push_byte_data(payload.as_bytes()).ok()?;
        bits.push_terminator(EcLevel::L).ok()?;
        QrCode::with_bits(bits, EcLevel::L).ok()
    })?;
    let width = code.width();
    let modules = code.to_colors();
    let mut body = String::with_capacity(64 + width * width * 8);
    body.push_str(r#"<path d=""#);
    for (i, c) in modules.into_iter().enumerate() {
        if c == qrcode::Color::Dark {
            let x = i % width + BORDER;
            let y = i / width + BORDER;
            use std::fmt::Write as _;
            let _ = write!(body, "M{x} {y}h1v1h-1z").is_ok();
        }
    }
    body.push_str(r#"" fill="currentColor" shape-rendering="crispEdges"/>"#);
    let view = (width + 2 * BORDER) as f32;
    let hash = payload.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3)
    });
    Some(OwnedIcon::from_parts(format!("devices-qr-{hash:016x}"), view, body))
}

pub fn qr_payload(code: &str, urls: &[String], hostname: Option<&str>, relays: &[String]) -> String {
    let reachable: Vec<&String> = urls
        .iter()
        .filter(|u| !u.contains("127.0.0.1") && !u.contains("localhost") && !u.contains("[::1]"))
        .collect();
    let chosen: Vec<&str> = if reachable.is_empty() {
        urls.iter().map(String::as_str).collect()
    } else {
        reachable.into_iter().map(String::as_str).collect()
    };
    let mut map = serde_json::Map::new();
    map.insert("code".into(), serde_json::Value::String(code.to_owned()));
    if !chosen.is_empty() {
        map.insert(
            "urls".into(),
            serde_json::Value::Array(chosen.into_iter().map(|s| serde_json::Value::String(s.to_owned())).collect()),
        );
    }
    if let Some(name) = hostname.filter(|s| !s.is_empty()) {
        map.insert("name".into(), serde_json::Value::String(name.to_owned()));
    }
    let custom_relays: Vec<&str> = relays.iter().map(|r| r.trim()).filter(|r| !r.is_empty()).collect();
    if !custom_relays.is_empty()
        && !(custom_relays.len() == 1 && custom_relays[0].trim_end_matches('/') == DEFAULT_RELAY_URL)
    {
        map.insert(
            "relays".into(),
            serde_json::Value::Array(
                custom_relays.into_iter().map(|s| serde_json::Value::String(s.to_owned())).collect(),
            ),
        );
    }
    serde_json::Value::Object(map).to_string()
}
