//! Native-only embedded storage for Settings › About's Anomaly brush SVG mark.
//!
//! Debug builds embed `anomaly-brush.svg.body` directly (`0 ms` CTFE overhead). Release builds
//! compress it at compile time via `opencode_kit::pack_raw_deflate!` (RFC 1951 raw DEFLATE, fixed
//! Huffman `BTYPE = 01` with `64 KiB` sync-flushed boundaries) and lazily inflate it once on first
//! render into a `OnceLock<Option<Icon>>`, avoiding eager uncompressed `.rdata` bytes.

#![forbid(unsafe_code)]

#[cfg(not(debug_assertions))]
use std::sync::OnceLock;

use rune::Icon;

const NAME: &str = "about-anomaly-brush";
const VIEW: f32 = 110.0;

#[cfg(debug_assertions)]
static BRUSH: Icon = Icon { name: NAME, view: VIEW, body: include_str!("../../../assets/anomaly-brush.svg.body") };

#[cfg(debug_assertions)]
pub(super) fn icon() -> Option<&'static Icon> {
    Some(&BRUSH)
}

#[cfg(not(debug_assertions))]
opencode_kit::pack_raw_deflate!(packed, include_str!("../../../assets/anomaly-brush.svg.body").as_bytes());

#[cfg(not(debug_assertions))]
#[cold]
#[inline(never)]
fn decode() -> Option<Icon> {
    let text = opencode_kit::json::decompress_raw_utf8_exact(&packed::DATA, packed::RAW_LEN)?;
    Some(Icon { name: NAME, view: VIEW, body: Box::leak(text.into_boxed_str()) })
}

#[cfg(not(debug_assertions))]
pub(super) fn icon() -> Option<&'static Icon> {
    static ICON: OnceLock<Option<Icon>> = OnceLock::new();
    ICON.get_or_init(decode).as_ref()
}
