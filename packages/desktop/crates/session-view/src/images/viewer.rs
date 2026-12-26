#[path = "viewer_inner.rs"]
mod inner;
mod ops;

use std::collections::HashMap;
use std::sync::Arc;

use rune::{Cx, El, Image, Spring, SpringPair, Transition, Tx, el};

use opencode_kit::model::Attachment;

use super::Dragged;
use crate::TimelineHost;
use crate::palette::Pal;

// The viewer: Desktop's image preview (`@opencode/ui` `image-preview.tsx`). A click on any
// timeline image (an attachment, a tool's picture, a reply's markdown image) grows it out of its
// place into the image, fitted to the window over a scrim with the zoom bar under it
// (rune-kit's `Preview`: zoom, pan, keys); Escape, the close button or a click on the backdrop
// shrinks it back into its thumbnail.

/// Explicit promotion state from the already-ready thumbnail to the on-demand full-res image.
pub(crate) enum Resolution {
    /// Encoded bytes were evicted while off-screen/parked; awaiting background refetch completion.
    Fetching {
        fallback: Image,
    },
    Decoding {
        full: Image,
        fallback: Image,
    },
    Ready(Image),
}

enum ResolutionEvent {
    Refetched(super::FullLoad),
    DecodeSettled,
}

impl Resolution {
    pub(crate) fn new(full: Image, fallback: Image) -> Self {
        // Start the GPU upload as soon as decoding finishes, before swapping out the thumbnail.
        full.warm();
        if full.is_ready() {
            if full.error().is_none() {
                Self::Ready(full)
            } else {
                Self::Ready(fallback)
            }
        } else {
            Self::Decoding { full, fallback }
        }
    }

    pub(crate) fn from_load(load: super::FullLoad, fallback: Image) -> Self {
        match load {
            super::FullLoad::Image(full) => Self::new(full, fallback),
            super::FullLoad::Fetching => Self::Fetching { fallback },
            super::FullLoad::Unavailable => Self::Ready(fallback),
        }
    }

    /// Steps the promotion state machine. Returns `true` when the displayed image changed.
    fn step(&mut self, event: ResolutionEvent) -> bool {
        match (self, event) {
            (slot @ Self::Fetching { .. }, ResolutionEvent::Refetched(load)) => {
                let Self::Fetching { fallback } = slot else {
                    return false;
                };
                let is_image = matches!(load, super::FullLoad::Image(_));
                let next = Self::from_load(load, fallback.clone());
                let promoted = is_image && matches!(next, Self::Ready(_));
                *slot = next;
                promoted
            }
            (slot @ Self::Decoding { .. }, ResolutionEvent::DecodeSettled) => {
                let Self::Decoding { full, fallback } = slot else {
                    return false;
                };
                if !full.is_ready() {
                    return false;
                }
                let next = if full.error().is_none() {
                    full.clone()
                } else {
                    fallback.clone()
                };
                *slot = Self::Ready(next);
                true
            }
            _ => false,
        }
    }

    fn shown(&self) -> &Image {
        match self {
            Self::Fetching { fallback } | Self::Decoding { fallback, .. } => fallback,
            Self::Ready(img) => img,
        }
    }
}

pub struct Viewing {
    /// The thumbnail's `El::matched` id.
    pub(crate) id: String,
    pub(crate) name: String,
    /// Full-resolution image promotion state (shows thumbnail until full decode lands).
    pub(crate) resolution: Resolution,
    /// Natural pixel dimensions from the header so fit/zoom math is exact before full decode lands.
    pub(crate) natural: Option<[u32; 2]>,
    /// What the open image's right-click menu acts on.
    pub(crate) dragged: Dragged,
    /// The gallery or agent reply images it was opened from, which ← and → step through.
    pub(crate) strip: Option<GalleryStrip>,
    in_dialog: bool,
}

impl Viewing {
    /// Whether the thumbnail opened this preview inside a dialog.
    pub fn in_dialog(&self) -> bool {
        self.in_dialog
    }

    /// The viewed image's shared-element id.
    pub fn id(&self) -> &str {
        &self.id
    }

