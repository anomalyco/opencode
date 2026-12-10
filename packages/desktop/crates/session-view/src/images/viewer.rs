use std::collections::HashMap;
use std::sync::Arc;

use rune::{Cx, El, Image, Key, KeyEvent, Spring, SpringPair, SurfaceFit, Transition, Tx, el};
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
    Fetching { fallback: Image },
    Decoding { full: Image, fallback: Image },
    Ready(Image),
}

enum ResolutionEvent {
    Refetched(super::FullLoad),
    DecodeSettled,
}

impl Resolution {
    pub(crate) fn new(full: Image, fallback: Image) -> Self {
        if full.is_ready() {
            if full.error().is_none() { Self::Ready(full) } else { Self::Ready(fallback) }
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
                let Self::Fetching { fallback } = slot else { return false };
                let is_image = matches!(load, super::FullLoad::Image(_));
                let next = Self::from_load(load, fallback.clone());
                let promoted = is_image && matches!(next, Self::Ready(_));
                *slot = next;
                promoted
            }
            (slot @ Self::Decoding { .. }, ResolutionEvent::DecodeSettled) => {
                let Self::Decoding { full, fallback } = slot else { return false };
                if !full.is_ready() {
                    return false;
                }
                let next = if full.error().is_none() { full.clone() } else { fallback.clone() };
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

/// A gallery's files, keyed as [`super::gallery`] keys them, and which of them is open.
#[derive(Clone)]
pub struct Strip {
    pub(crate) key: String,
    pub(crate) files: Arc<[Attachment]>,
    pub(crate) at: usize,
}

impl Strip {
    pub fn new(key: impl Into<String>, files: Arc<[Attachment]>, at: usize) -> Strip {
        Strip { key: key.into(), files, at }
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
    Attachment { id: String, file: Attachment },
    Markdown { id: String, name: String, directory: Option<String>, src: String },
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
            .map(|(i, file)| GalleryItem::Attachment { id: super::gallery_id(&strip.key, i), file: file.clone() })
            .collect();
        Self { items, at: strip.at }
    }
}

/// The key of the empty box that holds the viewed image's place: one shows at a time.
pub(crate) const HELD: &str = "image-viewer-held";

/// Critically damped 0.20 s spring (`bounce = 0.0`, the Timeline knob's default) for flying an
/// image out of its thumbnail into the viewer and back.
pub(crate) fn flight<S: TimelineHost>(s: &S) -> Spring {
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
pub fn opens<S: TimelineHost>(s: &S, thumb: El, held: El, strip: Strip, image: Image, message: Option<&str>) -> El {
    let id = strip.id();
    if s.media_store().viewing.as_ref().is_some_and(|v| v.id == id) {
        return held.key(HELD);
    }
    let f = &strip.files[strip.at];
    let (name, dragged) = (f.name.clone(), Dragged::File(f.clone()));
    let thumb = super::menu::on_image::<S>(draggable::<S>(thumb, dragged.clone()), dragged.clone(), message);
    thumb.matched(id.clone()).token_motion(flight(s)).on_press(move |s: &mut S, tx: &mut Tx| {
        let gallery = reply_strip(s, &id).unwrap_or_else(|| GalleryStrip::from_strip(&strip));
        let store = s.media_store();
        let f = &strip.files[strip.at];
        let load = store.full_load(f);
        let natural = store.natural_size(f);
        open(
            s,
            Viewing {
                id: id.clone(),
                name: name.clone(),
                resolution: Resolution::from_load(load, image.clone()),
                natural,
                dragged: dragged.clone(),
                strip: Some(gallery),
            },
            tx,
        );
    })
}

/// Opens the viewer on the `index`th of `files`, the gallery keyed `key`, as pressing its
/// thumbnail does (the storybook's images stories). False while its image isn't loaded.
pub fn view_image<S: TimelineHost>(s: &mut S, key: &str, files: &[Attachment], index: usize, tx: &mut Tx) -> bool {
    let strip = Strip::new(key, files.into(), index);
    let id = strip.id();
    let gallery = reply_strip(s, &id).unwrap_or_else(|| GalleryStrip::from_strip(&strip));
    let Some(v) = viewing(s, gallery) else { return false };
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
    let directory = s.session_directory(session).map(str::to_owned);
    let script_diffs = s.full_codemode(session);
    s.with_transcript(session, |t| {
        let proj = crate::timeline::rows(s, t);
        let mut reply_items: Vec<GalleryItem> = Vec::new();
        let mut found: Option<usize> = None;
        for row in proj.iter() {
            match &row.content {
                crate::timeline::RowContent::User { .. }
                | crate::timeline::RowContent::UserImages { .. }
                | crate::timeline::RowContent::Pending { .. }
                | crate::timeline::RowContent::Compaction { .. }
                | crate::timeline::RowContent::CompactionQueued(_) => {
                    if let Some(at) = found {
                        return (reply_items.len() >= 2).then(|| GalleryStrip { items: reply_items.into(), at });
                    }
                    reply_items.clear();
                }
                crate::timeline::RowContent::TurnText { message, part, .. } => {
                    if let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(*message)
                        && let Some(opencode_kit::model::Part::Text { text: body }) = a.parts.get(*part)
                    {
                        let body = s
                            .line_hold()
                            .paced(&t.session, &a.id, *part)
                            .filter(|&n| body.is_char_boundary(n))
                            .map_or(body.as_str(), |n| &body[..n]);
                        let chips = crate::session_chips::chips(s, body);
                        let src = chips.as_deref().unwrap_or(body);
                        let before = reply_items.len();
                        if src.contains("![") {
                            markdown_images(&row.key, directory.as_deref(), src, &mut reply_items);
                        }
                        if s.transcript_media() && src.contains('`') {
                            let cfg = crate::media::Config::read(true, s.knobs());
                            let skip = if cfg.dedupe == crate::media::Dedupe::Tools {
                                let range = crate::media::turn::turn_range(t, *message);
                                crate::media::turn::turn_tool_media(&t.messages[range], s.timeline_detail())
                            } else {
                                Vec::new()
                            };
                            let (groups, folders) = crate::media::parse::extract_line_groups(src, &skip);
                            let md = &s.media_store().markdown;
                            let mut push_path = |gkey: &str, path: &str| {
                                if crate::media::parse::inline_media_tag(path) != Some(crate::media::parse::MediaTag::Image) {
                                    return;
                                }
                                let hint = folders.get(path).map(String::as_str);
                                if let crate::media::gallery::MediaImageState::Ready { resolved_src, .. } =
                                    crate::media::gallery::resolve_media_image(md, directory.as_deref(), path, hint, cfg.lookup)
                                {
                                    reply_items.push(GalleryItem::Markdown {
                                        id: crate::media::gallery::tile_id(gkey, path),
                                        name: opencode_kit::path::basename(path).to_owned(),
                                        directory: directory.clone(),
                                        src: resolved_src,
                                    });
                                }
                            };
                            if cfg.placement == crate::media::Placement::Reply {
                                let gkey = format!("{}-media-end", row.key);
                                for g in &groups {
                                    for path in &g.paths {
                                        push_path(&gkey, path);
                                    }
                                }
                            } else {
                                for (idx, g) in groups.iter().enumerate() {
                                    let gkey = format!("{}-media-{idx}", row.key);
                                    for path in &g.paths {
                                        push_path(&gkey, path);
                                    }
                                }
                            }
                        }
                        if found.is_none() {
                            found = reply_items[before..].iter().position(|it| it.id() == target_id).map(|i| before + i);
                        }
                    }
                }
                crate::timeline::RowContent::TurnFooter { reply: Some(reply), interrupted: false, .. }
                    if s.transcript_media() =>
                {
                    let cfg = crate::media::Config::read(true, s.knobs());
                    if cfg.turn {
                        let idx = *reply as usize;
                        let range = crate::media::turn::turn_range(t, idx);
                        let last_text = crate::timeline::parts::last_reply_text(&t.messages[idx]).unwrap_or("");
                        let tid = crate::media::turn::turn_id(t, idx);
                        if let Some(media) = crate::media::turn::turn_gallery_media(
                            tid,
                            &t.messages[range],
                            last_text,
                            &cfg,
                            s.timeline_detail(),
                        ) {
                            let before = reply_items.len();
                            let gkey = format!("turn-media-{}", media.id);
                            let md = &s.media_store().markdown;
                            for path in &media.paths {
                                if crate::media::parse::inline_media_tag(path) != Some(crate::media::parse::MediaTag::Image) {
                                    continue;
                                }
                                let hint = media.folders.get(path).map(String::as_str);
                                if let crate::media::gallery::MediaImageState::Ready { resolved_src, .. } =
                                    crate::media::gallery::resolve_media_image(md, directory.as_deref(), path, hint, cfg.lookup)
                                {
                                    reply_items.push(GalleryItem::Markdown {
                                        id: crate::media::gallery::tile_id(&gkey, path),
                                        name: opencode_kit::path::basename(path).to_owned(),
                                        directory: directory.clone(),
                                        src: resolved_src,
                                    });
                                }
                            }
                            if found.is_none() {
                                found = reply_items[before..].iter().position(|it| it.id() == target_id).map(|i| before + i);
                            }
                        }
                    }
                }
                crate::timeline::RowContent::ToolImages { start, end, tools } => {
                    let (start, end) = (*start as usize, proj.turn_bounds(*start as usize, *end as usize, false).0);
                    let slice = t.messages.get(start..end.min(t.messages.len())).unwrap_or(&[]);
                    let key = tools.first().map_or_else(|| "tool-images".to_owned(), |id| format!("tool-images-{id}"));
                    let mut idx = 0usize;
                    for tool_id in tools {
                        if let Some(files) = find_tool_files(slice, tool_id) {
                            for f in files.iter().filter(|f| super::shows(std::slice::from_ref(f))) {
                                let id = super::gallery_id(&key, idx);
                                if found.is_none() && id == target_id {
                                    found = Some(reply_items.len());
                                }
                                reply_items.push(GalleryItem::Attachment { id, file: f.clone() });
                                idx += 1;
                            }
                        }
                    }
                }
                crate::timeline::RowContent::Turn { start, end, detail, .. } => {
                    let crate::timeline::TurnRowKind::Calls { kind: crate::turns::Calls::One, group, .. } = &detail.kind else {
                        continue;
                    };
                    let (end, _) = proj.turn_bounds(*start, *end, false);
                    if let Some(first_loc) = group.first() {
                        let slice_end = (*start + first_loc.entry as usize + 1).min(end).min(t.messages.len());
                        if let Some(slice) = t.messages.get(*start..slice_end)
                            && let Some(step) = first_loc.step(slice, script_diffs)
                            && let Some(tool) = step.tool_ref()
                        {
                            let key = format!("step-images-{}", tool.id);
                            for (idx, f) in tool.files.iter().filter(|f| super::shows(std::slice::from_ref(f))).enumerate() {
                                let id = super::gallery_id(&key, idx);
                                if found.is_none() && id == target_id {
                                    found = Some(reply_items.len());
                                }
                                reply_items.push(GalleryItem::Attachment { id, file: f.clone() });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        found.and_then(|at| (reply_items.len() >= 2).then(|| GalleryStrip { items: reply_items.into(), at }))
    })
    .flatten()
}

fn find_tool_files<'a>(messages: &'a [opencode_kit::model::Message], tool_id: &str) -> Option<&'a [Attachment]> {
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
    let mut opts = pulldown_cmark::Options::empty();
    opts.insert(pulldown_cmark::Options::ENABLE_TABLES);
    opts.insert(pulldown_cmark::Options::ENABLE_STRIKETHROUGH);
    opts.insert(pulldown_cmark::Options::ENABLE_TASKLISTS);
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut active: Vec<(String, String)> = Vec::new();
    for event in pulldown_cmark::Parser::new_ext(body, opts) {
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
                    out.push(GalleryItem::Markdown { id, name, directory: directory.map(str::to_owned), src });
                }
            }
            _ => {}
        }
    }
}

/// The viewer on the strip's open image, when it's loaded.
fn viewing<S: TimelineHost>(s: &S, strip: GalleryStrip) -> Option<Viewing> {
    match strip.items.get(strip.at)?.clone() {
        GalleryItem::Attachment { id, file } => {
            let store = s.media_store();
            let fallback = store.image(&file).filter(|img| img.error().is_none())?;
            let load = store.full_load(&file);
            let natural = store.natural_size(&file);
            Some(Viewing {
                id,
                name: file.name.clone(),
                resolution: Resolution::from_load(load, fallback),
                natural,
                dragged: Dragged::File(file),
                strip: Some(strip),
            })
        }
        GalleryItem::Markdown { id, name, directory, src } => {
            let md = &s.media_store().markdown;
            let fallback = md.image(directory.as_deref(), &src).filter(|img| img.error().is_none())?;
            let load = md.full_load(directory.as_deref(), &src);
            let natural = md.natural_size(directory.as_deref(), &src);
            Some(Viewing {
                id,
                name,
                resolution: Resolution::from_load(load, fallback),
                natural,
                dragged: Dragged::Markdown { directory, src },
                strip: Some(strip),
            })
        }
    }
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
    let Some(strip) = s.media_store().viewing.as_ref().and_then(|v| v.strip.clone()) else { return true };
    // The nearest loaded picture that way: a file that isn't one, or failed, is passed over.
    let at = |j| viewing(s, GalleryStrip { at: j, ..strip.clone() });
    let next = if ev.key == Key::Left {
        (0..strip.at).rev().find_map(at)
    } else {
        (strip.at + 1..strip.items.len()).find_map(at)
    };
    if let Some(v) = next {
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
        Resolution::Fetching { fallback } | Resolution::Decoding { fallback, .. } => v.natural.or_else(|| fallback.size()),
        Resolution::Ready(img) => img.size().or(v.natural),
    }
}

/// Rebuilds changed clip controls and steps the open image's zoom glide.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    // Touch the tracked host store only when a clip changes, a full-res lightbox fetch/decode
    // transitions state, or a zoom glide is running.
    let active = s.active_session_id();
    let clips = s.media_store().videos.poll(active, tx) | s.media_store().audio.poll(active, tx);
    if clips { let _ = s.media_store_mut(); }
    let event = {
        let store = s.media_store();
        match store.viewing.as_ref().map(|v| (&v.resolution, &v.dragged)) {
            Some((Resolution::Fetching { .. }, dragged)) => {
                let (load, nat) = match dragged {
                    Dragged::File(f) => (store.full_load(f), store.natural_size(f)),
                    Dragged::Markdown { directory, src } => (
                        store.markdown.full_load(directory.as_deref(), src),
                        store.markdown.natural_size(directory.as_deref(), src),
                    ),
                };
                match load {
                    super::FullLoad::Fetching => None,
                    settled => Some((ResolutionEvent::Refetched(settled), nat)),
                }
            }
            Some((Resolution::Decoding { full, .. }, _)) if full.is_ready() => Some((ResolutionEvent::DecodeSettled, None)),
            _ => None,
        }
    };
    let mut size_changed = false;
    let promoted = if let Some((ev, nat)) = event {
        s.media_store_mut().viewing.as_mut().is_some_and(|v| {
            let before = natural_of(v);
            if v.natural.is_none() {
                v.natural = nat;
            }
            let did = v.resolution.step(ev);
            size_changed = natural_of(v) != before;
            did || size_changed
        })
    } else {
        false
    };
    if size_changed && !s.reduced_motion() {
        tx.animated();
    }
    clips | promoted | (s.media_store().zoom.gliding() && s.media_store_mut().zoom.poll(now, tx))
}

fn close<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
    s.media_store_mut().viewing = None;
    if !s.reduced_motion() {
        tx.animated();
    }
}

/// Whether the image's place shows whole in the timeline (or the composer's attachment strip).
/// Then it flies home over the header and composer, as it flew out; a place scrolled under them
/// takes it home inside its clip, so it slides under the edge instead of landing unseen.
fn home_in_view<S: TimelineHost>(s: &S, cx: &Cx<S>) -> bool {
    let Some(home) = cx.window_layout(HELD) else { return false };
    let port = if s.media_store().viewing.as_ref().is_some_and(|v| v.id.starts_with("composer:")) {
        cx.window_layout("attachments-scroll")
    } else {
        s.active_session_id().and_then(|id| cx.window_layout(&format!("scroll-{id}")))
    };
    let Some(port) = port else { return false };
    home[0] >= port[0] - 0.5 && home[1] >= port[1] - 0.5 && home[0] + home[2] <= port[0] + port[2] + 0.5 && home[1] + home[3] <= port[1] + port[3] + 0.5
}

fn zoom<S: TimelineHost>(s: &mut S) -> &mut ImageZoom {
    &mut s.media_store_mut().zoom
}

/// The open viewer, over the whole window: a scrim, and the preview.
pub fn viewer<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    let Some(v) = &s.media_store().viewing else { return Vec::new() };
    // The preview fills the overlay layer it's drawn in, so it fits the image to its own box. The
    // shell's `window` row is shorter under a plugin's bottom bar, and a story's stage has none
    // (the image then fitted a made-up 1280 × 820 and ran off the stage). Before the preview
    // has a box of its own, the `zoomed` layer it sits in stands in.
    let window = cx.layout_size(rune_kit::image_zoom::KEY).or_else(|| cx.layout_size("zoomed")).or_else(|| cx.layout_size("window")).unwrap_or([1280.0, 820.0]);
    let fade = SpringPair::new(Spring::new(0.15, 0.0), Spring::new(0.12, 0.0));
    let scrim = el().key("image-viewer-scrim").absolute(0.0, 0.0).w_full().h_full().fill(p.scrim).transition(Transition::opacity().springs(fade));
    let shown = v.resolution.shown();
    let natural = natural_of(v).map_or([1.0, 1.0], |[w, h]| [w as f32, h as f32]);
    let store = s.media_store();
    let kit = crate::palette::kit(p);
    // `PreviewCore::build` sets `.instant_changes()` on `self.image` for zoom glides, which would
    // otherwise abort airborne matched flights on unprompted `poll` commits. Isolate `.matched` on
    // `image-viewer-picture` with `.animated_changes()` while not gliding.
    let arrive = Transition::scale(0.96).springs(fade);
    let picture = el()
        .key("image-viewer-picture")
        .w_full()
        .h_full()
        .radius(kit.radius.md * store.zoom.view().scale)
        .matched(v.id.clone())
        .token_motion(flight(s))
        .pixels_fit(shown.pixels(), SurfaceFit::Fill)
        .transition(arrive);
    let picture = if store.zoom.gliding() { picture } else { picture.animated_changes() };
    let image = super::menu::on_image::<S>(el(), v.dragged.clone(), None)
        .key("image-viewer")
        .role("img")
        .label(v.name.clone())
        .transition(Transition::none())
        .child(picture);
    let unclipped = home_in_view(s, cx);
    let preview = Preview::new(zoom::<S>, natural, image)
        .icons(&rune_theme_opencode::icons::MINUS, &rune_theme_opencode::icons::PLUS)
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
        .on_close(move |s: &mut S, tx: &mut Tx| {
            if unclipped {
                tx.unclipped_flights();
            }
            close(s, tx)
        })
        // Arrows step the gallery; every other key goes on to the preview's own zoom keys.
        .on_key(arrow::<S>)
        .build(&store.zoom, &crate::palette::kit(p), window, cx.is_reduced_motion())
        .role("dialog")
        .label(v.name.clone());
    vec![scrim, preview]
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_markdown_image<S: TimelineHost>(
    s: &mut S,
    id: &str,
    name: &str,
    dir: Option<&str>,
    src: &str,
    fallback: Image,
    fallback_nat: Option<[u32; 2]>,
    dragged: Dragged,
    tx: &mut Tx,
) {
    let strip = reply_strip(s, id);
    let md = &s.media_store().markdown;
    let load = md.full_load(dir, src);
    let natural = md.natural_size(dir, src).or(fallback_nat);
    open(
        s,
        Viewing {
            id: id.to_owned(),
            name: name.to_owned(),
            resolution: Resolution::from_load(load, fallback),
            natural,
            dragged,
            strip,
        },
        tx,
    );
}

