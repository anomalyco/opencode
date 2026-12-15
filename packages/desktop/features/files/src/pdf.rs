//! Inline PDF document helpers for the Files pane: extension detection, bounded size limits,
//! local workspace path confinement, and generic fallback stage.

use std::sync::Arc;

use opencode_kit::client::Server;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_MED};
use opencode_ui::widgets::button as ui_button;
use rune::{Align, El, IntoTextStr, Tx, col, el, icon, row, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use crate::FilesHost;

/// Maximum inline PDF payload accepted for preview (512 MiB native / 64 MiB wasm32).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_PDF_BYTES: usize = 512 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub const MAX_PDF_BYTES: usize = 64 * 1024 * 1024;

/// Loaded PDF metadata and bounded bytes (or `None` when the file exceeded [`MAX_PDF_BYTES`]).
#[derive(Clone, Debug)]
pub struct FilePdf {
    pub size: usize,
    pub bytes: Option<Arc<[u8]>>,
}

impl FilePdf {
    /// Toolbar metadata items (`PDF · 142 KB`), matching `image::FileImage::meta`.
    pub fn meta(&self) -> Vec<String> {
        vec![
            opencode_i18n::t!("model.details.input.pdf").to_owned(),
            opencode_i18n::bytes(self.size as u64),
        ]
    }

    /// Whether this PDF currently holds buffered bytes (false when oversized or already evicted).
    pub(crate) fn has_bytes(&self) -> bool {
        self.bytes.is_some()
    }

    /// Approximate heap bytes owned by this PDF's buffered `Arc<[u8]>`, deduplicated via `seen`.
    pub(crate) fn estimated_bytes(&self, seen: &mut rustc_hash::FxHashSet<usize>) -> usize {
        self.bytes.as_ref().map_or(0, |b| {
            let ptr = Arc::as_ptr(b).cast::<()>().addr();
            if seen.insert(ptr) { b.len() } else { 0 }
        })
    }
}

/// Whether `path` names a `.pdf` document (non-empty stem, case-insensitive extension).
pub fn is_pdf(path: &str) -> bool {
    opencode_kit::path::basename(path)
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("pdf"))
}

/// Confinement decision for reading a `.pdf` file on the active server.
pub(crate) enum LocalPdfCheck {
    /// Fetch bytes over the live [`Server`] (remote server, paired-machine, skill, or `wasm32`).
    Remote,
    /// Verified local fixed-drive file path safe to read directly off the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    Verified(String),
    /// Refused local path (symlink/junction escape, UNC/autofs, non-file, or missing).
    #[cfg(not(target_arch = "wasm32"))]
    Refused,
}

/// Verifies local `.pdf` confinement before reading bytes so symlinks, junctions, and UNC/autofs
/// paths cannot bypass workspace containment on native local servers.
pub(crate) fn check_local_pdf(
    host: &dyn FilesHost,
    server: &Server,
    sid: &str,
    directory: &str,
    path: &str,
) -> LocalPdfCheck {
    if !server.is_local() || crate::data::is_virtual(path) {
        return LocalPdfCheck::Remote;
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (host, sid, directory);
        LocalPdfCheck::Remote
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if opencode_kit::path::is_absolute(path) {
            return match browser_policy::verify_local_path(path) {
                Ok(v) if v.is_file => LocalPdfCheck::Verified(v.path),
                _ => LocalPdfCheck::Refused,
            };
        }
        let root = host
            .session_physical_directory(sid)
            .unwrap_or_else(|| directory.to_owned());
        let candidate = std::path::Path::new(&root)
            .join(path)
            .to_string_lossy()
            .into_owned();
        match browser_policy::verify_within_root(&candidate, &root, true) {
            Some(verified) => LocalPdfCheck::Verified(verified),
            None => LocalPdfCheck::Refused,
        }
    }
}

/// Resolves local confinement before starting a read worker: returns `Some(Some(path))` for a
/// verified local PDF, `Some(None)` for non-PDFs or remote/virtual PDFs, and `None` when a local
/// PDF was refused (already marked missing and cleared).
pub(crate) fn prepare_pdf_read(
    host: &mut dyn FilesHost,
    server: &Server,
    sid: &str,
    directory: &str,
    path: &str,
) -> Option<Option<String>> {
    if !is_pdf(path) {
        return Some(None);
    }
    match check_local_pdf(host, server, sid, directory, path) {
        LocalPdfCheck::Remote => Some(None),
        #[cfg(not(target_arch = "wasm32"))]
        LocalPdfCheck::Verified(p) => Some(Some(p)),
        #[cfg(not(target_arch = "wasm32"))]
        LocalPdfCheck::Refused => {
            refuse_local_pdf(host, sid, path);
            None
        }
    }
}

/// Marks a refused local `.pdf` as missing and tears down any prior preview without touching
/// `/api/fs/read/...`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn refuse_local_pdf(host: &mut dyn FilesHost, sid: &str, path: &str) {
    host.files_mut().clear_read_and_set_doc(sid, path, |d| d.set_missing(), |ws, _| {
        ws.pdfs.remove(path);
    });
    host.close_pdf_preview(sid, path);
}