    fn for_attachment(
        store: &super::MediaStore,
        id: String,
        file: Attachment,
        fallback: Image,
        strip: Option<GalleryStrip>,
    ) -> Self {
        let load = store.full_load(&file);
        let natural = store.natural_size(&file);
        Self {
            id,
            name: file.name.clone(),
            resolution: Resolution::from_load(load, fallback),
            natural,
            dragged: Dragged::File(file),
            strip,
            in_dialog: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn for_markdown(
        md: &super::markdown::MdStore,
        id: String,
        name: String,
        directory: Option<String>,
        src: String,
        fallback: Image,
        fallback_nat: Option<[u32; 2]>,
        strip: Option<GalleryStrip>,
    ) -> Self {
        let load = md.full_load(directory.as_deref(), &src);
        let natural = md.natural_size(directory.as_deref(), &src).or(fallback_nat);
        Self {
            id,
            name,
            resolution: Resolution::from_load(load, fallback),
            natural,
            dragged: Dragged::Markdown { directory, src },
            strip,
            in_dialog: false,
        }
    }
}

/// A gallery's files, keyed as [`super::gallery`] keys them, and which of them is open.
#[derive(Clone)]
pub struct Strip {
    pub(crate) key: String,
    pub(crate) files: Arc<[Attachment]>,
    pub(crate) at: usize,
    in_dialog: bool,
}

impl Strip {
    pub fn new(key: impl Into<String>, files: Arc<[Attachment]>, at: usize) -> Strip {
        Strip {
            key: key.into(),
            files,
            at,
            in_dialog: false,
        }
    }

    /// Present the viewer above the thumbnail's enclosing dialog.
    pub fn in_dialog(mut self, in_dialog: bool) -> Self {
        self.in_dialog = in_dialog;
        self
    }

    /// The open image's shared-element id.
    fn id(&self) -> String {
        super::gallery_id(&self.key, self.at)
    }
}

/// One picture in a lightbox strip: either an attachment (tool result or prompt) or a reply's
/// markdown image (`opencode#68452`).
#[derive(Clone)]
pub(crate) enum GalleryItem {
    Attachment {
        id: String,
        file: Attachment,
    },
    Markdown {
        id: String,
        name: String,
        directory: Option<String>,
        src: String,
    },
}

impl GalleryItem {
    fn id(&self) -> &str {
        match self {
            Self::Attachment { id, .. } | Self::Markdown { id, .. } => id,
        }
    }
}

/// Ordered pictures stepped through by ← and → while the viewer is open, stopping at either end.
#[derive(Clone)]
pub(crate) struct GalleryStrip {
    pub(crate) items: Arc<[GalleryItem]>,
    pub(crate) at: usize,
}

impl GalleryStrip {
    pub(crate) fn from_strip(strip: &Strip) -> Self {
        let items: Arc<[GalleryItem]> = strip
            .files
            .iter()
            .enumerate()
            .map(|(i, file)| GalleryItem::Attachment {
                id: super::gallery_id(&strip.key, i),
                file: file.clone(),
            })
            .collect();
        Self {
            items,
            at: strip.at,
        }
    }
}

/// The key of the empty box that holds the viewed image's place: one shows at a time.
pub const HELD: &str = "image-viewer-held";

/// Critically damped 0.20 s spring (`bounce = 0.0`, the Timeline knob's default) for flying an
/// image out of its thumbnail into the viewer and back.
#[inline]
pub fn flight<S: TimelineHost>(s: &S) -> Spring {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::flight(s.knobs()) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { Spring::new(s.knobs().get(&crate::knobs::IMAGE_FLIGHT), 0.0) }
}

/// Opens the viewer on `v`, fitted, with focus on its close button (`image-preview.tsx:710-714`).
#[inline]
pub(crate) fn open<S: TimelineHost>(s: &mut S, v: Viewing, tx: &mut Tx) { ops::open(s, v, tx); }

/// A thumbnail that opens the viewer; while the viewer shows it, an empty box of its size (keyed
/// apart, so the thumbnail leaves the tree) holds its place, and the image flies out of it and
/// back into it. Dragged past a few points, it goes out as its image's file instead.
///
/// `strip`: the gallery it belongs to, which the viewer steps through with ← and → (a lone
/// image is a strip of one).
#[inline]
pub fn opens<S: TimelineHost>(
    s: &S,
    thumb: El,
    held: El,
    strip: Strip,
    image: Image,
    message: Option<&str>,
) -> El {
    opens_inner(s, OpensArgs { thumb, held, strip, image, message })
}

/// Opens the viewer on the `index`th of `files`, the gallery keyed `key`, as pressing its
/// thumbnail does (the storybook's images stories). False while its image isn't loaded.
#[inline]
pub fn view_image<S: TimelineHost>(s: &mut S, key: &str, files: &[Attachment], index: usize, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::view_image(s, key, files, index, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::view_image(s, key, files, index, tx) }
}

/// Collects all previewable images (markdown images and tool-result galleries) in the agent reply
/// that owns `target_id`, in timeline display order (`showImagePreview` / `replyItems`,
/// `packages/session-ui/src/components/image-preview.tsx`, `opencode#68452`).
/// Returns `None` when `target_id` is not part of an assistant reply (such as a user prompt's
/// attachments) or when the reply has fewer than 2 images.
#[inline]
pub(crate) fn reply_strip<S: TimelineHost>(s: &S, target_id: &str) -> Option<GalleryStrip> {
    ops::reply_strip(s, target_id)
}

fn find_item_from(items: &[GalleryItem], from: usize, target_id: &str) -> Option<usize> {
    items[from..]
        .iter()
        .position(|it| it.id() == target_id)
        .map(|i| from + i)
}

fn push_media_images(
    md: &super::markdown::MdStore,
    directory: Option<&str>,
    lookup: bool,
    gkey: &str,
    paths: &[String],
    folders: &HashMap<String, String>,
    out: &mut Vec<GalleryItem>,
) {
    for path in paths {
        if crate::media::parse::inline_media_tag(path) != Some(crate::media::parse::MediaTag::Image)
        {
            continue;
        }
        let hint = folders.get(path).map(String::as_str);
        if let crate::media::gallery::MediaImageState::Ready { resolved_src, .. } =
            crate::media::gallery::resolve_media_image(md, directory, path, hint, lookup)
        {
            out.push(GalleryItem::Markdown {
                id: crate::media::gallery::tile_id(gkey, path),
                name: opencode_kit::path::basename(path).to_owned(),
                directory: directory.map(str::to_owned),
                src: resolved_src,
            });
        }
    }
}

fn push_attachments<'a>(
    key: &str,
    files: impl IntoIterator<Item = &'a Attachment>,
    idx: &mut usize,
    target_id: &str,
    found: &mut Option<usize>,
    out: &mut Vec<GalleryItem>,
) {
    for f in files
        .into_iter()
        .filter(|f| super::shows(std::slice::from_ref(f)))
    {
        let id = super::gallery_id(key, *idx);
        if found.is_none() && id == target_id {
            *found = Some(out.len());
        }
        out.push(GalleryItem::Attachment {
            id,
            file: f.clone(),
        });
        *idx += 1;
    }
}

fn find_tool_files<'a>(
    messages: &'a [opencode_kit::model::Message],
    tool_id: &str,
) -> Option<&'a [Attachment]> {
    messages.iter().find_map(|m| {
        let step = match m {
            opencode_kit::model::Message::Assistant(a) => Some(a),
            opencode_kit::model::Message::Note { step, .. } => Some(&**step),
            _ => None,
        };
        step?.parts.iter().find_map(|part| match part {
            opencode_kit::model::Part::Tool(t) if &*t.id == tool_id => Some(t.files()),
            _ => None,
        })
    })
}

