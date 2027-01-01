//! An image file open in the Files panel: Desktop's `ImageStage` (`@opencode/plugin` file
//! `artifact-view.tsx:281-506`), fitted with room to spare, zoomed with a click, a pinch or its
//! `PreviewControls`, and panned once zoomed (rune-kit's `Stage`). An SVG previews this way too
//! and switches to its source, as Markdown does.

use opencode_ui::palette::{Pal, kit};
use rune::{El, Image, ImageCache, SurfaceFit, Tx, el};
use rune_kit::{Stage, StageZoom};
use rune_theme_opencode::icons as ic;

use crate::{FilesHost, FilesPane, SessionFiles};

/// Maximum decoded CPU pixel bytes retained across hidden open image tabs in the active
/// session while the side panel is open. Small assets (icons/badges/thumbnails) switch back
/// instantly; multi-MiB 1080p/4K screenshots evict immediately when hidden and reload on reopen.
pub(crate) const BG_IMAGE_PIXEL_BUDGET: usize = 4 * 1024 * 1024;

/// Decode lifecycle of a picture file: while `next` decodes on a reload, `previous` stays visible
/// so replacing a picture never flashes blank; once landed, only the decoded image remains.
enum Decode {
    Decoding { next: Image, previous: Option<Image> },
    Landed(Image),
}

enum DecodeEvent {
    CarryPrevious(Option<Image>),
    CheckReady,
}

enum DecodeEffect {
    None,
    Landed,
}

impl Decode {
    fn new(image: Image) -> Self {
        if image.is_ready() {
            Self::Landed(image)
        } else {
            Self::Decoding { next: image, previous: None }
        }
    }

    fn shown(&self) -> &Image {
        match self {
            Self::Landed(image) => image,
            Self::Decoding { next, previous } => {
                if next.is_ready() {
                    next
                } else {
                    previous.as_ref().unwrap_or(next)
                }
            }
        }
    }

    fn lands(&self) -> bool {
        matches!(self, Self::Decoding { next, .. } if next.is_ready())
    }

    fn is_pending(&self) -> bool {
        matches!(self, Self::Decoding { next, .. } if !next.is_ready())
    }

    fn decoded_bytes(&self) -> usize {
        match self {
            Self::Landed(image) => image.decoded_bytes(),
            Self::Decoding { next, previous } => {
                let n = next.decoded_bytes();
                match previous {
                    Some(prev) if prev.id() != next.id() => n.saturating_add(prev.decoded_bytes()),
                    _ => n,
                }
            }
        }
    }

    fn into_images(self) -> (Image, Option<Image>) {
        match self {
            Self::Landed(image) => (image, None),
            Self::Decoding { next, previous } => (next, previous),
        }
    }

    fn step(&mut self, event: DecodeEvent) -> DecodeEffect {
        match event {
            DecodeEvent::CarryPrevious(prev) => {
                if let Self::Decoding { next, previous } = self
                    && !next.is_ready()
                {
                    if let Some(old) = std::mem::replace(previous, prev) {
                        opencode_code_view::drop_off_ui(old);
                    }
                } else if let Some(old) = prev {
                    opencode_code_view::drop_off_ui(old);
                }
                DecodeEffect::None
            }
            DecodeEvent::CheckReady => {
                let ready = match self {
                    Self::Decoding { next, .. } if next.is_ready() => Some(next.clone()),
                    _ => None,
                };
                if let Some(image) = ready {
                    if let Self::Decoding { previous: Some(old), .. } =
                        std::mem::replace(self, Self::Landed(image))
                    {
                        opencode_code_view::drop_off_ui(old);
                    }
                    DecodeEffect::Landed
                } else {
                    DecodeEffect::None
                }
            }
        }
    }
}

/// Lightweight metadata kept for an evicted background picture tab (0 decoded pixel bytes) so
/// its toolbar dimensions, file size, and zoom/pan survive until the user switches back.
pub struct EvictedImage {
    pub zoom: StageZoom,
    natural: Option<[f32; 2]>,
    bytes: u64,
    pub svg: bool,
}

impl EvictedImage {
    /// Placeholder for an SVG opened directly in source mode without eager 2x rasterization.
    pub(crate) fn svg_deferred(bytes: u64) -> Self {
        Self { zoom: StageZoom::default(), natural: None, bytes, svg: true }
    }