/// Reads a confinement-verified local `.pdf` off the UI thread from a single open file descriptor
/// with bounded reads so oversized or concurrently replaced files never allocate unbounded RAM.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_verified_local(path: &str) -> crate::data::FilePayload {
    use std::io::Read as _;

    use opencode_kit::wire_error::{WireError, WireKind};

    let io_err = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            crate::data::FilePayload::Missing
        } else {
            crate::data::FilePayload::Failed(WireError {
                method: "GET",
                path: path.to_owned(),
                kind: WireKind::Other(e.to_string()),
            })
        }
    };
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return io_err(e),
    };
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return io_err(e),
    };
    if !meta.is_file() {
        return crate::data::FilePayload::Missing;
    }
    let meta_len = meta.len();
    if meta_len > MAX_PDF_BYTES as u64 {
        return crate::data::FilePayload::PdfTooLarge(usize::try_from(meta_len).unwrap_or(usize::MAX));
    }
    let cap = usize::try_from(meta_len).unwrap_or(0).min(MAX_PDF_BYTES);
    let mut buf = Vec::with_capacity(cap);
    if let Err(e) = std::io::Read::take(&file, (MAX_PDF_BYTES as u64) + 1).read_to_end(&mut buf) {
        return io_err(e);
    }
    if buf.len() > MAX_PDF_BYTES {
        return crate::data::FilePayload::PdfTooLarge(buf.len());
    }
    crate::data::FilePayload::Pdf(buf)
}

/// Shared fallback stage for media types that cannot render inline (oversized/unsupported PDFs
/// and undecodable videos): centered warning card, optional primary action, and OS reveal button.
#[allow(clippy::too_many_arguments)]
pub(crate) fn unavailable_media_stage<H: FilesHost + 'static>(
    s: &H,
    p: &Pal,
    path: &str,
    stage_key: &'static str,
    card_key: &'static str,
    reveal_key: &'static str,
    title: impl IntoTextStr,
    detail: impl IntoTextStr,
    primary: Option<El>,
) -> El {
    let outside = crate::data::is_outside(path);
    let can_reveal = !crate::data::is_virtual(path)
        && if outside { s.can_reveal_outside() } else { s.can_open_in() };
    let mut actions: Vec<El> = primary.into_iter().collect();
    if can_reveal {
        let at = path.to_owned();
        let label = opencode_i18n::t!("plugin.file.view.reveal", app = s.open_in_finder_label());
        let variant = if actions.is_empty() { ButtonVariant::Neutral } else { ButtonVariant::Ghost };
        actions.push(
            ui_button(label, variant)
                .build(&kit(p))
                .key(reveal_key)
                .on_press(move |h: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if opencode_kit::path::is_absolute(&at) {
                        crate::links::reveal_outside_file(h, &at);
                    } else {
                        h.open_in_reveal(&at);
                    }
                }),
        );
    }
    let mut card = col()
        .key(card_key)
        .max_w(360.0)
        .gap(8.0)
        .items_center()
        .child(icon(&ic::OUTLINE_HEXAGONAL_WARNING, 20.0).color(p.muted))
        .child(text(title).font(UI_MED).color(p.text).align(Align::Center).wrap())
        .child(text(detail).font(UI).color(p.muted).align(Align::Center).wrap());
    if !actions.is_empty() {
        let mut bar = row().mt(8.0).gap(8.0).center_y();
        for btn in actions {
            bar = bar.child(btn);
        }
        card = card.child(bar);
    }
    el().key(stage_key)
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(p.layer1)
        .padding(24.0)
        .center()
        .child(card)
}

/// Generic fallback stage rendered when the host cannot display an inline PDF preview (for
/// example oversized PDFs or hosts without a browser engine).
pub(crate) fn fallback_stage<H: FilesHost + 'static>(s: &H, p: &Pal, path: &str, size: usize) -> El {
    let primary = (!crate::data::is_outside(path) && s.can_open_in())
        .then(|| s.open_in_current())
        .flatten()
        .map(|cur| {
            let at = path.to_owned();
            let label = opencode_i18n::t!("plugin.file.open.ariaLabel", app = cur.label);
            ui_button(label, ButtonVariant::Neutral)
                .build(&kit(p))
                .key("artifact-pdf-open-in")
                .on_press(move |h: &mut H, tx: &mut Tx| {
                    tx.instant();
                    h.open_in_launch_current(&at, false, false);
                })
        });
    let kind = opencode_i18n::t!("model.details.input.pdf");
    unavailable_media_stage(
        s,
        p,
        path,
        "artifact-pdf-stage",
        "artifact-pdf-unavailable",
        "artifact-pdf-reveal",
        opencode_i18n::t!("ui.fileMedia.state.unavailable", kind = kind),
        opencode_i18n::t!("plugin.file.view.binary", size = opencode_i18n::bytes(size as u64)),
        primary,
    )
}