fn markdown_images(scope: &str, directory: Option<&str>, body: &str, out: &mut Vec<GalleryItem>) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut active: Vec<(String, String)> = Vec::new();
    for event in crate::media::parse::markdown_parser(body) {
        match event {
            rune_markdown::Event::Start(rune_markdown::Tag::Image { dest_url, .. }) => {
                active.push((dest_url.into_owned(), String::new()));
            }
            rune_markdown::Event::Text(t) | rune_markdown::Event::Code(t) => {
                if let Some((_, alt)) = active.last_mut() {
                    alt.push_str(&t);
                }
            }
            rune_markdown::Event::SoftBreak | rune_markdown::Event::HardBreak => {
                if let Some((_, alt)) = active.last_mut() {
                    alt.push(' ');
                }
            }
            rune_markdown::Event::End(rune_markdown::TagEnd::Image) => {
                if let Some((src, alt)) = active.pop() {
                    let place = format!("{scope}:{src}:{alt}");
                    let nth = {
                        let n = seen.entry(place.clone()).or_insert(0);
                        *n += 1;
                        *n - 1
                    };
                    let id = format!("md-image:{place}:{nth}");
                    let name = if alt.is_empty() {
                        opencode_i18n::t!("ui.imagePreview.alt").to_owned()
                    } else {
                        alt
                    };
                    out.push(GalleryItem::Markdown {
                        id,
                        name,
                        directory: directory.map(str::to_owned),
                        src,
                    });
                }
            }
            _ => {}
        }
    }
}