    /// Updates byte length and clears stale intrinsic dimensions while preserving zoom on reload.
    pub(crate) fn into_svg_deferred(self, bytes: u64) -> Self {
        Self { zoom: self.zoom, natural: None, bytes, svg: true }
    }

    /// Toolbar metadata formatted identically to [`FileImage::meta`].
    pub fn meta(&self) -> Vec<String> {
        format_meta(self.natural, self.bytes)
    }
}

fn format_meta(natural: Option<[f32; 2]>, bytes: u64) -> Vec<String> {
    let dimensions = natural
        .filter(|[w, h]| *w > 0.0 && *h > 0.0)
        .map(|[w, h]| format!("{} x {}", w.round(), h.round()));
    dimensions.into_iter().chain([opencode_i18n::bytes(bytes)]).collect()
}

/// A picture file's decoded image and its zoom.
pub struct FileImage {
    decode: Decode,
    pub zoom: StageZoom,
    svg: bool,
    /// The file's size in bytes.
    bytes: u64,
    /// Original PNG bytes, kept so copying a PNG does not decode and re-encode it.
    png: Option<std::sync::Arc<[u8]>>,
    /// Monotonic MRU sequence number used to evict hidden background images oldest-first.
    last_used: u64,
}

/// What Desktop shows as a picture, by extension (`util/src/artifact.ts`): a format the image
/// cache can't read shows as a binary file.
pub fn is_image(path: &str) -> bool {
    extension(path).is_some_and(|e| {
        matches!(
            e.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "ico" | "tif" | "tiff" | "heic"
        )
    })
}

pub fn is_svg(path: &str) -> bool {
    extension(path).is_some_and(|e| e == "svg")
}

fn extension(path: &str) -> Option<String> {
    let name = opencode_kit::path::basename(path);
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, e)| e.to_ascii_lowercase())
}

impl FileImage {
    pub fn new(cache: &ImageCache, bytes: Vec<u8>, svg: bool) -> FileImage {
        let bytes: std::sync::Arc<[u8]> = bytes.into();
        let len = bytes.len() as u64;
        let png = opencode_ui::clipboard_image::is_png(&bytes).then(|| std::sync::Arc::clone(&bytes));
        Self::from_handle(cache.load(bytes), len, svg, 0, png)
    }

    pub(crate) fn from_handle(
        image: Image,
        bytes: u64,
        svg: bool,
        last_used: u64,
        png: Option<std::sync::Arc<[u8]>>,
    ) -> FileImage {
        FileImage {
            bytes,
            decode: Decode::new(image),
            zoom: StageZoom::default(),
            svg,
            png,
            last_used,
        }
    }

    pub(crate) fn png_bytes(&self) -> Option<std::sync::Arc<[u8]>> {
        self.png.clone()
    }

    pub(crate) fn encoded_bytes(&self) -> usize {
        self.png.as_ref().map_or(0, |b| b.len())
    }

    /// Keeps `old`'s zoom and decoded pixels until the reloaded image finishes decoding,
    /// dropping any unkept pixel handle off the UI thread.
    pub fn carry_from(&mut self, old: FileImage) {
        let prev = old.shown_ready().cloned();
        let zoom = old.zoom;
        let dropped = old.decode.into_images();
        self.decode.step(DecodeEvent::CarryPrevious(prev));
        opencode_code_view::drop_off_ui(dropped);
        self.zoom = zoom;
    }

    /// Restores zoom/pan from a previously evicted snapshot of the same tab.
    pub(crate) fn restore_zoom(&mut self, evicted: EvictedImage) {
        self.zoom = evicted.zoom;
    }

    pub(crate) fn touch(&mut self, seq: u64) {
        self.last_used = seq;
    }

    pub(crate) fn last_used(&self) -> u64 {
        self.last_used
    }

    pub(crate) fn decoded_bytes(&self) -> usize {
        self.decode.decoded_bytes()
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.decode.is_pending()
    }

    pub(crate) fn has_error(&self) -> bool {
        self.shown().error().is_some()
    }

