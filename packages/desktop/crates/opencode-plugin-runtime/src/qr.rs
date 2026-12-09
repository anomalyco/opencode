//! `Qr`: QR codes as Desktop's pairing dialog draws them (`@opencode/util/qr`): the text's UTF-8
//! bytes in byte mode at error correction level L, in the smallest version that fits, with the
//! mask whose penalty is lowest; and the code as an icon (`renderSVG(value, { border: 4 })`) of
//! its dark modules inside a 4-module quiet zone, which `ui.icon` draws crisp at any size in the
//! icon's color. Encoding keeps nothing: the icon is interned once per text.

#![forbid(unsafe_code)]

use std::rc::Rc;

use opencode_plugin_spec as spec;
use qrcode::bits::Bits;
use qrcode::{EcLevel, QrCode, Version};
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{JsError, JsResult};

use crate::bindings::{Encoded as EncodedReturn, services::qr as binding};

/// The quiet zone, in modules.
pub const BORDER: usize = 4;

/// A pure encoded QR matrix (`size × size` row-major dark modules) and its interned host icon name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    pub size: usize,
    pub modules: Vec<bool>,
    pub icon: String,
}

struct QrHost;

impl binding::Service for QrHost {
    fn encode(&self, _ctx: &mut HostCtx<'_>, text: String) -> JsResult<EncodedReturn<spec::QrCode>> {
        let encoded = encode(&text).ok_or_else(|| {
            JsError::runtime(format!(
                "Qr.Encode: the text is too long for a QR code ({} bytes)",
                text.len()
            ))
        })?;
        Ok(spec::QrCode {
            size: encoded.size as i64,
            modules: encoded.modules,
            icon: encoded.icon,
        }
        .into())
    }
}

/// Populates the JS `Qr` service object (`Qr.Encode(text)`) for the given plugin `half`.
pub fn build(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half) -> JsResult<()> {
    binding::register(ctx, obj, half, Rc::new(QrHost))
}

/// Encodes `text`'s UTF-8 bytes in byte mode at error correction level L, returning its `size × size`
/// module matrix and interning its crisp SVG icon under the host icon pool.
pub fn encode(text: &str) -> Option<Encoded> {
    let (size, modules) = encode_matrix(text)?;
    let icon = intern_icon(text, size, &modules);
    Some(Encoded { size, modules, icon })
}

/// Byte mode only, as Desktop's encoder writes it (the crate's own would mix in shorter modes).
pub fn encode_matrix(text: &str) -> Option<(usize, Vec<bool>)> {
    let code = (1..=40).find_map(|v| {
        let mut bits = Bits::new(Version::Normal(v));
        bits.push_byte_data(text.as_bytes()).ok()?;
        bits.push_terminator(EcLevel::L).ok()?;
        QrCode::with_bits(bits, EcLevel::L).ok()
    })?;
    let width = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|c| c == qrcode::Color::Dark)
        .collect();
    Some((width, modules))
}

/// The code's icon name: one path of its dark modules, interned under a name its text decides.
pub fn intern_icon(text: &str, width: usize, modules: &[bool]) -> String {
    let name = format!("qr-{:016x}", fnv(text));
    let mut path = String::with_capacity(width * width * 8);
    for (i, _) in modules.iter().enumerate().filter(|(_, dark)| **dark) {
        let (x, y) = (i % width + BORDER, i / width + BORDER);
        path.push_str(&format!("M{x} {y}h1v1h-1z"));
    }
    let body = format!(r#"<path d="{path}" fill="currentColor" shape-rendering="crispEdges"/>"#);
    crate::icons::intern_icon("", &name, &body, (width + 2 * BORDER) as f32);
    name
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3)
    })
}
