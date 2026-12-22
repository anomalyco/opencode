//! Right-clicking in the timeline: an image's items (Copy Image, Save Image As…, Open in
//! Preview), which a host puts before a message's own (`TimelineHost::context_menu`).

use std::path::Path;

use rune::{ClipboardContent, ClipboardImage, El, FileDialogOptions, PointerPress, PopupItem, PopupMenu, SelectionMenuContext, Tx};

use super::Dragged;
use super::drag::save_file_name;
use crate::TimelineHost;

pub const COPY: &str = "image-copy";
pub const SAVE: &str = "image-save";
pub const OPEN: &str = "image-open";

/// What a right-click landed on: message `message` in `session`, an image, or an image in a
/// message (`image` and `message` both set).
#[derive(Clone, Debug, Default)]
pub struct MenuAt {
    pub session: Option<String>,
    pub message: Option<String>,
    pub image: Option<Dragged>,
}

/// The image items, in order, as `(id, title)`.
pub fn items() -> [(&'static str, &'static str); 3] {
    let open = if cfg!(target_arch = "wasm32") {
        opencode_i18n::t!("rune.image.open")
    } else if cfg!(target_os = "macos") {
        opencode_i18n::t!("rune.image.revealFinder")
    } else if cfg!(windows) {
        opencode_i18n::t!("rune.image.revealExplorer")
    } else {
        opencode_i18n::t!("rune.image.revealFolder")
    };
    [(COPY, opencode_i18n::t!("rune.image.copy")), (SAVE, opencode_i18n::t!("rune.image.save")), (OPEN, open)]
}

/// `e` opens the timeline's menu for `at` on a right-click, in the open session unless `at`
/// names one.
pub fn on<S: TimelineHost>(e: El, at: MenuAt) -> El {
    e.on_secondary_press(move |s: &mut S, press: PointerPress, tx: &mut Tx| {
        let mut at = at.clone();
        if at.session.is_none() {
            at.session = s.active_session_id().map(str::to_owned);
        }
        s.context_menu(at, press, tx)
    })
}

/// `e`, an image showing `d`, opens its menu on a right-click, with message `message`'s items
/// after its own when it sits in one.
pub fn on_image<S: TimelineHost>(e: El, d: Dragged, message: Option<&str>) -> El {
    on::<S>(e, MenuAt { session: None, message: message.map(str::to_owned), image: Some(d) })
}

/// `e`, message `message`'s face, opens its menu on a right-click.
///
/// On touch hosts, long-pressing selectable text selects the word under the finger and opens
/// Rune's selection menu instead: a nearer `selection_menu` wins over this outer secondary
/// press, while a hold outside the text still opens the message menu. The host extends the
/// selection menu with message actions (`TimelineHost::message_selection_menu`).
pub fn on_message<S: TimelineHost>(e: El, session: &str, message: &str) -> El {
    let session = (!session.is_empty()).then(|| session.to_owned());
    let e = if crate::style::touch_controls() {
        let build_session = session.clone().unwrap_or_default();
        let pick_session = build_session.clone();
        let build_message = message.to_owned();
        let pick_message = message.to_owned();
        e.selection_menu(
            move |s: &S, ctx: &SelectionMenuContext, menu: PopupMenu| {
                s.message_selection_menu(&build_session, &build_message, ctx, menu)
            },
            move |s: &mut S, id: &str, ctx: &SelectionMenuContext, tx: &mut Tx| {
                s.run_message_selection_menu_item(&pick_session, &pick_message, id, ctx, tx);
            },
        )
    } else {
        e
    };
    on::<S>(e, MenuAt { session, message: Some(message.to_owned()), image: None })
}

/// A read-only host's menu: the image's items, at the pointer; nothing for a message alone.
pub fn open_default<S: TimelineHost>(s: &mut S, at: MenuAt, press: PointerPress, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        open_default_impl(s, at, press, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        super::markdown::split_bridge::menu_open_default(s, at, press, tx);
    }
}

