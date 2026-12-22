//! Versioned binary-framed stdio protocol shared between `opencode-feature-office` and the
//! standalone `opencode-office-engine` sidecar process.
//!
//! Because all values cross an explicit JSON + raw-bytes framing boundary instead of a Rust ABI,
//! the installed office engine survives across desktop updates unless `PROTOCOL_VERSION` or
//! `OFFICE_ENGINE_REVISION` changes.

#![cfg_attr(not(target_os = "macos"), forbid(unsafe_code))]
#![cfg_attr(target_os = "macos", deny(unsafe_code))]

pub mod cjk;
pub mod gpu;
mod links;
#[cfg(target_os = "macos")]
pub mod mach;

#[cfg(any(feature = "host", feature = "engine"))]
use std::borrow::Cow;
use std::io::{self, Read, Write};

#[cfg(any(feature = "host", feature = "engine"))]
use serde::Deserialize;
use serde::Serialize;

pub use gpu::{
    AdapterLuid, GPU_LANE_VERSION, GpuAlphaMode, GpuColorSpace, GpuFrame, GpuLaneCapabilities,
    GpuLaneOffer, GpuLaneStatus, GpuPixelFormat, GpuPoolSlot, GpuSlotRelease, GpuTransportKind,
    MACOS_GPU_POOL_SLOTS, MAX_GPU_POOL_BYTES, MAX_GPU_POOL_SLOTS,
};
pub use links::{HyperlinkRegion, link_location, link_url, link_url_parts};

/// Wire protocol version verified in the initial `Hello` handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum JSON header payload accepted in one frame (16 MiB).
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
/// Maximum binary payload accepted in one frame (512 MiB: covers 4096x4096 RGBA8 bitmaps and large OOXML files).
pub const MAX_BIN_BYTES: usize = 512 * 1024 * 1024;

/// A range of cells, zero-based and inclusive: top, left, bottom, right.
pub type Range = [u32; 4];

/// The sheet's last cell, zero-based: row 1,048,576 in column XFD.
pub const LAST_CELL: [u32; 2] = [1_048_575, 16_383];

/// An Office file's format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "host", derive(Serialize))]
#[cfg_attr(feature = "engine", derive(Deserialize))]
#[cfg_attr(any(feature = "host", feature = "engine"), serde(rename_all = "snake_case"))]
pub enum Kind {
    Document,
    Spreadsheet,
    Presentation,
}

impl Kind {
    pub fn of(path: &str) -> Option<Kind> {
        match path.rsplit('.').next()?.to_ascii_lowercase().as_str() {
            "docx" => Some(Kind::Document),
            "xlsx" => Some(Kind::Spreadsheet),
            "pptx" => Some(Kind::Presentation),
            _ => None,
        }
    }
}

/// What a read of spreadsheet cells is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "host", derive(Serialize))]
#[cfg_attr(feature = "engine", derive(Deserialize))]
#[cfg_attr(any(feature = "host", feature = "engine"), serde(rename_all = "snake_case"))]
pub enum Purpose {
    /// The block screen readers browse.
    Read,
    /// A clipboard copy.
    Copy,
}

/// A page or slide as laid out: its size in CSS px, and a slide's visibility and speaker notes.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct PageInfo {
    pub width: f64,
    pub height: f64,
    pub hidden: bool,
    pub notes: String,
}

/// A sheet's extent, frozen panes, used range, merged cells, and hidden tracks. CSS px.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct SheetLayout {
    pub width: f64,
    pub height: f64,
    pub frozen_rows: u32,
    pub frozen_cols: u32,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub used: Option<Range>,
    pub merges: Vec<Range>,
    pub hidden_rows: Vec<[u32; 2]>,
    pub hidden_cols: Vec<[u32; 2]>,
}

/// Row and column track offsets for a rendered spreadsheet viewport.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct GridMeta {
    pub start_row: u32,
    pub start_col: u32,
    pub row_offsets: Vec<f32>,
    pub col_offsets: Vec<f32>,
    pub row_indices: Option<Vec<u32>>,
    pub col_indices: Option<Vec<u32>>,
}