/// Where the viewer shows an image of `size` pixels in a `w`×`h` window at fit: a pixel a point,
/// shrunk to fit inside 56 points top and bottom and 3% of the width (20 to 48 points) at the
/// sides, centred.
pub fn shown(size: Option<[u32; 2]>, w: f32, h: f32) -> [f32; 4] {
    let side = (w * 0.03).clamp(8.0, 36.0) + 12.0;
    let (bw, bh) = ((w - 2.0 * side).max(1.0), (h - 2.0 * 56.0).max(1.0));
    let [iw, ih] = size.map_or([bw, bh], |[a, b]| [a.max(1) as f32, b.max(1) as f32]);
    let k = (bw / iw).min(bh / ih).min(1.0);
    let (sw, sh) = (iw * k, ih * k);
    [(w - sw) / 2.0, (h - sh) / 2.0, sw, sh]
}

fn natural_of(v: &Viewing) -> Option<[u32; 2]> {
    match &v.resolution {
        Resolution::Fetching { fallback } | Resolution::Decoding { fallback, .. } => {
            v.natural.or_else(|| fallback.size())
        }
        Resolution::Ready(img) => img.size().or(v.natural),
    }
}

/// Rebuilds changed clip controls and steps the open image's zoom glide.
#[inline]
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::poll(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::poll(s, now, tx) }
}

#[derive(Default)]
pub(crate) enum HeaderFade {
    #[default]
    Overlay,
    ImageLanding,
}

enum FadeEvent {
    ReturnThroughHeader,
    FlightEnded,
}

impl HeaderFade {
    fn step(&mut self, event: FadeEvent) {
        *self = match event {
            FadeEvent::ReturnThroughHeader => Self::ImageLanding,
            FadeEvent::FlightEnded => Self::Overlay,
        };
    }
}

enum Landing {
    Unclipped,
    Clipped,
    HeaderFade,
}

struct OpensArgs<'a> {
    thumb: El,
    held: El,
    strip: Strip,
    image: Image,
    message: Option<&'a str>,
}

struct PreviewArgs<'a> {
    name: String,
    natural: [f32; 2],
    image: El,
    fade: SpringPair,
    labels: [&'static str; 4],
    zoom: &'a rune_kit::ImageZoom,
    window: [f32; 2],
    reduced_motion: bool,
    landing: Landing,
}

mod view_ops {
    use rune::{El, Image, Spring, Transition, Tx};
    use rune_kit::Preview;

    use super::super::{Dragged, draggable, menu};
    use super::{PreviewArgs, Strip, ops};
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    use super::{build_attachment_viewing, open, reply_strip};
    use crate::TimelineHost;
    use crate::palette::Pal;