pub(super) fn open_default_impl<S: TimelineHost>(_s: &mut S, at: MenuAt, press: PointerPress, tx: &mut Tx) {
    let Some(d) = at.image else { return };
    let menu = items().into_iter().fold(PopupMenu::new(), |m, (id, title)| m.item(PopupItem::new(id, title)));
    tx.popup_menu(menu, press, move |s: &mut S, picked, tx| {
        if let Some(id) = picked {
            run_impl(s, &d, id, tx);
        }
    });
}

mod ops {
    use rune::{FileDialogOptions, Tx};

    use super::super::MediaStore;
    use crate::TimelineHost;

    pub(super) trait MenuOps: 'static {
        fn media_store(&self) -> &MediaStore;
        fn save_file(&self, options: FileDialogOptions, bytes: std::sync::Arc<[u8]>, tx: &mut Tx);
        #[cfg(not(target_arch = "wasm32"))]
        fn open_file(&mut self, path: std::path::PathBuf);
    }

    const _: Option<&dyn MenuOps> = None;

    impl<S: TimelineHost> MenuOps for S {
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        #[cfg(not(target_arch = "wasm32"))]
        fn save_file(&self, options: FileDialogOptions, bytes: std::sync::Arc<[u8]>, tx: &mut Tx) {
            tx.save_file(options, move |_: &mut S, answer, _| {
                if let Ok(Some(path)) = answer {
                    super::write_saved_image(&path, &bytes);
                }
            });
        }
        #[cfg(target_arch = "wasm32")]
        fn save_file(&self, options: FileDialogOptions, _bytes: std::sync::Arc<[u8]>, tx: &mut Tx) {
            tx.save_file(options, |_: &mut S, _, _| {});
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn open_file(&mut self, path: std::path::PathBuf) {
            <S as TimelineHost>::open_file(self, path);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn write_saved_image(path: &Path, bytes: &[u8]) {
    if let Err(e) = std::fs::write(path, bytes) {
        std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("save image: {e}\n")).ok();
    }
}

/// Runs image item `id` on `d`. False when `id` isn't an image item.
#[inline]
pub fn run<S: TimelineHost>(s: &mut S, d: &Dragged, id: &str, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        run_impl(s, d, id, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        super::markdown::split_bridge::menu_run(s, d, id, tx)
    }
}

#[inline]
pub(super) fn run_impl<S: TimelineHost>(s: &mut S, d: &Dragged, id: &str, tx: &mut Tx) -> bool {
    run_inner(s, d, id, tx)
}

#[inline(never)]
fn run_inner(s: &mut dyn ops::MenuOps, d: &Dragged, id: &str, tx: &mut Tx) -> bool {
    match id {
        COPY => copy_image(s.media_store(), d, tx),
        SAVE => {
            let Some((bytes, hint)) = s.media_store().image_bytes(d) else { return true };
            let options = FileDialogOptions {
                title: opencode_i18n::t!("rune.image.save").trim_end_matches('\u{2026}').to_owned(),
                file_name: Some(save_file_name(&hint, &bytes)),
                ..Default::default()
            };
            s.save_file(options, bytes, tx);
        }
        OPEN => {
            #[cfg(target_arch = "wasm32")]
            if let Some((bytes, _)) = s.media_store().image_bytes(d)
                && let Some(mime) = safe_raster_mime(&bytes)
            {
                web::open_image_blob(&bytes, mime);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(path) = s.media_store().image_file(d) {
                s.open_file(path);
            }
        }
        _ => return false,
    }
    true
}

#[inline(never)]
fn copy_image(store: &super::MediaStore, d: &Dragged, tx: &mut Tx) {
    if let Some(content) = clipboard_in(store, d) {
        tx.copy_rich(content);
        return;
    }
    #[cfg(target_arch = "wasm32")]
    {
        // GPU-only WebGPU handles release CPU pixels after upload, so transcode non-PNG rasters
        // (JPEG/WebP/AVIF/GIF/BMP/ICO) from their retained encoded bytes directly via the
        // Clipboard API with a synchronous `ClipboardItem({ 'image/png': promise })` call that
        // preserves browser user activation. SVGs keep `Retention::Fixed` CPU pixels and fall
        // through to `Tx::copy_image`.
        if let Some((bytes, _)) = store.image_bytes(d)
            && let Some(mime) = safe_raster_mime(&bytes)
            && web::copy_image_bytes_as_png(&bytes, mime)
        {
            return;
        }
        if let Some(image) = copyable_image(store, d) {
            tx.copy_image(&image);
        }
    }
}

/// What Copy Image puts on the clipboard: the picture as PNG (macOS adds TIFF), and its file,
/// so Messages, Slack and Preview paste the image and Finder pastes the file.
#[inline]
pub fn clipboard<S: TimelineHost>(s: &S, d: &Dragged) -> Option<ClipboardContent> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        clipboard_in(s.media_store(), d)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        super::markdown::split_bridge::menu_clipboard(s.media_store(), d)
    }
}

#[inline(never)]
pub(super) fn clipboard_in(store: &super::MediaStore, d: &Dragged) -> Option<ClipboardContent> {
    let (bytes, _) = store.image_bytes(d)?;
    let image = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ClipboardImage::from_png(bytes.to_vec())?
    } else {
        to_clipboard_image(&bytes)?
    };
    let content = ClipboardContent::new("").with_image(image);
    Some(match store.image_file(d) {
        Some(path) => content.with_files([path]),
        None => content,
    })
}