    /// Releases the decoded `rune::Image` handle(s) on the background drop worker while retaining
    /// zero-pixel metadata and zoom state so returning to the tab reloads cleanly.
    pub(crate) fn into_evicted(self) -> EvictedImage {
        let natural = self.natural();
        let evicted = EvictedImage { zoom: self.zoom, natural, bytes: self.bytes, svg: self.svg };
        opencode_code_view::drop_off_ui(self.decode.into_images());
        evicted
    }

    /// Drops decoded pixel buffer handle(s) off the UI thread when closing a file tab.
    pub(crate) fn drop_pixels_off_ui(self) {
        opencode_code_view::drop_off_ui(self.decode.into_images());
    }

    /// The decoded handle currently shown (the new one once ready, else the previous revision's).
    pub fn shown(&self) -> &Image {
        self.decode.shown()
    }

    fn shown_ready(&self) -> Option<&Image> {
        let img = self.shown();
        (img.is_ready() && img.error().is_none()).then_some(img)
    }

    /// Its own size in points: an SVG rasterizes at twice its own.
    fn natural(&self) -> Option<[f32; 2]> {
        let [w, h] = self.shown().size()?;
        Some(if self.svg { [w as f32 / 2.0, h as f32 / 2.0] } else { [w as f32, h as f32] })
    }

    /// What the toolbar says of it (`artifact-view.tsx` `meta`): its dimensions once decoded and
    /// its size, `1200 x 520 · 23 kB`.
    pub fn meta(&self) -> Vec<String> {
        format_meta(self.natural(), self.bytes)
    }

    /// Whether `landed` would report the picture decoded: polls write the files only then.
    pub fn lands(&self) -> bool {
        self.decode.lands()
    }

    /// True once, when the decode finishes.
    pub fn landed(&mut self) -> bool {
        matches!(self.decode.step(DecodeEvent::CheckReady), DecodeEffect::Landed)
    }

    /// Decoded and drawable; a file that failed shows as binary.
    pub fn shows(&self) -> bool {
        self.shown().error().is_none()
    }
}

/// Encoded image clipboard writes finished off the UI thread, drained by `poll_files`.
pub(crate) struct ClipboardWrites {
    tx: std::sync::mpsc::Sender<Option<rune::ClipboardContent>>,
    rx: std::sync::mpsc::Receiver<Option<rune::ClipboardContent>>,
}

