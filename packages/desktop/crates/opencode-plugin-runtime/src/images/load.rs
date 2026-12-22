//! One image's load, as an explicit machine (Desktop's `<img>` behind `site-icon.tsx`'s
//! `loading | loaded | failed`): its bytes are fetched on the store's worker, decoded by Rune's
//! image cache on its own threads, and then it has pixels or it failed. Where the bytes come
//! from is a [`Source`]; reading one runs on the worker, never on the UI thread.

use std::path::PathBuf;
use std::sync::Arc;

use rune::{Image, Pixels};

/// Builds an error message out of line, so the happy path keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn fail(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Where an image is.
pub enum Load {
    /// Its bytes are on their way from the worker.
    Fetching,
    /// Rune's image cache decodes them (`size` is populated when re-hydrating from [`Load::Dehydrated`]
    /// so layout stays stable while pixels decode off the UI thread).
    Decoding { image: Image, bytes: Arc<[u8]>, size: Option<[u32; 2]> },
    Loaded { image: Image, bytes: Arc<[u8]>, size: [u32; 2] },
    /// Decoded pixels dropped during quiet maintenance while keeping the `ImageId` handle, encoded
    /// bytes, and pixel dimensions alive for transparent on-demand re-decode.
    Dehydrated { bytes: Arc<[u8]>, size: [u32; 2] },
    /// Live updatable RGBA8 GPU frame surface (`Images:CreateSurface`, `Images:UpdateRgba`).
    Surface { pixels: Pixels, size: [u32; 2], handle_gen: u64 },
    Failed(String),
}

pub enum LoadEvent {
    /// The worker's answer, the bytes already handed to the image cache.
    Fetched(Result<(Image, Arc<[u8]>), String>),
    /// The image cache settled the decode (`Image::is_ready`).
    Decoded,
    /// Quiet maintenance dropped decoded pixels while keeping encoded `bytes` and `size`.
    Dehydrate,
    /// A render or `Images:State` touched a dehydrated image and started an off-thread re-decode.
    Rehydrate(Image),
}

/// What a transition asks of the store.
#[derive(Debug, PartialEq, Eq)]
pub enum LoadEffect {
    /// What `Images:State` answers moved: the renders that read it run again.
    Changed,
}

impl Load {
    pub fn step(self, event: LoadEvent) -> (Load, Option<LoadEffect>) {
        match (self, event) {
            (Load::Fetching, LoadEvent::Fetched(Ok((image, bytes)))) => {
                (Load::Decoding { image, bytes, size: None }, None)
            }
            (Load::Fetching, LoadEvent::Fetched(Err(why))) => (Load::Failed(why), Some(LoadEffect::Changed)),
            (Load::Decoding { image, bytes, .. }, LoadEvent::Decoded) => {
                let next = match (image.error(), image.size()) {
                    (Some(e), _) => Load::Failed(e.to_string()),
                    // An image with no pixels failed, as Desktop checks `naturalWidth > 0`.
                    (None, Some(size @ [w, h])) if w > 0 && h > 0 => Load::Loaded { image, bytes, size },
                    (None, _) => Load::Failed("the image has no pixels".into()),
                };
                (next, Some(LoadEffect::Changed))
            }
            (Load::Loaded { bytes, size, .. }, LoadEvent::Dehydrate) if !bytes.is_empty() => {
                (Load::Dehydrated { bytes, size }, None)
            }
            (Load::Dehydrated { bytes, size }, LoadEvent::Rehydrate(image)) => {
                (Load::Decoding { image, bytes, size: Some(size) }, None)
            }
            (state, _) => (state, None),
        }
    }

    /// `Images:State`'s status.
    pub fn status(&self) -> &'static str {
        match self {
            Load::Fetching | Load::Decoding { .. } | Load::Dehydrated { .. } => "loading",
            Load::Loaded { .. } | Load::Surface { .. } => "loaded",
            Load::Failed(_) => "failed",
        }
    }

    pub fn image(&self) -> Option<&Image> {
        match self {
            Load::Decoding { image, .. } | Load::Loaded { image, .. } => Some(image),
            Load::Fetching | Load::Dehydrated { .. } | Load::Surface { .. } | Load::Failed(_) => None,
        }
    }

    /// The GPU-backed `Pixels` handle for rendering in `ui.image` and `ui.surface`.
    pub fn pixels(&self) -> Option<&Pixels> {
        match self {
            Load::Decoding { image, .. } | Load::Loaded { image, .. } => Some(image.pixels()),
            Load::Surface { pixels, .. } => Some(pixels),
            Load::Fetching | Load::Dehydrated { .. } | Load::Failed(_) => None,
        }
    }

    /// Pixel dimensions once known (preserved across [`Load::Dehydrated`] and re-hydration).
    pub fn size(&self) -> Option<[u32; 2]> {
        match self {
            Load::Loaded { size, .. } | Load::Dehydrated { size, .. } | Load::Surface { size, .. } => Some(*size),
            Load::Decoding { size, .. } => *size,
            Load::Fetching | Load::Failed(_) => None,
        }
    }

    /// Structural handle generation: changes when a `Surface` is created or replaces a static image.
    pub fn handle_gen(&self) -> u64 {
        match self {
            Load::Surface { handle_gen, .. } => *handle_gen,
            _ => 0,
        }
    }

    pub fn bytes(&self) -> Option<&Arc<[u8]>> {
        match self {
            Load::Decoding { bytes, .. } | Load::Loaded { bytes, .. } | Load::Dehydrated { bytes, .. } => Some(bytes),
            Load::Fetching | Load::Surface { .. } | Load::Failed(_) => None,
        }
    }
}