/// Transcodes non-PNG images to clipboard PNG through Rune's `ImageCache` (PNG inputs bypass this
/// path directly in `clipboard`). Opaque and fully transparent pixels round-trip bit-exactly;
/// semi-transparent non-PNG pixels (`alpha` in `1..=254`, e.g. translucent WebP/AVIF/ICO/SVG)
/// round-trip through `Image::to_rgba()`'s linear-premultiplied mip 0 (`±1` for `alpha >= 128`)
/// until Rune exposes a general full-aspect straight-alpha raster decoder.
#[cfg(not(target_arch = "wasm32"))]
fn to_clipboard_image(bytes: &[u8]) -> Option<ClipboardImage> {
    let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
    let limits = rune::ImageLimits::new()
        .with_max_side(8192)
        .with_max_alloc(256 * 1024 * 1024)
        .with_first_frame_only(true)
        .with_mips(false);
    let decoded = cache.load_with_limits(bytes, limits);
    decoded.wait().ok()?;
    let (w, h, rgba) = decoded.to_rgba()?;
    ClipboardImage::from_rgba(w, h, &rgba)
}

#[cfg(target_arch = "wasm32")]
fn to_clipboard_image(_bytes: &[u8]) -> Option<ClipboardImage> {
    // Non-PNG raster transcode relies on CPU image codecs omitted from wasm32; PNG inputs pass
    // through directly in `clipboard`, and `copy_image` handles non-PNG rasters via the browser
    // Clipboard API or `Tx::copy_image` on the decoded `rune::Image`.
    None
}

#[cfg(target_arch = "wasm32")]
fn same_dragged(a: &Dragged, b: &Dragged) -> bool {
    match (a, b) {
        (Dragged::File(fa), Dragged::File(fb)) => match (&fa.media, &fb.media) {
            (Some(ma), Some(mb)) => ma == mb,
            (None, None) => std::sync::Arc::ptr_eq(&fa.bytes, &fb.bytes),
            _ => false,
        },
        (
            Dragged::Markdown { directory: da, src: sa },
            Dragged::Markdown { directory: db, src: sb },
        ) => da == db && sa == sb,
        _ => false,
    }
}

/// Returns an already-decoded `rune::Image` for `d` on `wasm32` so `Tx::copy_image` can
/// encode JPEG/WebP/GIF/AVIF/SVG copies to PNG off the UI thread without pure-Rust codecs.
#[cfg(target_arch = "wasm32")]
fn copyable_image(store: &super::MediaStore, d: &Dragged) -> Option<rune::Image> {
    if let Some(viewing) = &store.viewing
        && same_dragged(&viewing.dragged, d)
        && let super::viewer::Resolution::Ready(img) = &viewing.resolution
        && img.is_ready()
        && img.error().is_none()
    {
        return Some(img.clone());
    }
    let img = match d {
        Dragged::File(f) => store.image_sized(f, 1.0),
        Dragged::Markdown { directory, src } => store.markdown.image(directory.as_deref(), src),
    }?;
    (img.is_ready() && img.error().is_none()).then_some(img)
}

