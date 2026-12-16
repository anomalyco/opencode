#[path = "viewer_inner.rs"]
mod inner;

use std::collections::HashMap;
use std::sync::Arc;

use rune::{AnimExt, Cx, El, Image, Key, KeyEvent, Spring, SpringPair, Transition, Tx, el};
use rune_kit::{ImageZoom, Preview};

use opencode_kit::model::Attachment;

use super::{Dragged, draggable};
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
}

impl Viewing {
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
        }
    }
}

/// A gallery's files, keyed as [`super::gallery`] keys them, and which of them is open.
#[derive(Clone)]
pub struct Strip {
    pub(crate) key: String,
    pub(crate) files: Arc<[Attachment]>,
    pub(crate) at: usize,
}

impl Strip {
    pub fn new(key: impl Into<String>, files: Arc<[Attachment]>, at: usize) -> Strip {
        Strip {
            key: key.into(),
            files,
            at,
        }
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
pub fn flight<S: TimelineHost>(s: &S) -> Spring {
    Spring::new(s.knobs().get(&crate::knobs::IMAGE_FLIGHT), 0.0)
}

/// Opens the viewer on `v`, fitted, with focus on its close button (`image-preview.tsx:710-714`).
pub(crate) fn open<S: TimelineHost>(s: &mut S, v: Viewing, tx: &mut Tx) {
    show(s, v);
    if !s.reduced_motion() {
        tx.animated();
    }
    tx.focus(rune_kit::image_zoom::CLOSE_KEY, false);
}

/// Shows `v` in the viewer, fitted.
fn show<S: TimelineHost>(s: &mut S, v: Viewing) {
    let store = s.media_store_mut();
    store.zoom.reset();
    store.viewing = Some(v);
}

/// A thumbnail that opens the viewer; while the viewer shows it, an empty box of its size (keyed
/// apart, so the thumbnail leaves the tree) holds its place, and the image flies out of it and
/// back into it. Dragged past a few points, it goes out as its image's file instead.
///
/// `strip`: the gallery it belongs to, which the viewer steps through with ← and → (a lone
/// image is a strip of one).
pub fn opens<S: TimelineHost>(
    s: &S,
    thumb: El,
    held: El,
    strip: Strip,
    image: Image,
    message: Option<&str>,
) -> El {
    let id = strip.id();
    if s.media_store().viewing.as_ref().is_some_and(|v| v.id == id) {
        return held.key(HELD);
    }
    let dragged = Dragged::File(strip.files[strip.at].clone());
    let thumb =
        super::menu::on_image::<S>(draggable::<S>(thumb, dragged.clone()), dragged, message);
    thumb
        .matched(id.clone())
        .token_motion(flight(s))
        .role("button")
        .focusable(true)
        .cursor(rune::Cursor::ZoomIn)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let gallery = reply_strip(s, &id).unwrap_or_else(|| GalleryStrip::from_strip(&strip));
            let v = Viewing::for_attachment(
                s.media_store(),
                id.clone(),
                strip.files[strip.at].clone(),
                image.clone(),
                Some(gallery),
            );
            open(s, v, tx);
        })
}

/// Opens the viewer on the `index`th of `files`, the gallery keyed `key`, as pressing its
/// thumbnail does (the storybook's images stories). False while its image isn't loaded.
pub fn view_image<S: TimelineHost>(
    s: &mut S,
    key: &str,
    files: &[Attachment],
    index: usize,
    tx: &mut Tx,
) -> bool {
    let strip = Strip::new(key, files.into(), index);
    let id = strip.id();
    let gallery = reply_strip(s, &id).unwrap_or_else(|| GalleryStrip::from_strip(&strip));
    let Some(v) = viewing(s, gallery) else {
        return false;
    };
    open(s, v, tx);
    true
}