impl Default for ClipboardWrites {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self { tx, rx }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn local_image_file(host: &dyn FilesHost, sid: &str, path: &str) -> Option<std::path::PathBuf> {
    if !host.can_reveal_outside() || crate::data::is_virtual(path) {
        return None;
    }
    if crate::data::is_outside(path) {
        return Some(path.into());
    }
    let dir = host.session_physical_directory(sid).filter(|d| !d.is_empty())?;
    Some(opencode_kit::path::join(&dir, path).into())
}

/// Copies the open picture as PNG plus its local file path, encoding off the UI thread so a
/// large screenshot does not stall the frame.
pub fn copy_to_clipboard(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    let Some(img) = host.files().sessions.get(sid).and_then(|ws| ws.images.get(path)) else {
        return;
    };
    if !img.shows() || !img.shown().is_ready() {
        return;
    }
    #[cfg(target_arch = "wasm32")]
    {
        tx.copy_image(img.shown());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let file = local_image_file(host, sid, path);
        if let Some(image) = img
            .png_bytes()
            .and_then(opencode_ui::clipboard_image::from_png)
        {
            tx.copy_rich(opencode_ui::clipboard_image::content(image, file));
            return;
        }
        let image = img.shown().clone();
        let sender = host.files().clipboard_writes.tx.clone();
        let waker = host.files().waker.clone();
        let fallback = image.clone();
        let spawned = opencode_kit::async_task::spawn_async("copy-image", async move {
            let content = opencode_ui::clipboard_image::from_decoded(&image)
                .map(|image| opencode_ui::clipboard_image::content(image, file));
            if sender.send(content).is_ok()
                && let Some(w) = waker
            {
                w();
            }
        });
        if let Err(e) = spawned {
            opencode_kernel::diag_eprintln!("copy image didn't start: {e}");
            tx.copy_image(&fallback);
        }
    }
}

/// Delivers finished background image copies to the clipboard on the UI thread.
pub(crate) fn poll_clipboard_writes(host: &dyn FilesHost, tx: &mut Tx) -> bool {
    let mut copied = false;
    while let Ok(content) = host.files_untracked().clipboard_writes.rx.try_recv() {
        if let Some(content) = content {
            tx.copy_rich(content);
            tx.instant();
            copied = true;
        }
    }
    copied
}

/// The open picture's zoom, for the stage's handlers: the active file tab's.
fn zoom_dyn(host: &mut dyn FilesHost) -> &mut StageZoom {
    let active = host.active_file_tab().and_then(|(sid, path)| Some((sid, path?)));
    let FilesPane { sessions, spare_zoom, .. } = host.files_mut();
    match active.and_then(|(sid, path)| sessions.get_mut(&sid)?.images.get_mut(&path)) {
        Some(img) => &mut img.zoom,
        None => spare_zoom,
    }
}

fn zoom<H: FilesHost>(s: &mut H) -> &mut StageZoom {
    zoom_dyn(s)
}

/// The stage for `img`, filling the panel under the toolbar.
pub fn stage<H: FilesHost + 'static>(s: &H, p: &Pal, img: &FileImage) -> El {
    let k = &kit(p);
    let natural = img.natural().unwrap_or([1.0, 1.0]);
    let size = s.files().stage_size.get();
    let picture = el().key("artifact-media").pixels_fit(img.shown().pixels(), SurfaceFit::Fill);
    let stage = Stage::new(zoom::<H>, natural, picture)
        .grows(img.svg)
        .icons(&ic::OUTLINE_MAGNIFIER_PLUS, &ic::OUTLINE_MAGNIFIER_MINUS, &ic::OUTLINE_EXPAND)
        .labels(
            opencode_i18n::t!("ui.preview.zoomIn"),
            opencode_i18n::t!("ui.preview.zoomOut"),
            opencode_i18n::t!("ui.preview.fit"),
            opencode_i18n::t!("ui.preview.controls"),
        )
        .build(&img.zoom, k, size);
    let sizer = s.files().stage_size.clone();
    stage.on_layout_tx(move |s: &mut H, [_, _, w, h], tx| {
        let prev = sizer.get();
        if (prev[0] - w).abs() > 0.5 || (prev[1] - h).abs() > 0.5 {
            sizer.set([w, h]);
            s.touch_files();
            tx.instant();
        } else {
            tx.live_only();
        }
    })
}

/// Quiet loading stage shown briefly while an evicted background image reloads on return.
pub fn evicted_stage(p: &Pal) -> El {
    el().key("artifact-stage")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(p.layer1)
        .center()
        .child(opencode_ui::widgets::loader().size(16.0).build(&kit(p)))
}

/// Whether the open file shows as a picture: a decoded image, or an SVG in preview.
pub fn showing<'a>(ws: &'a SessionFiles, path: &str) -> Option<&'a FileImage> {
    let img = ws.images.get(path).filter(|i| i.shows())?;
    if img.svg && !super::markdown::shows_rendered(ws, path) {
        return None;
    }
    Some(img)
}

/// Evicted picture metadata for `path` when it should render as a picture (not an SVG in source).
pub fn evicted<'a>(ws: &'a SessionFiles, path: &str) -> Option<&'a EvictedImage> {
    let ev = ws.evicted_images.get(path)?;
    if ev.svg && !super::markdown::shows_rendered(ws, path) {
        return None;
    }
    Some(ev)
}

impl SessionFiles {
    /// Installs `img` for `path`, preserving zoom (and prior pixels while reloading) and always
    /// keeping `images` and `evicted_images` strictly mutually exclusive.
    pub(crate) fn install_image(&mut self, path: String, mut img: FileImage) {
        let prev_evicted = self.evicted_images.remove(&path);
        if let Some(old) = self.images.remove(&path) {
            img.carry_from(old);
        } else if let Some(ev) = prev_evicted {
            img.restore_zoom(ev);
        }
        self.images.insert(path, img);
    }

    /// Replaces any live or evicted image for a source-mode SVG reload, keeping zoom, updating
    /// `bytes`, and resetting `natural` so stale dimensions never linger.
    pub(crate) fn defer_svg_image(&mut self, path: String, bytes: u64) {
        let prev_evicted = self.evicted_images.remove(&path);
        let next = if let Some(old) = self.images.remove(&path) {
            old.into_evicted().into_svg_deferred(bytes)
        } else if let Some(ev) = prev_evicted {
            ev.into_svg_deferred(bytes)
        } else {
            EvictedImage::svg_deferred(bytes)
        };
        self.evicted_images.insert(path, next);
    }