/// Safely reveals `path` in the file manager instead of executing it with the OS default handler.
/// Never invokes bare `explorer <path>` or `/usr/bin/open <path>`.
pub fn open_with_system(path: &Path) {
    let _ = reveal_with_system(path);
}

/// Shows `path` selected in the file manager through `browser_policy::reveal_in_file_manager`
/// (`SHOpenFolderAndSelectItems` on Windows, `/usr/bin/open -R --` on macOS, `xdg-open` parent
/// on Linux) after full local fixed-drive and no-reparse-point verification. Never touches UNC,
/// mapped drives, `subst`-to-UNC, symlinks/junctions, or autofs mounts.
pub fn reveal_with_system(path: &Path) -> bool {
    if rune::is_headless() {
        return false;
    }
    match harness_log::reveal(&path.to_string_lossy()) {
        Ok(_) => true,
        Err(e) => {
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("reveal {}: {e}\n", path.display())).ok();
            false
        }
    }
}

/// Sniffs `bytes` against an explicit allow-list of non-scriptable raster image MIME types so
/// the `wasm32` web build never opens attacker-controlled `image/svg+xml` or active HTML in a
/// same-origin `blob:` tab.
#[cfg(target_arch = "wasm32")]
fn safe_raster_mime(bytes: &[u8]) -> Option<&'static str> {
    match super::drag::sniff_image_ext(bytes)? {
        "png" => Some("image/png"),
        "jpg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::prelude::wasm_bindgen;

    #[wasm_bindgen(inline_js = "export function openImageBlob(bytes, mime) {\n  const url = URL.createObjectURL(new Blob([bytes], { type: mime }));\n  window.open(url, '_blank', 'noopener,noreferrer');\n  setTimeout(() => URL.revokeObjectURL(url), 60000);\n}\nexport function copyImageBytesAsPng(bytes, mime) {\n  const clip = typeof navigator !== 'undefined' && navigator.clipboard;\n  if (!clip || typeof clip.write !== 'function' || typeof ClipboardItem !== 'function') {\n    return false;\n  }\n  const src = new Blob([bytes], { type: mime });\n  const pngPromise = (async () => {\n    const toPng = async (source, w, h) => {\n      if (!(w > 0 && h > 0 && w <= 8192 && h <= 8192)) throw new Error('invalid image dimensions');\n      if (typeof OffscreenCanvas === 'function') {\n        const canvas = new OffscreenCanvas(w, h);\n        const ctx = canvas.getContext('2d');\n        if (!ctx) throw new Error('2d context unavailable');\n        ctx.drawImage(source, 0, 0);\n        return await canvas.convertToBlob({ type: 'image/png' });\n      }\n      const canvas = document.createElement('canvas');\n      canvas.width = w;\n      canvas.height = h;\n      const ctx = canvas.getContext('2d');\n      if (!ctx) throw new Error('2d context unavailable');\n      ctx.drawImage(source, 0, 0);\n      return await new Promise((resolve, reject) =>\n        canvas.toBlob((b) => (b ? resolve(b) : reject(new Error('toBlob failed'))), 'image/png')\n      );\n    };\n    if (typeof createImageBitmap === 'function') {\n      const bmp = await createImageBitmap(src);\n      try {\n        return await toPng(bmp, bmp.width, bmp.height);\n      } finally {\n        bmp.close();\n      }\n    }\n    const url = URL.createObjectURL(src);\n    try {\n      const img = new Image();\n      img.src = url;\n      await img.decode();\n      return await toPng(img, img.naturalWidth, img.naturalHeight);\n    } finally {\n      URL.revokeObjectURL(url);\n    }\n  })();\n  clip.write([new ClipboardItem({ 'image/png': pngPromise })]).catch(() => {});\n  return true;\n}\n")]
    extern "C" {
        #[wasm_bindgen(js_name = openImageBlob)]
        pub fn open_image_blob(bytes: &[u8], mime: &str);
        #[wasm_bindgen(js_name = copyImageBytesAsPng)]
        pub fn copy_image_bytes_as_png(bytes: &[u8], mime: &str) -> bool;
    }
}