/// Collects all previewable images (markdown images and tool-result galleries) in the agent reply
/// that owns `target_id`, in timeline display order (`showImagePreview` / `replyItems`,
/// `packages/session-ui/src/components/image-preview.tsx`, `opencode#68452`).
/// Returns `None` when `target_id` is not part of an assistant reply (such as a user prompt's
/// attachments) or when the reply has fewer than 2 images.
pub(crate) fn reply_strip<S: TimelineHost>(s: &S, target_id: &str) -> Option<GalleryStrip> {
    let session = s.active_session_id()?;
    let ctx = inner::ReplyStripCtx {
        index: s.reply_index(session),
        directory: s.session_directory(session),
        script_diffs: s.full_codemode(session),
        transcript_media: s.transcript_media(),
        knobs: s.knobs(),
        detail: s.timeline_detail(),
        line_hold: s.line_hold(),
        md: &s.media_store().markdown,
    };
    let chips = |body: &str| crate::session_chips::chips(s, body);
    s.with_transcript(session, |t| {
        let proj = crate::timeline::rows(s, t);
        inner::reply_strip_in(t, &proj, &ctx, target_id, &chips)
    })
    .flatten()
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
    for event in pulldown_cmark::Parser::new_ext(body, crate::media::parse::md_options()) {
        match event {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { dest_url, .. }) => {
                active.push((dest_url.into_string(), String::new()));
            }
            pulldown_cmark::Event::Text(t) | pulldown_cmark::Event::Code(t) => {
                if let Some((_, alt)) = active.last_mut() {
                    alt.push_str(&t);
                }
            }
            pulldown_cmark::Event::SoftBreak | pulldown_cmark::Event::HardBreak => {
                if let Some((_, alt)) = active.last_mut() {
                    alt.push(' ');
                }
            }
            pulldown_cmark::Event::End(pulldown_cmark::TagEnd::Image) => {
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

/// The viewer on the strip's open image, when it's loaded.
fn viewing<S: TimelineHost>(s: &S, strip: GalleryStrip) -> Option<Viewing> {
    inner::viewing_in(s.media_store(), strip)
}

/// ← and →: the reply's or gallery's previous or next picture, fitted, stopping at either end
/// (`packages/ui/src/components/image-preview.tsx`, `opencode#68452`). Zoomed in, the arrows
/// leave the current image alone. The viewer takes every bare arrow, so none moves the timeline's
/// focus behind it.
fn arrow<S: TimelineHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt || m.logo || m.shift || !matches!(ev.key, Key::Left | Key::Right) {
        return false;
    }
    if s.media_store().zoom.owns_escape() {
        return true;
    }
    if let Some(v) = inner::next_strip_viewing(s.media_store(), ev.key == Key::Left) {
        // Swap in place as official Desktop does (`image-preview.tsx:59-60`) rather than
        // cross-flying outgoing and incoming thumbnails across the screen.
        tx.instant();
        show(s, v);
    }
    true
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
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    // Touch the tracked host store only when a clip changes, a full-res lightbox fetch/decode
    // transitions state, or a zoom glide is running.
    let active = s.active_session_id();
    let animate_hide = s.smooth_timeline() && !s.reduced_motion();
    let clips = s.media_store().videos.poll(active, animate_hide, tx)
        | s.media_store().audio.poll(active, tx);
    if clips {
        let _ = s.media_store_mut();
    }
    let event = inner::poll_resolution_event(s.media_store());
    let (promoted, size_changed) = match event {
        Some((ev, nat)) => inner::apply_resolution_event(s.media_store_mut(), ev, nat),
        None => (false, false),
    };
    if size_changed && !s.reduced_motion() {
        tx.animated();
    }
    clips | promoted | (s.media_store().zoom.gliding() && s.media_store_mut().zoom.poll(now, tx))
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

/// Only a fully visible thumbnail can fly home above the header and composer.
fn landing<S: TimelineHost>(s: &S, cx: &Cx<S>, v: &Viewing) -> Landing {
    let home = cx.window_layout(HELD);
    let port = if v.id.starts_with("composer:") {
        cx.window_layout("attachments-scroll")
    } else {
        if let (Some([_, y, _, h]), Some([_, top, _, height])) =
            (home, cx.window_layout("timeline-top-fade"))
            && y < top + height && y + h > top
        {
            return Landing::HeaderFade;
        }
        s.active_session_id()
            .and_then(|id| cx.window_layout(&format!("timeline-stage-{id}")))
    };
    if inner::rect_in_port(home, port) { Landing::Unclipped } else { Landing::Clipped }
}

fn close<S: TimelineHost>(s: &mut S, tx: &mut Tx, landing: &Landing) {
    s.media_store_mut().viewing = None;
    if s.reduced_motion() {
        return;
    }
    tx.animated();
    match landing {
        Landing::Unclipped => tx.unclipped_flights(),
        Landing::Clipped => {}
        Landing::HeaderFade => {
            const IMAGE_LANDING: u64 = u64::from_be_bytes(*b"img-land");
            s.media_store_mut().header_fade.step(FadeEvent::ReturnThroughHeader);
            tx.motion_curve(flight(s).completion(IMAGE_LANDING));
            tx.on_anim_complete(IMAGE_LANDING, |s: &mut S, _, _| {
                s.media_store_mut().header_fade.step(FadeEvent::FlightEnded);
            });
        }
    }
}

fn zoom<S: TimelineHost>(s: &mut S) -> &mut ImageZoom {
    &mut s.media_store_mut().zoom
}

/// The open viewer, over the whole window: a scrim, and the preview.
pub fn viewer<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    let Some(v) = &s.media_store().viewing else {
        return Vec::new();
    };
    // The preview fills the overlay layer it's drawn in, so it fits the image to its own box. The
    // shell's `window` row is shorter under a plugin's bottom bar, and a story's stage has none
    // (the image then fitted a made-up 1280 × 820 and ran off the stage). Before the preview
    // has a box of its own, the `zoomed` layer it sits in stands in.
    let window = cx
        .layout_size(rune_kit::image_zoom::KEY)
        .or_else(|| cx.layout_size("zoomed"))
        .or_else(|| cx.layout_size("window"))
        .unwrap_or([1280.0, 820.0]);
    let fade = SpringPair::new(Spring::new(0.15, 0.0), Spring::new(0.12, 0.0));
    let store = s.media_store();
    let (scrim, picture, natural) = inner::viewer_scrim_and_picture(p, v, store, flight(s), fade);
    let image = super::menu::on_image::<S>(el(), v.dragged.clone(), None)
        .key("image-viewer")
        .role("img")
        .label(v.name.clone())
        .transition(Transition::none())
        .child(picture);
    let landing = landing(s, cx, v);
    let preview = Preview::new(zoom::<S>, natural, image)
        .icons(
            &rune_theme_opencode::icons::MINUS,
            &rune_theme_opencode::icons::PLUS,
        )
        .labels(
            opencode_i18n::t!("ui.imagePreview.zoomOut"),
            opencode_i18n::t!("ui.imagePreview.zoomToFit"),
            opencode_i18n::t!("ui.imagePreview.zoomIn"),
            opencode_i18n::t!("ui.common.close"),
        )
        .format_level(|n| opencode_i18n::percent(f64::from(n) / 100.0))
        .controls_transition(Transition::opacity().springs(fade))
        // A zoomed image keeps the arrow: official's grab and grabbing there
        // (`packages/ui/src/components/image-preview.css:134,139`) are reset to the default
        // cursor (`packages/desktop/src/renderer/styles.css:7-8`). Dragging still pans.
        .pan_cursors(false)
        .on_close(move |s: &mut S, tx: &mut Tx| close(s, tx, &landing))
        // Arrows step the gallery; every other key goes on to the preview's own zoom keys.
        .on_key(arrow::<S>)
        .build(
            &store.zoom,
            &crate::palette::kit(p),
            window,
            cx.is_reduced_motion(),
        )
        .role("dialog")
        .label(v.name.clone());
    vec![scrim, preview]
}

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
    let strip = reply_strip(s, id);
    let v = Viewing::for_markdown(
        &s.media_store().markdown,
        id.to_owned(),
        name.to_owned(),
        dir.map(str::to_owned),
        src.to_owned(),
        fallback,
        fallback_nat,
        strip,
    );
    open(s, v, tx);
}
