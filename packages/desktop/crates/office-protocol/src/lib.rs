//! Versioned binary-framed stdio protocol shared between `opencode-feature-office` and the
//! standalone `opencode-office-engine` sidecar process.
//!
//! Because all values cross an explicit JSON + raw-bytes framing boundary instead of a Rust ABI,
//! the installed office engine survives across desktop updates unless `PROTOCOL_VERSION` or
//! `OFFICE_ENGINE_REVISION` changes.

#![forbid(unsafe_code)]

pub mod cjk;
mod links;

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use links::{HyperlinkRegion, link_location, link_url};

/// Wire protocol version verified in the initial `Hello` handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum JSON header payload accepted in one frame (16 MiB).
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
/// Maximum binary payload accepted in one frame (256 MiB: covers 4096x4096 RGBA8 bitmaps and large OOXML files).
pub const MAX_BIN_BYTES: usize = 256 * 1024 * 1024;

/// A range of cells, zero-based and inclusive: top, left, bottom, right.
pub type Range = [u32; 4];

/// The sheet's last cell, zero-based: row 1,048,576 in column XFD.
pub const LAST_CELL: [u32; 2] = [1_048_575, 16_383];

/// An Office file's format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// The block screen readers browse.
    Read,
    /// A clipboard copy.
    Copy,
}

/// A page or slide as laid out: its size in CSS px, and a slide's visibility and speaker notes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PageInfo {
    pub width: f64,
    pub height: f64,
    pub hidden: bool,
    pub notes: String,
}

/// A sheet's extent, frozen panes, used range, merged cells, and hidden tracks. CSS px.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GridMeta {
    pub start_row: u32,
    pub start_col: u32,
    pub row_offsets: Vec<f32>,
    pub col_offsets: Vec<f32>,
    pub row_indices: Option<Vec<u32>>,
    pub col_indices: Option<Vec<u32>>,
}

/// One cell as displayed, for clipboard copy or screen readers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellText {
    pub text: String,
    pub literal: bool,
}

/// Metadata returned once a document has been opened and laid out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Opened {
    pub pages: Vec<PageInfo>,
    pub sheets: Vec<String>,
    pub wants_cjk: bool,
}

/// Requests sent from desktop (`features/office`) to `opencode-office-engine`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Open a document. Its raw OOXML bytes follow in the frame's binary payload.
    Open { doc_id: u64, kind: Kind, cjk_dir: Option<String>, now_serial: Option<f64> },
    /// Re-open an already loaded document (for example, once the CJK font pack arrives).
    Reopen { doc_id: u64, cjk_dir: Option<String>, now_serial: Option<f64> },
    /// Close a document and drop its worker thread.
    Close { doc_id: u64 },
    /// Rasterize page or slide `page` into an RGBA8 bitmap of `pixel_width` x `pixel_height`.
    RenderPage { doc_id: u64, page: usize, pixel_width: u32, pixel_height: u32, ticket: u64 },
    /// Read sheet `sheet`'s layout metadata.
    Layout { doc_id: u64, sheet: usize },
    /// Render a spreadsheet viewport into an RGBA8 bitmap at `ratio` device px per CSS px.
    RenderFrame { doc_id: u64, sheet: usize, viewport: [f64; 4], ratio: f64, pixel_width: u32, pixel_height: u32, ticket: u64 },
    /// Read cell display texts for screen readers or clipboard copy.
    Cells { doc_id: u64, sheet: usize, range: Range, ticket: u64, purpose: Purpose },
    /// Query the scroll-coordinate rectangle of a cell.
    Position { doc_id: u64, sheet: usize, cell: [u32; 2], ticket: u64 },
    /// Shut the engine down cleanly.
    Shutdown,
}

/// Responses sent from `opencode-office-engine` to desktop (`features/office`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    /// Sent once immediately after startup so the host verifies protocol compatibility.
    Hello { protocol: u32, engine_version: String },
    Opened { doc_id: u64, opened: Opened },
    Failed { doc_id: u64, error: String },
    /// Rendered page bitmap; `pixel_width * pixel_height * 4` RGBA8 bytes follow in binary payload.
    Page { doc_id: u64, page: usize, ticket: u64, css_width: f64, css_height: f64, pixel_width: u32, pixel_height: u32 },
    PageFailed { doc_id: u64, page: usize, ticket: u64, error: String },
    Layout { doc_id: u64, sheet: usize, layout: Result<SheetLayout, String> },
    /// Rendered sheet viewport; `pixel_width * pixel_height * 4` RGBA8 bytes follow in binary payload.
    Frame {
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
    FrameFailed { doc_id: u64, sheet: usize, ticket: u64, error: String },
    Cells { doc_id: u64, sheet: usize, range: Range, ticket: u64, cells: Result<Vec<Vec<CellText>>, String> },
    Copied { doc_id: u64, sheet: usize, ticket: u64, copy: Result<(String, String), String> },
    Position { doc_id: u64, sheet: usize, ticket: u64, rect: Result<[f64; 4], String> },
}

/// Writes one framed message: `[json_len: u32 LE][bin_len: u32 LE][json][bin]`.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T, payload: &[u8]) -> io::Result<()> {
    let json = serde_json::to_vec(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if json.len() > MAX_JSON_BYTES || payload.len() > MAX_BIN_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "office protocol frame exceeds size limit"));
    }
    let mut header = [0u8; 8];
    header[0..4].copy_from_slice(&(json.len() as u32).to_le_bytes());
    header[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(&json)?;
    if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    writer.flush()
}

/// Reads one framed message. Returns `Ok(None)` on clean EOF before the header.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> io::Result<Option<(T, Vec<u8>)>> {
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
    let msg = serde_json::from_slice(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some((msg, payload)))
}