    pub(super) trait ThumbOps: 'static {
        fn is_viewing(&self, id: &str) -> bool;
        fn flight(&self) -> Spring;
        fn wrap_thumb(&self, thumb: El, dragged: Dragged, message: Option<&str>) -> El;
        fn wire_open(&self, thumb: El, id: String, strip: Strip, image: Image) -> El;
    }

    const _: Option<&dyn ThumbOps> = None;

    impl<S: TimelineHost> ThumbOps for S {
        fn is_viewing(&self, id: &str) -> bool { <S as TimelineHost>::media_store(self).viewing.as_ref().is_some_and(|v| v.id == id) }
        fn flight(&self) -> Spring { super::flight(self) }
        fn wrap_thumb(&self, thumb: El, dragged: Dragged, message: Option<&str>) -> El { menu::on_image::<S>(draggable::<S>(thumb, dragged.clone()), dragged, message) }
        fn wire_open(&self, thumb: El, id: String, strip: Strip, image: Image) -> El {
            let retain = strip.files.get(strip.at).and_then(|f| <S as TimelineHost>::media_store(self).retain_pin(f));
            thumb.on_press(move |s: &mut S, tx: &mut Tx| {
                let _keep = &retain;
                #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
                { let r = reply_strip(s, &id); let v = build_attachment_viewing(<S as TimelineHost>::media_store(s), &id, &strip, &image, r); open(s, v, tx); }
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                super::split_bridge::open_attachment(s, &id, &strip, &image, tx);
            })
        }
    }

    pub(super) trait ViewerViewOps: 'static {
        fn wrap_menu(&self, e: El, dragged: Dragged) -> El;
        fn build_preview(&self, p: &Pal, a: PreviewArgs<'_>) -> El;
    }

    const _: Option<&dyn ViewerViewOps> = None;

    impl<S: TimelineHost> ViewerViewOps for S {
        fn wrap_menu(&self, e: El, dragged: Dragged) -> El {
            menu::on_image::<S>(e, dragged, None)
        }
        fn build_preview(&self, p: &Pal, a: PreviewArgs<'_>) -> El {
            let [zoom_out, fit, zoom_in, close] = a.labels;
            let landing = a.landing;
            Preview::new(|s: &mut S| &mut s.media_store_mut().zoom, a.natural, a.image)
                .label(a.name)
                .icons(&rune_theme_opencode::icons::MINUS, &rune_theme_opencode::icons::PLUS)
                .labels(zoom_out, fit, zoom_in, close)
                .format_level(|n| opencode_i18n::percent(f64::from(n) / 100.0))
                .controls_transition(Transition::opacity().springs(a.fade))
                // A zoomed image keeps the arrow: official's grab and grabbing there
                // (`packages/ui/src/components/image-preview.css:134,139`) are reset to the default
                // cursor (`packages/desktop/src/renderer/styles.css:7-8`). Dragging still pans.
                .pan_cursors(false)
                .on_close(move |s: &mut S, tx: &mut Tx| ops::close(s, tx, &landing))
                // Arrows step the gallery; every other key goes on to the preview's own zoom keys.
                .on_key(|s: &mut S, ev, tx| ops::arrow(s, ev, tx))
                .build(a.zoom, &crate::palette::kit(p), a.window, a.reduced_motion)
        }
    }
}

#[inline(never)]
fn build_attachment_viewing(
    store: &super::MediaStore,
    id: &str,
    strip: &Strip,
    image: &Image,
    reply: Option<GalleryStrip>,
) -> Viewing {
    let gallery = reply.unwrap_or_else(|| GalleryStrip::from_strip(strip));
    let mut viewing = Viewing::for_attachment(
        store,
        id.to_owned(),
        strip.files[strip.at].clone(),
        image.clone(),
        Some(gallery),
    );
    viewing.in_dialog = strip.in_dialog;
    viewing
}

#[inline(never)]
fn opens_inner(tops: &dyn view_ops::ThumbOps, a: OpensArgs<'_>) -> El {
    let OpensArgs { thumb, held, strip, image, message } = a;
    let id = strip.id();
    if tops.is_viewing(&id) {
        return held.key(HELD);
    }
    let dragged = Dragged::File(strip.files[strip.at].clone());
    let thumb = tops
        .wrap_thumb(thumb, dragged, message)
        .matched(id.clone())
        .token_motion(tops.flight())
        .role("button")
        .focusable(true)
        .cursor(rune::Cursor::ZoomIn);
    tops.wire_open(thumb, id, strip, image)
}

#[inline(never)]
fn viewer_inner(
    s: &dyn ops::ViewerOps,
    vops: &dyn view_ops::ViewerViewOps,
    p: &Pal,
    layout_size: &dyn Fn(&str) -> Option<[f32; 2]>,
    window_layout: &dyn Fn(&str) -> Option<[f32; 4]>,
    reduced_motion: bool,
) -> Vec<El> {
    let store = s.media_store();
    let Some(v) = &store.viewing else {
        return Vec::new();
    };
    // The preview fills the overlay layer it's drawn in, so it fits the image to its own box. The
    // shell's `window` row is shorter under a plugin's bottom bar, and a story's stage has none
    // (the image then fitted a made-up 1280 × 820 and ran off the stage). Before the preview
    // has a box of its own, the `zoomed` layer it sits in stands in.
    let window = layout_size(rune_kit::image_zoom::KEY)
        .or_else(|| layout_size("zoomed"))
        .or_else(|| layout_size("window"))
        .unwrap_or([1280.0, 820.0]);
    let fade = SpringPair::new(Spring::new(0.15, 0.0), Spring::new(0.12, 0.0));
    let (scrim, picture, natural) = inner::viewer_scrim_and_picture(p, v, store, ops::flight(s.knobs()), fade);
    let image = vops
        .wrap_menu(el(), v.dragged.clone())
        .key("image-viewer")
        .role("img")
        .label(v.name.clone())
        .transition(Transition::none())
        .child(picture);
    let landing = ops::landing(s, &v.id, window_layout);
    let labels = [
        opencode_i18n::t!("ui.imagePreview.zoomOut"),
        opencode_i18n::t!("ui.imagePreview.zoomToFit"),
        opencode_i18n::t!("ui.imagePreview.zoomIn"),
        opencode_i18n::t!("ui.common.close"),
    ];
    let preview = vops.build_preview(
        p,
        PreviewArgs { name: v.name.clone(), natural, image, fade, labels, zoom: &store.zoom, window, reduced_motion, landing },
    );
    vec![scrim, preview]
}