/// One cell as displayed, for clipboard copy or screen readers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct CellText {
    pub text: String,
    pub literal: bool,
}

/// Metadata returned once a document has been opened and laid out.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "engine", derive(Serialize))]
#[cfg_attr(feature = "host", derive(Deserialize))]
pub struct Opened {
    pub pages: Vec<PageInfo>,
    pub sheets: Vec<String>,
    pub wants_cjk: bool,
}

/// Decodes a framed JSON header payload directly from a UTF-8 byte slice without
/// buffering tagged enums through Serde's internal `ContentDeserializer`.
pub trait FrameDecode: Sized {
    fn from_json_slice(bytes: &[u8]) -> Result<Self, serde_json::Error>;
}

#[cfg(any(feature = "host", feature = "engine"))]
#[derive(Deserialize)]
struct TypeTag<'a> {
    #[serde(rename = "type", borrow)]
    ty: Cow<'a, str>,
}

/// Defines a `"type"`-tagged `snake_case` protocol enum whose `Serialize` derive and
/// `from_json_slice` / `FrameDecode` decoder are gated on separate Cargo features (`ser` and
/// `de`). Field-level Serde options use `@serde(...)` after any `///` or `#[...]` attributes so
/// they attach to the enum only when `ser` is enabled and to the generated `Fields` helper structs
/// only when `de` is enabled.
macro_rules! define_type_tagged_enum {
    (
        ser = $ser:tt,
        de = $de:tt,
        $(#[$enum_meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$var_meta:meta])*
                $tag:literal => $var:ident $({
                    $(
                        $(#[$field_meta:meta])*
                        $(@serde($($field_serde:tt)*))?
                        $field:ident : $ty:ty
                    ),* $(,)?
                })?
            ),* $(,)?
        }
    ) => {
        $(#[$enum_meta])*
        #[cfg_attr(feature = $ser, derive(serde::Serialize))]
        #[cfg_attr(feature = $ser, serde(tag = "type", rename_all = "snake_case"))]
        $vis enum $name {
            $(
                $(#[$var_meta])*
                $var $({
                    $(
                        $(#[$field_meta])*
                        $(#[cfg_attr(feature = $ser, serde($($field_serde)*))])?
                        $field: $ty,
                    )*
                })?,
            )*
        }

        #[cfg(feature = $de)]
        impl $name {
            /// Decodes a `"type"`-tagged JSON object directly into its variant without
            /// buffering through Serde's internal `ContentDeserializer`.
            pub fn from_json_slice(bytes: &[u8]) -> Result<Self, serde_json::Error> {
                const VARIANTS: &[&str] = &[$($tag),*];
                let text = core::str::from_utf8(bytes)
                    .map_err(<serde_json::Error as serde::de::Error>::custom)?;
                let peek: TypeTag<'_> = serde_json::from_str(text)?;
                match peek.ty.as_ref() {
                    $(
                        $tag => define_type_tagged_enum!(
                            @decode $name, $var, text,
                            $({ $($(#[serde($($field_serde)*)])? $field: $ty),* })?
                        ),
                    )*
                    other => Err(serde::de::Error::unknown_variant(other, VARIANTS)),
                }
            }
        }

        #[cfg(feature = $de)]
        impl FrameDecode for $name {
            fn from_json_slice(bytes: &[u8]) -> Result<Self, serde_json::Error> {
                Self::from_json_slice(bytes)
            }
        }
    };
    (
        @decode $name:ident, $var:ident, $text:expr,
        { $($(#[$field_meta:meta])* $field:ident : $ty:ty),* $(,)? }
    ) => {{
        #[derive(serde::Deserialize)]
        struct Fields {
            $($(#[$field_meta])* $field: $ty,)*
        }
        let decoded: Fields = serde_json::from_str($text)?;
        Ok($name::$var { $($field: decoded.$field),* })
    }};
    (@decode $name:ident, $var:ident, $_text:expr,) => {
        Ok($name::$var)
    };
}

define_type_tagged_enum! {
    ser = "host",
    de = "engine",
    /// Requests sent from desktop (`features/office`) to `opencode-office-engine`.
    #[derive(Clone, Debug)]
    pub enum Request {
        /// Open a document. Its raw OOXML bytes follow in the frame's binary payload.
        "open" => Open { doc_id: u64, kind: Kind, cjk_dir: Option<String>, now_serial: Option<f64> },
        /// Re-open an already loaded document (for example, once the CJK font pack arrives).
        "reopen" => Reopen { doc_id: u64, cjk_dir: Option<String>, now_serial: Option<f64> },
        /// Close a document and drop its worker thread.
        "close" => Close { doc_id: u64 },
        /// Rasterize page or slide `page` into an RGBA8 bitmap of `pixel_width` x `pixel_height`.
        "render_page" => RenderPage { doc_id: u64, page: usize, pixel_width: u32, pixel_height: u32, ticket: u64 },
        /// Read sheet `sheet`'s layout metadata.
        "layout" => Layout { doc_id: u64, sheet: usize },
        /// Render a spreadsheet viewport into an RGBA8 bitmap at `ratio` device px per CSS px.
        "render_frame" => RenderFrame { doc_id: u64, sheet: usize, viewport: [f64; 4], ratio: f64, pixel_width: u32, pixel_height: u32, ticket: u64 },
        /// Read cell display texts for screen readers or clipboard copy.
        "cells" => Cells { doc_id: u64, sheet: usize, range: Range, ticket: u64, purpose: Purpose },
        /// Query the scroll-coordinate rectangle of a cell.
        "position" => Position { doc_id: u64, sheet: usize, cell: [u32; 2], ticket: u64 },
        /// Opt-in negotiation sent only when `Response::Hello` advertised compatible `gpu_lane`
        /// capabilities. Requests same-adapter shared GPU frame transport for `offer.epoch`.
        "configure_gpu_lane" => ConfigureGpuLane { offer: GpuLaneOffer },
        /// Disables the shared GPU frame lane for `epoch`, reclaiming all pool slots on the engine
        /// and returning to standard RGBA8 byte frames.
        "disable_gpu_lane" => DisableGpuLane { epoch: u64, reason: String },
        /// Host-to-engine release credit retiring a previously published shared GPU pool slot.
        "release_gpu_slot" => ReleaseGpuSlot { epoch: u64, slot_id: u32, generation: u64, release: GpuSlotRelease },
        /// Hints the engine to retire idle shared GPU pool slots (sent only while a GPU lane is
        /// active, e.g. on `App::on_rest`, never to older byte-only engines).
        "trim_gpu_pool" => TrimGpuPool,
        /// Shut the engine down cleanly.
        "shutdown" => Shutdown,
    }
}

define_type_tagged_enum! {
    ser = "engine",
    de = "host",
    /// Responses sent from `opencode-office-engine` to desktop (`features/office`).
    #[derive(Clone, Debug)]
    pub enum Response {
        /// Sent once immediately after startup so the host verifies protocol compatibility.
        /// Older engines omit `gpu_lane`; older hosts ignore unknown fields.
        "hello" => Hello {
            protocol: u32,
            engine_version: String,
            @serde(default, skip_serializing_if = "Option::is_none")
            gpu_lane: Option<GpuLaneCapabilities>,
        },
        /// Reply to `Request::ConfigureGpuLane` or asynchronous fallback notification on device loss.
        "gpu_lane" => GpuLane { status: GpuLaneStatus },
        /// Registers or resizes one bounded shared GPU texture slot before any frame references it.
        "gpu_slot_registered" => GpuSlotRegistered { slot: GpuPoolSlot },
        /// Retires an idle shared GPU texture slot so the host updates its active pool byte quota
        /// while preserving per-slot generation and release-fence monotonicity watermarks.
        "gpu_slot_retired" => GpuSlotRetired { epoch: u64, slot_id: u32, generation: u64 },
        "opened" => Opened { doc_id: u64, opened: Opened },
        "failed" => Failed { doc_id: u64, error: String },
        /// Rendered page bitmap; `pixel_width * pixel_height * 4` RGBA8 bytes follow in binary payload.
        "page" => Page { doc_id: u64, page: usize, ticket: u64, css_width: f64, css_height: f64, pixel_width: u32, pixel_height: u32 },
        /// Rendered page stored in a registered shared GPU texture slot (zero binary payload).
        /// Carries the exact per-page `ticket` so distinct requested pages are never dropped.
        "page_gpu" => PageGpu { doc_id: u64, page: usize, ticket: u64, css_width: f64, css_height: f64, frame: GpuFrame },
        "page_failed" => PageFailed { doc_id: u64, page: usize, ticket: u64, error: String },
        "layout" => Layout { doc_id: u64, sheet: usize, layout: Result<SheetLayout, String> },
        /// Rendered sheet viewport; `pixel_width * pixel_height * 4` RGBA8 bytes follow in binary payload.
        "frame" => Frame {
            doc_id: u64,
            sheet: usize,
            ticket: u64,
            css_width: f64,
            css_height: f64,
            pixel_width: u32,
            pixel_height: u32,
            grid: GridMeta,
            links: Vec<HyperlinkRegion>,
            viewport: [f64; 4],
        },
        /// Rendered sheet viewport stored in a registered shared GPU texture slot (zero binary payload).
        "frame_gpu" => FrameGpu {
            doc_id: u64,
            sheet: usize,
            ticket: u64,
            css_width: f64,
            css_height: f64,
            grid: GridMeta,
            links: Vec<HyperlinkRegion>,
            viewport: [f64; 4],
            frame: GpuFrame,
        },
        "frame_failed" => FrameFailed { doc_id: u64, sheet: usize, ticket: u64, error: String },
        "cells" => Cells { doc_id: u64, sheet: usize, range: Range, ticket: u64, cells: Result<Vec<Vec<CellText>>, String> },
        "copied" => Copied { doc_id: u64, sheet: usize, ticket: u64, copy: Result<(String, String), String> },
        "position" => Position { doc_id: u64, sheet: usize, ticket: u64, rect: Result<[f64; 4], String> },
    }
}

/// Writes one framed message: `[json_len: u32 LE][bin_len: u32 LE][json][bin]`.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T, payload: &[u8]) -> io::Result<()> {
    let json = serde_json::to_vec(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_frame_dyn(writer, &json, payload)
}

#[inline(never)]
fn write_frame_dyn(writer: &mut dyn Write, json: &[u8], payload: &[u8]) -> io::Result<()> {
    if json.len() > MAX_JSON_BYTES || payload.len() > MAX_BIN_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "office protocol frame exceeds size limit"));
    }
    let mut header = [0u8; 8];
    header[0..4].copy_from_slice(&(json.len() as u32).to_le_bytes());
    header[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(json)?;
    if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    writer.flush()
}

/// Reads one framed message. Returns `Ok(None)` on clean EOF before the header.
pub fn read_frame<R: Read, T: FrameDecode>(reader: &mut R) -> io::Result<Option<(T, Vec<u8>)>> {
    let Some((json, payload)) = read_frame_dyn(reader)? else {
        return Ok(None);
    };
    let msg = T::from_json_slice(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some((msg, payload)))
}

#[inline(never)]
fn read_frame_dyn(reader: &mut dyn Read) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut header = [0u8; 8];
    let mut filled = 0;
    while filled < header.len() {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated office frame header")),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let json_len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let bin_len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if json_len == 0 || json_len > MAX_JSON_BYTES || bin_len > MAX_BIN_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("invalid office frame lengths ({json_len}, {bin_len})")));
    }
    let mut json = vec![0u8; json_len];
    reader.read_exact(&mut json)?;
    let mut payload = vec![0u8; bin_len];
    if bin_len > 0 {
        reader.read_exact(&mut payload)?;
    }
    Ok(Some((json, payload)))
}