/// Where an image's bytes are read from (`Images:Load`'s `src`).
pub enum Source {
    /// The web, as a browser loads an `<img>`.
    Web(String),
    /// A path on the window's server, with its sign-in.
    Server { server: opencode_kit::client::Server, path: String },
    /// A `data:` URL.
    Data(String),
    /// A file of a plugin's folder.
    File(PathBuf),
    /// A workspace-confined local image file, resolved and canonicalized on the worker thread.
    WorkspaceFile { root: String, path: String },
    /// A text file of a built-in plugin's embedded copy (an SVG).
    Embedded(&'static str),
}

impl Source {
    /// Reads the bytes (on the store's worker).
    pub async fn read(self) -> Result<Vec<u8>, String> {
        match self {
            Source::Web(url) => opencode_platform::web_fetch::get(&url).await,
            Source::Server { server, path } => server.get_bytes(&path).await.map_err(|e| e.to_string()),
            Source::Data(url) => data_url(&url),
            Source::File(path) => read_file_bounded(&path),
            Source::WorkspaceFile { root, path } => read_workspace_file_bounded(&root, &path),
            Source::Embedded(text) => Ok(text.as_bytes().to_vec()),
        }
    }
}

/// Maximum local image file size read for a plugin image (32 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_FILE_IMAGE_BYTES: u64 = 32 << 20;

#[cfg(not(target_arch = "wasm32"))]
fn read_workspace_file_bounded(root: &str, rel: &str) -> Result<Vec<u8>, String> {
    let (canon_root, target) = crate::watcher::confine_path(root, rel, false)?;
    let canon = std::fs::canonicalize(&target).map_err(|e| fail(format_args!("{rel}: {e}")))?;
    if !canon.starts_with(&canon_root) {
        return Err("image path escapes the active workspace".into());
    }
    let meta = std::fs::metadata(&canon).map_err(|e| fail(format_args!("{rel}: {e}")))?;
    check_image_file(&meta, rel)?;
    read_checked_file(&canon, meta.len())
}

#[cfg(target_arch = "wasm32")]
fn read_workspace_file_bounded(_root: &str, _rel: &str) -> Result<Vec<u8>, String> {
    Err("workspace image loading is unavailable on wasm32".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn read_file_bounded(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| fail(format_args!("{}: {e}", path.display())))?;
    check_image_file(&meta, path.display())?;
    read_checked_file(path, meta.len())
}

#[cfg(target_arch = "wasm32")]
fn read_file_bounded(_path: &std::path::Path) -> Result<Vec<u8>, String> {
    Err("file image loading is unavailable on wasm32".into())
}

/// Refuses a non-regular file (checked before `open`, so a FIFO or device never blocks the read)
/// and one over the size limit; `label` names it in the error.
#[cfg(not(target_arch = "wasm32"))]
fn check_image_file(meta: &std::fs::Metadata, label: impl std::fmt::Display) -> Result<(), String> {
    if !meta.is_file() {
        return Err(fail(format_args!("{label}: not a regular file")));
    }
    if meta.len() > MAX_FILE_IMAGE_BYTES {
        return Err(fail(format_args!("{label}: image exceeds 32 MiB limit")));
    }
    Ok(())
}

/// Reads `path`, already checked by [`check_image_file`] at `len` bytes, with one `stat` in all:
/// the buffer is sized from that check and the read stays bounded if the file grew since.
#[cfg(not(target_arch = "wasm32"))]
fn read_checked_file(path: &std::path::Path, len: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| fail(format_args!("{}: {e}", path.display())))?;
    let mut bytes = Vec::with_capacity(len.min(MAX_FILE_IMAGE_BYTES) as usize);
    file.take(MAX_FILE_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| fail(format_args!("{}: {e}", path.display())))?;
    if bytes.len() as u64 > MAX_FILE_IMAGE_BYTES {
        return Err(fail(format_args!("{}: image exceeds 32 MiB limit", path.display())));
    }
    Ok(bytes)
}

/// Maximum `data:` URL length decoded for a plugin image (16 MiB encoded).
const MAX_DATA_URL_BYTES: usize = 16 << 20;

/// A `data:[<type>][;base64],<data>` URL's bytes.
fn data_url(url: &str) -> Result<Vec<u8>, String> {
    if url.len() > MAX_DATA_URL_BYTES {
        return Err("data URL exceeds 16 MiB limit".into());
    }
    use base64::Engine as _;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    // As browsers read them: padding optional, whitespace ignored.
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let rest = url.get(..5).filter(|s| s.eq_ignore_ascii_case("data:")).map(|_| &url[5..]).ok_or("not a data URL")?;
    let (meta, payload) = rest.split_once(',').ok_or("a data URL needs a comma")?;
    if meta.rsplit(';').next().is_some_and(|p| p.trim().eq_ignore_ascii_case("base64")) {
        let clean: Vec<u8> = percent_decode(payload).into_iter().filter(|c| !c.is_ascii_whitespace()).collect();
        return LENIENT.decode(clean).map_err(|e| fail(format_args!("data URL: {e}")));
    }
    Ok(percent_decode(payload))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// The MIME type of encoded image bytes, for the viewer's file (a drag out, Copy image).
pub fn mime(bytes: &[u8]) -> &'static str {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xFF, 0xD8, ..] => "image/jpeg",
        [b'G', b'I', b'F', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [b'B', b'M', ..] => "image/bmp",
        [0, 0, 1, 0, ..] => "image/x-icon",
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', b'f', ..] => "image/avif",
        _ => "image/svg+xml",
    }
}