/// The open viewer, over the whole window: a scrim, and the preview.
#[inline]
pub fn viewer<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    if s.media_store().viewing.is_none() {
        return Vec::new();
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { viewer_inner(s, s, p, &|k| cx.layout_size(k), &|k| cx.window_layout(k), cx.is_reduced_motion()) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::viewer(s, p, cx) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub fn open_markdown_image<S: TimelineHost>(
    s: &mut S,
    id: &str,
    name: &str,
    dir: Option<&str>,
    src: &str,
    fallback: Image,
    fallback_nat: Option<[u32; 2]>,
    tx: &mut Tx,
) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    ops::open_markdown_image(s, id, name, dir, src, fallback, fallback_nat, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split_bridge::open_markdown(s, split_bridge::MdOpen(id, name, dir, src, fallback, fallback_nat), tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::{finish_pending_open, install_split_hooks};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::any::Any;
    use std::cell::Cell;
    use opencode_kit::model::Attachment;
    use rune::{Cx, El, Image, Tx};
    use super::{GalleryStrip, Strip, Viewing, build_attachment_viewing, open, ops, reply_strip, viewer_inner};
    use crate::TimelineHost;
    use crate::diagram::{LightboxLoadState, lightbox_state, request_lightbox_load, subscribe_lightbox_ready, unloaded_lightbox_overlay};
    use crate::palette::Pal;

    pub(super) struct MdOpen<'a>(pub(super) &'a str, pub(super) &'a str, pub(super) Option<&'a str>, pub(super) &'a str, pub(super) Image, pub(super) Option<[u32; 2]>);

    #[derive(Clone, Copy)]
    struct SplitHooks {
        #[allow(clippy::type_complexity)]
        render: fn(&dyn Any, &Pal, &dyn Fn(&str) -> Option<[f32; 2]>, &dyn Fn(&str) -> Option<[f32; 4]>, bool) -> Vec<El>,
        poll: fn(&mut dyn Any, f64, &mut Tx) -> bool,
        open_attachment: fn(&mut dyn Any, &str, &Strip, &Image, &mut Tx),
        open_markdown: fn(&mut dyn Any, MdOpen<'_>, &mut Tx),
        view_image: fn(&mut dyn Any, &str, &[Attachment], usize, &mut Tx) -> bool,
    }

    thread_local! {
        static HOOKS: Cell<Option<SplitHooks>> = const { Cell::new(None) };
        static PENDING_STRIP: Cell<bool> = const { Cell::new(false) };
    }

    fn render_impl<S: TimelineHost>(h: &dyn Any, p: &Pal, ls: &dyn Fn(&str) -> Option<[f32; 2]>, wl: &dyn Fn(&str) -> Option<[f32; 4]>, r: bool) -> Vec<El> { h.downcast_ref::<S>().map_or_else(Vec::new, |s| viewer_inner(s, s, p, ls, wl, r)) }
    fn poll_impl<S: TimelineHost>(h: &mut dyn Any, now: f64, tx: &mut Tx) -> bool { h.downcast_mut::<S>().is_some_and(|s| ops::poll(s, now, tx)) }
    fn open_att_impl<S: TimelineHost>(h: &mut dyn Any, id: &str, strip: &Strip, img: &Image, tx: &mut Tx) {
        let Some(s) = h.downcast_mut::<S>() else { return };
        let r = reply_strip(s, id);
        let v = build_attachment_viewing(s.media_store(), id, strip, img, r);
        open(s, v, tx);
    }
    fn open_md_impl<S: TimelineHost>(h: &mut dyn Any, a: MdOpen<'_>, tx: &mut Tx) { if let Some(s) = h.downcast_mut::<S>() { ops::open_markdown_image(s, a.0, a.1, a.2, a.3, a.4, a.5, tx); } }
    fn view_img_impl<S: TimelineHost>(h: &mut dyn Any, key: &str, files: &[Attachment], i: usize, tx: &mut Tx) -> bool { h.downcast_mut::<S>().is_some_and(|s| ops::view_image(s, key, files, i, tx)) }

    pub fn install_split_hooks<S: TimelineHost>() {
        HOOKS.set(Some(SplitHooks {
            render: render_impl::<S>, poll: poll_impl::<S>, open_attachment: open_att_impl::<S>,
            open_markdown: open_md_impl::<S>, view_image: view_img_impl::<S>,
        }));
    }

    pub fn finish_pending_open<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
        if !PENDING_STRIP.replace(false) { return; }
        let Some(id) = s.media_store().viewing.as_ref().map(|v| v.id.clone()) else { return };
        let reply = reply_strip(s, &id);
        let store = s.media_store_mut();
        store.zoom.reset();
        if let Some(v) = store.viewing.as_mut() && v.id == id && let Some(strip) = reply { v.strip = Some(strip); }
        tx.focus(rune_kit::image_zoom::CLOSE_KEY, false);
    }

    fn open_unloaded<S: TimelineHost>(s: &mut S, v: Viewing, tx: &mut Tx) {
        PENDING_STRIP.set(true);
        let animate = !s.reduced_motion();
        s.media_store_mut().viewing = Some(v);
        if animate { tx.animated(); }
        request_lightbox_load();
    }

    fn close_unloaded<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
        PENDING_STRIP.set(false);
        if s.media_store().viewing.is_some() { s.media_store_mut().viewing = None; tx.instant(); }
    }

    pub(super) fn viewer<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
        subscribe_lightbox_ready();
        if let Some(h) = HOOKS.get() { return (h.render)(s, p, &|k| cx.layout_size(k), &|k| cx.window_layout(k), cx.is_reduced_motion()); }
        if lightbox_state() == LightboxLoadState::Idle { request_lightbox_load(); }
        unloaded_lightbox_overlay(p, "image-viewer-split", "image viewer", close_unloaded::<S>)
    }

    pub(super) fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
        if let Some(h) = HOOKS.get() { return (h.poll)(s, now, tx); }
        let (clips, viewing) = {
            let (active, animate, store) = (s.active_session_id(), s.smooth_timeline() && !s.reduced_motion(), s.media_store());
            (store.videos.poll(active, animate, tx) | store.audio.poll(active, tx), store.viewing.is_some())
        };
        if clips { let _store = s.media_store_mut(); }
        if viewing && lightbox_state() == LightboxLoadState::Idle { request_lightbox_load(); }
        clips
    }

    pub(super) fn open_attachment<S: TimelineHost>(s: &mut S, id: &str, strip: &Strip, image: &Image, tx: &mut Tx) {
        if let Some(h) = HOOKS.get() { (h.open_attachment)(s, id, strip, image, tx); return; }
        let Some(file) = strip.files.get(strip.at).cloned() else { return };
        let v = Viewing::for_attachment(s.media_store(), id.to_owned(), file, image.clone(), Some(GalleryStrip::from_strip(strip)));
        open_unloaded(s, v, tx);
    }

    pub(super) fn open_markdown<S: TimelineHost>(s: &mut S, a: MdOpen<'_>, tx: &mut Tx) {
        if let Some(h) = HOOKS.get() { (h.open_markdown)(s, a, tx); return; }
        let v = Viewing::for_markdown(&s.media_store().markdown, a.0.to_owned(), a.1.to_owned(), a.2.map(str::to_owned), a.3.to_owned(), a.4, a.5, None);
        open_unloaded(s, v, tx);
    }

    pub(super) fn view_image<S: TimelineHost>(s: &mut S, key: &str, files: &[Attachment], index: usize, tx: &mut Tx) -> bool {
        if let Some(h) = HOOKS.get() { return (h.view_image)(s, key, files, index, tx); }
        let Some(file) = files.get(index).cloned() else { return false };
        let Some(fb) = s.media_store().image(&file).filter(|img| img.is_ready() && img.error().is_none()) else { return false };
        let strip = Strip::new(key, files.into(), index);
        let v = Viewing::for_attachment(s.media_store(), strip.id(), file, fb, Some(GalleryStrip::from_strip(&strip)));
        open_unloaded(s, v, tx);
        true
    }
}