    /// Drops any live (off-UI) or evicted image record for `path`.
    pub(crate) fn remove_image(&mut self, path: &str) {
        if let Some(old) = self.images.remove(path) {
            old.drop_pixels_off_ui();
        }
        self.evicted_images.remove(path);
    }

    /// Evicts decoded pixel buffers for `path` off the UI thread, keeping zero-pixel metadata.
    pub(crate) fn evict_image(&mut self, path: &str) -> bool {
        if self.images.get(path).is_none_or(FileImage::has_error) {
            return false;
        }
        if let Some(old) = self.images.remove(path) {
            self.evicted_images.insert(path.to_owned(), old.into_evicted());
            return true;
        }
        false
    }

    /// Whether this session holds any non-error decoded image not protected by `is_pinned`.
    pub(crate) fn has_evictable_image(&self, is_pinned: impl Fn(&str) -> bool) -> bool {
        self.images.iter().any(|(path, img)| !img.has_error() && !is_pinned(path))
    }

    /// Evicts all non-error decoded images not protected by `is_pinned` off the UI thread.
    pub(crate) fn evict_hidden_images(&mut self, is_pinned: impl Fn(&str) -> bool) -> bool {
        let victims: Vec<String> = self
            .images
            .iter()
            .filter(|(path, img)| !img.has_error() && !is_pinned(path))
            .map(|(path, _)| path.clone())
            .collect();
        let mut evicted = false;
        for path in victims {
            evicted |= self.evict_image(&path);
        }
        if evicted {
            crate::shrink_if_empty(&mut self.images);
        }
        evicted
    }
}

impl FilesPane {
    pub(crate) fn next_image_seq(&mut self) -> u64 {
        self.image_seq = self.image_seq.wrapping_add(1);
        self.image_seq
    }

    pub(crate) fn current_image_seq(&self) -> u64 {
        self.image_seq
    }

    /// Lazily constructs and returns a shared `Arc<rune::ImageCache>` safe to pass to `file-read`
    /// workers so `Vec<u8> -> Arc<[u8]>` conversion and BLAKE3 hashing stay off the UI thread.
    pub(crate) fn image_cache(&mut self) -> std::sync::Arc<ImageCache> {
        let waker = self.waker.clone().unwrap_or_else(|| std::sync::Arc::new(|| {}));
        self.images
            .get_or_insert_with(|| std::sync::Arc::new(ImageCache::new(waker)))
            .clone()
    }

    /// Drops the weak-entry `ImageCache` map only when no session holds decoded handles AND no
    /// in-flight `file-read` worker still shares it (preserving concurrent decode dedup).
    pub(crate) fn maybe_drop_image_cache(&mut self) {
        if self.images.as_ref().is_some_and(|c| std::sync::Arc::strong_count(c) == 1)
            && self.sessions.values().all(|ws| ws.images.is_empty())
        {
            self.images = None;
        }
    }

    /// Records a mounted evicted image during render (without dirtying the tracked slot) and wakes
    /// `poll_files` to reload it (and pin it for non-tab plugin `ui.codeView` mounts).
    pub(crate) fn request_mounted_image(&self, sid: &str, path: &str) {
        if self.reads.running(sid, path) {
            return;
        }
        let mut q = self.pending_mounted_images.borrow_mut();
        if q.len() >= 8 || q.iter().any(|(s, p)| s == sid && p == path) {
            return;
        }
        q.push((sid.to_owned(), path.to_owned()));
        drop(q);
        if let Some(w) = &self.waker {
            w();
        }
    }

    pub(crate) fn pin_mounted_image(&mut self, sid: &str, path: &str) {
        if self.mounted_image_pins.iter().any(|(s, p)| s == sid && p == path) {
            return;
        }
        if self.mounted_image_pins.len() >= 4 {
            self.mounted_image_pins.pop_front();
        }
        self.mounted_image_pins.push_back((sid.to_owned(), path.to_owned()));
    }
}
