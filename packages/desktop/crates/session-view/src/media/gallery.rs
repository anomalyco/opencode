//! Reply and turn media gallery views (`markdown-image.ts`, `turn-gallery.tsx`,
//! `media-gallery.css`, `opencode#68464`): aspect-aware bento for images and video, audio
//! players below it, `+N` overflow scrim button, and per-line fold toggle.

use std::collections::HashMap;
use std::ops::Range;

use opencode_kit::path::basename;
use opencode_ui::virtual_key::{format_index_key, with_prefixed_key};
use rune::{Color, El, Image, SurfaceFit, TextStyle, Tx, col, el, row, text};

use super::bento::{Frame, Options as BentoOptions, layout_media_bento, media_bento_fits};
use super::knobs::{Config, Placement};
use super::parse::{
    MediaTag, reply_groups, has_visible_markdown, inline_media_tag, reference_definitions,
    split_ranges,
};
use super::turn::{Origin, TurnMediaFiles};
use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::images::markdown::MdStore;
use crate::images::{MediaStore, viewer};
use crate::palette::Pal;
use crate::style::{UI_SMALL, arrow};

/// Resolution state of an inline-code media image with fallback lookup (`opencode#68464`).
pub(crate) enum MediaImageState {
    Loading,
    Ready {
        image: Image,
        size: [u32; 2],
        resolved_src: String,
    },
    Missing,
}

/// Reads an inline-code media image via `md`, trying `folder_hint` and project-lookup candidates
/// sequentially so each fallback runs only after the previous candidate fails.
pub(crate) fn resolve_media_image(
    md: &MdStore,
    directory: Option<&str>,
    path: &str,
    folder_hint: Option<&str>,
    lookup: bool,
) -> MediaImageState {
    for cand in super::parse::candidate_paths(directory, path, folder_hint, lookup) {
        if !md.accepts_image(directory, &cand) {
            continue;
        }
        match md.read_image(directory, &cand) {
            Ok(Some(img)) => {
                if img.error().is_some() {
                    continue;
                }
                if let Some(size) = md.natural_size(directory, &cand).or_else(|| img.size())
                    && size[0] > 0
                    && size[1] > 0
                {
                    return MediaImageState::Ready {
                        image: img,
                        size,
                        resolved_src: cand,
                    };
                }
                return MediaImageState::Loading;
            }
            Ok(None) => return MediaImageState::Loading,
            Err(_) => continue,
        }
    }
    MediaImageState::Missing
}

const MORE_FONT: TextStyle = TextStyle::new(16.0, 500.0).lh(20.0);
const TILE_RADIUS: f32 = 4.0;
const GALLERY_GAP: f32 = 12.0;

enum VisualItem {
    Image {
        path: String,
        resolved_src: String,
        image: Image,
        aspect: f32,
        size: [u32; 2],
    },
    Video {
        path: String,
        display_path: String,
        folder_hint: Option<String>,
        aspect: f32,
    },
}

struct AudioItem {
    path: String,
    display_path: String,
    folder_hint: Option<String>,
}

/// Stable shared-element / lightbox id for an image in a media gallery.
pub(crate) fn tile_id(gallery_key: &str, path: &str) -> String {
    format!("media-gallery:{gallery_key}:{path}")
}

#[inline(never)]
fn clip_requests<'a>(
    paths: &'a [String],
    folders: &'a HashMap<String, String>,
) -> Vec<(&'a str, Option<&'a str>)> {
    paths
        .iter()
        .filter(|path| {
            matches!(
                inline_media_tag(path),
                Some(MediaTag::Video | MediaTag::Audio)
            )
        })
        .map(|path| (path.as_str(), folders.get(path).map(String::as_str)))
        .collect()
}

struct ResolveItemsCtx<'a> {
    store: &'a MediaStore,
    sid: Option<&'a str>,
    dir: Option<&'a str>,
    gallery_key: &'a str,
    folders: &'a HashMap<String, String>,
    lookup: bool,
}

#[inline(never)]
fn resolve_gallery_items(
    ctx: ResolveItemsCtx<'_>,
    paths: &[String],
    clip_sources: Vec<Option<String>>,
) -> Option<(Vec<VisualItem>, Vec<AudioItem>)> {
    let mut visuals: Vec<VisualItem> = Vec::new();
    let mut audios: Vec<AudioItem> = Vec::new();
    let mut any_loading = false;
    let mut clip_sources = clip_sources.into_iter();
    for path in paths {
        let folder_hint = ctx.folders.get(path).map(String::as_str);
        match inline_media_tag(path) {
            Some(MediaTag::Image) => match resolve_media_image(
                &ctx.store.markdown,
                ctx.dir,
                path,
                folder_hint,
                ctx.lookup,
            ) {
                MediaImageState::Ready {
                    image,
                    size,
                    resolved_src,
                } => {
                    let aspect = size[0] as f32 / size[1].max(1) as f32;
                    visuals.push(VisualItem::Image {
                        path: path.clone(),
                        resolved_src,
                        image,
                        aspect,
                        size,
                    });
                }
                MediaImageState::Loading => {
                    any_loading = true;
                }
                MediaImageState::Missing => {}
            },
            Some(MediaTag::Video) => {
                if let Some(display_path) = clip_sources.next().flatten() {
                    let aspect = ctx
                        .store
                        .videos
                        .natural_aspect(ctx.sid, ctx.gallery_key, visuals.len())
                        .unwrap_or(16.0 / 9.0);
                    visuals.push(VisualItem::Video {
                        path: path.clone(),
                        display_path,
                        folder_hint: folder_hint.map(str::to_owned),
                        aspect,
                    });
                }
            }
            Some(MediaTag::Audio) => {
                if let Some(display_path) = clip_sources.next().flatten() {
                    audios.push(AudioItem {
                        path: path.clone(),
                        display_path,
                        folder_hint: folder_hint.map(str::to_owned),
                    });
                }
            }
            None => {}
        }
    }
    // Wait until every image read in this gallery settles so the gallery opens once at its true size.
    if any_loading || (visuals.is_empty() && audios.is_empty()) {
        return None;
    }
    Some((visuals, audios))
}

#[inline(never)]
fn build_fold_key(scope: &str, paths: &[String], mentioned: &[String]) -> String {
    let fold_list = if mentioned.is_empty() {
        paths
    } else {
        mentioned
    };
    let mut fold_key = String::with_capacity(scope.len() + 64);
    fold_key.push_str(scope);
    for m in fold_list {
        fold_key.push('\n');
        fold_key.push_str(m);
    }
    fold_key
}

#[inline(never)]
fn toggle_button_face(p: &Pal, paths: &[String], folded: bool) -> El {
    let names: Vec<&str> = paths.iter().map(|path| basename(path)).collect();
    let files_joined = names.join(", ");
    let toggle_label = opencode_i18n::t!("ui.markdownMedia.toggle", files = files_joined);
    row()
        .key("toggle")
        .self_start()
        .h(24.0)
        .px(4.0)
        .gap(4.0)
        .center_y()
        .radius(4.0)
        .hover(p.layer2)
        .role("button")
        .expanded(!folded)
        .label(toggle_label)
        .focusable(true)
        .focus_default(p)
        .child(arrow(p, !folded))
        .child(
            text(files_joined)
                .font(UI_SMALL)
                .color(p.muted)
                .shrink()
                .min_w(0.0)
                .truncate_fade(),
        )
}

#[inline(never)]
fn image_tile_face(p: &Pal, i: usize, frame: &Frame, image: &Image, aspect: f32, name: &str) -> El {
    let fit = if media_bento_fits(frame.width, frame.height, aspect) {
        SurfaceFit::Fit
    } else {
        SurfaceFit::Fill
    };
    // Leaf `radius(TILE_RADIUS)` rounds both the tile fill and `pixels_fit`
    // image quad directly in the shader without ancestor `clip_rounded`.
    let mut key_buf = [0u8; 32];
    el().key(format_index_key(b"img-", i, &mut key_buf))
        .absolute(frame.x, frame.y)
        .size(frame.width, frame.height)
        .radius(TILE_RADIUS)
        .fill(p.layer2)
        .pixels_fit(image.pixels(), fit)
        .role("button")
        .label(name.to_owned())
        .focusable(true)
        .focus_default(p)
        .cursor(rune::Cursor::ZoomIn)
}

#[inline(never)]
fn video_tile_wrap(i: usize, frame: &Frame, tile: El) -> El {
    let mut key_buf = [0u8; 32];
    el().key(format_index_key(b"vid-", i, &mut key_buf))
        .absolute(frame.x, frame.y)
        .size(frame.width, frame.height)
        .radius(TILE_RADIUS)
        .clip_rounded(TILE_RADIUS)
        .child(tile)
}

#[inline(never)]
fn more_badge_face(p: &Pal, last: &Frame, hidden_count: usize) -> El {
    let more_label = opencode_i18n::t!("ui.markdownMedia.more", count = hidden_count);
    // Leave the last preview clickable, including its center play button for video.
    let width = (44.0 + 10.0 * hidden_count.ilog10() as f32).min(last.width);
    let height = 32.0_f32.min(last.height);
    let inset = 8.0_f32.min(last.width - width).min(last.height - height);
    el().key("more")
        .absolute(last.x + last.width - width - inset, last.y + last.height - height - inset)
        .size(width, height)
        .radius(height / 2.0)
        .fill(Color::BLACK.alpha(0.76))
        .hover(Color::BLACK.alpha(0.90))
        .center()
        .role("button")
        .label(more_label)
        .focusable(true)
        .focus_default(p)
        .child(
            rune::el::text_fmt(format_args!("+{hidden_count}"))
                .font(MORE_FONT.features("'tnum' 1"))
                .color(Color::WHITE),
        )
}

#[inline(never)]
fn compute_bento(
    visuals: &[VisualItem],
    expanded: bool,
    cfg: &Config,
    width: f32,
) -> (usize, usize, super::bento::Bento) {
    let shown_count = if expanded {
        visuals.len()
    } else {
        visuals.len().min(cfg.limit)
    };
    let hidden_count = visuals.len().saturating_sub(shown_count);
    let ratios: Vec<f32> = visuals[..shown_count]
        .iter()
        .map(|v| match v {
            VisualItem::Image { aspect, .. } | VisualItem::Video { aspect, .. } => *aspect,
        })
        .collect();
    let bento = layout_media_bento(
        &ratios,
        width,
        BentoOptions {
            spacing: cfg.gap,
            lone_max_height: cfg.lone_height,
        },
    );
    (shown_count, hidden_count, bento)
}

struct ImageTileWire {
    id: String,
    name: String,
    dir: Option<String>,
    resolved_src: String,
    image: Image,
    size: [u32; 2],
    retain: Option<std::sync::Arc<()>>,
}

pub(super) struct GalleryArgs<'a> {
    pub(super) session: &'a str,
    pub(super) gallery_key: &'a str,
    pub(super) scope: &'a str,
    pub(super) paths: &'a [String],
    pub(super) mentioned: &'a [String],
    pub(super) folders: &'a HashMap<String, String>,
    pub(super) cfg: &'a Config,
    pub(super) width: f32,
    pub(super) show_toggle: bool,
    pub(super) origin: Origin<&'a str>,
}

struct ClipCall<'a> {
    session: &'a str,
    gallery_key: &'a str,
    index: usize,
    display: &'a str,
    path: &'a str,
    hint: Option<&'a str>,
    lookup: bool,
}

pub(super) struct ReplyMdArgs<'a> {
    pub(super) session: &'a str,
    pub(super) row_key: &'a str,
    pub(super) src: &'a str,
    pub(super) cfg: &'a Config,
    pub(super) skip: &'a [String],
    pub(super) message: Option<&'a str>,
    pub(super) width: f32,
}

mod ops {
    use opencode_kit::model::Transcript;
    use rune::{El, Spring, Tx};

    use super::{ClipCall, ImageTileWire, on_more_press, on_toggle_press};
    use crate::TimelineHost;
    use crate::images::{Dragged, MediaStore, draggable, menu, viewer};
    use crate::media::index::ReplyIndex;
    use crate::media::turn::Origin;
    use crate::palette::Pal;

    pub(super) trait GalleryOps: 'static {
        fn reply_media_width(&self) -> f32;
        fn media_store(&self) -> &MediaStore;
        fn media_store_mut(&mut self) -> &mut MediaStore;
        fn active_session_id(&self) -> Option<&str>;
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn reply_media_sources(&self, session: &str, files: &[(&str, Option<&str>)], lookup: bool) -> Vec<Option<String>>;
        fn smooth_timeline(&self) -> bool;
        fn reduced_motion(&self) -> bool;
        fn reply_index(&self, session: &str) -> Option<&ReplyIndex>;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) -> bool;
        fn open_turn_media(&mut self, session: &str, messages: &[String], tx: &mut Tx) -> bool;
        fn flight(&self) -> Spring;
        fn wire_toggle(&self, btn: El, fk: String, gk: String, pause_sid: Option<String>) -> El;
        fn wire_image(&self, tile: El, w: ImageTileWire, flight: Spring, message: Option<&str>) -> El;
        fn build_video(&self, p: &Pal, store: &MediaStore, c: ClipCall<'_>, size: (f32, f32)) -> El;
        fn wire_more(&self, btn: El, session: String, origin: Origin<String>, fk: String) -> El;
        fn build_audio(&self, p: &Pal, store: &MediaStore, c: ClipCall<'_>) -> El;
    }

    const _: Option<&dyn GalleryOps> = None;

    impl<S: TimelineHost> GalleryOps for S {
        fn reply_media_width(&self) -> f32 { <S as TimelineHost>::reply_media_width(self) }
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        fn media_store_mut(&mut self) -> &mut MediaStore { <S as TimelineHost>::media_store_mut(self) }
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn session_directory(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_directory(self, session) }
        fn reply_media_sources(&self, session: &str, files: &[(&str, Option<&str>)], lookup: bool) -> Vec<Option<String>> {
            <S as TimelineHost>::reply_media_sources(self, session, files, lookup)
        }
        fn smooth_timeline(&self) -> bool { <S as TimelineHost>::smooth_timeline(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn reply_index(&self, session: &str) -> Option<&ReplyIndex> { <S as TimelineHost>::reply_index(self, session) }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) -> bool {
            <S as TimelineHost>::with_transcript(self, session, f).is_some()
        }
        fn open_turn_media(&mut self, session: &str, messages: &[String], tx: &mut Tx) -> bool {
            <S as TimelineHost>::open_turn_media(self, session, messages, tx)
        }
        fn flight(&self) -> Spring { viewer::flight(self) }
        fn wire_toggle(&self, btn: El, fk: String, gk: String, pause_sid: Option<String>) -> El {
            btn.on_press(move |s: &mut S, tx: &mut Tx| on_toggle_press(s, &fk, &gk, pause_sid.as_deref(), tx))
        }
        fn wire_image(&self, tile: El, w: ImageTileWire, flight: Spring, message: Option<&str>) -> El {
            let ImageTileWire { id, name, dir, resolved_src, image, size, retain } = w;
            let dragged = Dragged::Markdown { directory: dir.clone(), src: resolved_src.clone() };
            let tile = menu::on_image::<S>(draggable::<S>(tile, dragged.clone()), dragged, message);
            let open_id = id.clone();
            tile.matched(id).token_motion(flight).on_press(move |s: &mut S, tx: &mut Tx| {
                let _keep = &retain;
                viewer::open_markdown_image(s, &open_id, &name, dir.as_deref(), &resolved_src, image.clone(), Some(size), tx);
            })
        }
        fn build_video(&self, p: &Pal, store: &MediaStore, c: ClipCall<'_>, size: (f32, f32)) -> El {
            store.videos.view_in_gallery(self, p, c.session, c.gallery_key, c.index, c.display, c.path, c.hint, c.lookup, size)
        }
        fn wire_more(&self, btn: El, session: String, origin: Origin<String>, fk: String) -> El {
            btn.on_press(move |s: &mut S, tx: &mut Tx| on_more_press(s, &session, &origin, &fk, tx))
        }
        fn build_audio(&self, p: &Pal, store: &MediaStore, c: ClipCall<'_>) -> El {
            store.audio.view(self, p, c.session, c.gallery_key, c.index, c.display, c.path, c.hint, c.lookup)
        }
    }
}

fn finish_fold_tx(s: &dyn ops::GalleryOps, tx: &mut Tx) {
    if s.smooth_timeline() && !s.reduced_motion() { tx.animated(); } else { tx.instant(); }
}

#[inline(never)]
fn on_toggle_press(s: &mut dyn ops::GalleryOps, fk: &str, gk: &str, pause_sid: Option<&str>, tx: &mut Tx) {
    let active = pause_sid.map(str::to_owned).or_else(|| s.active_session_id().map(str::to_owned));
    let store = s.media_store_mut();
    if store.media_ui.toggle_fold(fk) {
        store.videos.pause_prefix(active.as_deref(), gk);
        store.audio.pause_prefix(active.as_deref(), gk);
    }
    finish_fold_tx(s, tx);
}

#[inline(never)]
fn on_more_press(s: &mut dyn ops::GalleryOps, session: &str, origin: &Origin<String>, fk: &str, tx: &mut Tx) {
    if s.reply_index(session).is_some() {
        let mut ids = None;
        s.visit_transcript(session, &mut |t| ids = origin.messages(t));
        if let Some(ids) = ids && s.open_turn_media(session, &ids, tx) {
            return;
        }
    }
    s.media_store_mut().media_ui.expand(fk);
    finish_fold_tx(s, tx);
}

#[inline(never)]
fn render_gallery_inner(s: &dyn ops::GalleryOps, p: &Pal, a: GalleryArgs<'_>) -> Option<El> {
    let GalleryArgs { session, gallery_key, scope, paths, mentioned, folders, cfg, width, show_toggle, origin } = a;
    if paths.is_empty() || !(width > 0.0) { return None; }
    let width = width.min(s.reply_media_width());
    let store = s.media_store();
    let sid = (!session.is_empty()).then_some(session).or_else(|| s.active_session_id());
    let dir = sid.and_then(|id| s.session_directory(id));
    let clips = clip_requests(paths, folders);
    let clip_sources = s.reply_media_sources(session, &clips, cfg.lookup);
    let ctx = ResolveItemsCtx { store, sid, dir, gallery_key, folders, lookup: cfg.lookup };
    let (visuals, audios) = resolve_gallery_items(ctx, paths, clip_sources)?;

    let fold_key = build_fold_key(scope, paths, mentioned);
    let folded = show_toggle && store.media_ui.is_folded(&fold_key);
    let expanded = store.media_ui.is_expanded(&fold_key);
    let mut out = col().key(gallery_key).w_full().gap(6.0);

    if show_toggle {
        let toggle_btn = s.wire_toggle(
            toggle_button_face(p, paths, folded),
            fold_key.clone(),
            gallery_key.to_owned(),
            sid.map(str::to_owned),
        );
        out = out.child(toggle_btn);
    }
    if folded { return Some(out); }

    let message = if let Origin::Reply(id) = origin { id } else { None };
    let mut content = col().key("content").w_full().gap(GALLERY_GAP);
    if !visuals.is_empty() {
        let (shown_count, hidden_count, bento) = compute_bento(&visuals, expanded, cfg, width);
        let mut block = el().key("bento").w(width).h(bento.height);
        let dir_owned = dir.map(str::to_owned);
        let viewing_id = store.viewing.as_ref().map(|v| v.id.as_str());
        let flight = s.flight();

        for (i, (item, frame)) in visuals[..shown_count].iter().zip(bento.frames.iter()).enumerate() {
            match item {
                VisualItem::Image { path, resolved_src, image, aspect, size } => {
                    let id = tile_id(gallery_key, path);
                    if viewing_id == Some(id.as_str()) {
                        block = block.child(el().key(viewer::HELD).absolute(frame.x, frame.y).size(frame.width, frame.height));
                        continue;
                    }
                    let name = basename(path).to_owned();
                    let retain = store.markdown.retain_pin(dir, resolved_src);
                    let tile = image_tile_face(p, i, frame, image, *aspect, &name);
                    block = block.child(s.wire_image(
                        tile,
                        ImageTileWire { id, name, dir: dir_owned.clone(), resolved_src: resolved_src.clone(), image: image.clone(), size: *size, retain },
                        flight,
                        message,
                    ));
                }
                VisualItem::Video { path, display_path, folder_hint, .. } => {
                    let call = ClipCall { session, gallery_key, index: i, display: display_path, path, hint: folder_hint.as_deref(), lookup: cfg.lookup };
                    let tile = s.build_video(p, store, call, (frame.width, frame.height));
                    block = block.child(video_tile_wrap(i, frame, tile));
                }
            }
        }

        if hidden_count > 0 && let Some(last) = bento.frames.last() {
            let badge = s.wire_more(more_badge_face(p, last, hidden_count), session.to_owned(), origin.owned(), fold_key.clone());
            block = block.child(badge);
        }
        content = content.child(block);
    }

    for (i, item) in audios.iter().enumerate() {
        let call = ClipCall { session, gallery_key, index: i, display: &item.display_path, path: &item.path, hint: item.folder_hint.as_deref(), lookup: cfg.lookup };
        content = content.child(s.build_audio(p, store, call));
    }
    Some(out.child(content))
}

/// Renders one media gallery (images + video in a bento, audio players under it), with optional
/// fold toggle button (`show_toggle`) and `+N` overflow scrim when `cfg.limit` is exceeded.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_gallery<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, gallery_key: &str, scope: &str, paths: &[String],
    mentioned: &[String], folders: &HashMap<String, String>, cfg: &Config, width: f32,
    show_toggle: bool, origin: Origin<&str>,
) -> Option<El> {
    let args = GalleryArgs { session, gallery_key, scope, paths, mentioned, folders, cfg, width, show_toggle, origin };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { render_gallery_inner(s, p, args) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::render_gallery(s, p, args) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn render_gallery_impl<S: TimelineHost>(s: &S, p: &Pal, args: GalleryArgs<'_>) -> Option<El> {
    render_gallery_inner(s, p, args)
}

#[inline(never)]
fn reply_markdown_inner(
    s: &dyn ops::GalleryOps,
    p: &Pal,
    a: ReplyMdArgs<'_>,
    render_slice: &dyn Fn(Range<usize>, &str) -> El,
) -> Option<El> {
    let ReplyMdArgs { session, row_key, src, cfg, skip, message, width } = a;
    let indexed = message.and_then(|id| s.reply_index(session).map(|index| index.message(id)));
    let cfg = &Config { lookup: indexed.is_none() && cfg.lookup, ..*cfg };
    if !cfg.enabled { return None; }
    let (groups, folders) = reply_groups(src, skip, indexed);
    if groups.is_empty() { return None; }
    let render_gal = |gkey: &str, paths: &[String], mentioned: &[String], folders: &HashMap<String, String>| {
        render_gallery_inner(s, p, GalleryArgs { session, gallery_key: gkey, scope: row_key, paths, mentioned, folders, cfg, width, show_toggle: true, origin: Origin::Reply(message) })
    };
    if cfg.placement == Placement::Reply {
        let mut all_paths = Vec::with_capacity(groups.iter().map(|g| g.paths.len()).sum());
        let mut all_mentioned = Vec::with_capacity(groups.iter().map(|g| g.mentioned.len()).sum());
        for g in &groups {
            all_paths.extend_from_slice(&g.paths);
            all_mentioned.extend_from_slice(&g.mentioned);
        }
        let gallery = with_prefixed_key(row_key, "-media-end", |gkey| {
            render_gal(gkey, &all_paths, &all_mentioned, &folders)
        })?;
        return Some(
            col()
                .w_full()
                .gap(GALLERY_GAP)
                .child(render_slice(0..src.len(), "").key("md-0"))
                .child(gallery.mb(8.0)),
        );
    }

    let ref_defs = reference_definitions(src);
    let parts = split_ranges(src.len(), &groups);
    let mut rendered_galleries: Vec<Option<El>> = Vec::with_capacity(groups.len());
    let mut any_gallery = false;
    let mut key_buf = [0u8; 32];
    for (idx, g) in groups.iter().enumerate() {
        let suffix = format_index_key(b"-media-", idx, &mut key_buf);
        let gal = with_prefixed_key(row_key, &suffix, |gkey| {
            render_gal(gkey, &g.paths, &g.mentioned, &folders)
        });
        any_gallery |= gal.is_some();
        rendered_galleries.push(gal);
    }
    if !any_gallery {
        return None;
    }

    let mut out = col().w_full().gap(8.0);
    for (range, maybe_group) in parts {
        if has_visible_markdown(&src[range.clone()], &ref_defs) {
            let key = format_index_key(b"md-", range.start, &mut key_buf);
            out.push_child(render_slice(range, &ref_defs).key(key));
        }
        if let Some(idx) = maybe_group
            && let Some(gal) = rendered_galleries[idx].take()
        {
            out.push_child(gal.mt(4.0).mb(12.0));
        }
    }
    Some(out)
}

/// Renders an assistant reply's Markdown with inline-code media galleries placed under each
/// line (`Placement::Line`) or grouped at the end of the reply (`Placement::Reply`).
/// Returns `None` when no media mentions are present so the caller keeps its normal single-pass
/// Markdown path.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn reply_markdown<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, row_key: &str, src: &str, cfg: &Config,
    skip: &[String], message: Option<&str>, width: f32,
    render_slice: impl Fn(Range<usize>, &str) -> El,
) -> Option<El> {
    let args = ReplyMdArgs { session, row_key, src, cfg, skip, message, width };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { reply_markdown_inner(s, p, args, &render_slice) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::reply_markdown(s, p, args, &render_slice) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn reply_markdown_impl<S: TimelineHost>(
    s: &S, p: &Pal, args: ReplyMdArgs<'_>, render_slice: &dyn Fn(Range<usize>, &str) -> El,
) -> Option<El> {
    reply_markdown_inner(s, p, args, render_slice)
}

#[inline(never)]
fn turn_gallery_inner(
    s: &dyn ops::GalleryOps, p: &Pal, session: &str, media: &TurnMediaFiles, cfg: &Config, width: f32,
) -> Option<El> {
    let cfg = &Config { lookup: s.reply_index(session).is_none() && cfg.lookup, ..*cfg };
    with_prefixed_key("turn:", &media.id, |scope| {
        with_prefixed_key("turn-media-", &media.id, |gkey| {
            render_gallery_inner(s, p, GalleryArgs {
                session, gallery_key: gkey, scope, paths: &media.paths, mentioned: &media.paths,
                folders: &media.folders, cfg, width, show_toggle: false, origin: Origin::Turn(&media.id),
            })
        })
    })
    .map(|el| el.mt(4.0).mb(12.0))
}

/// Renders the finished turn's summary media gallery above the turn footer
/// (`TurnMediaGallery`, `packages/session-ui/src/media/turn-gallery.tsx`).
#[inline]
pub(crate) fn turn_gallery<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, media: &TurnMediaFiles, cfg: &Config, width: f32,
) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { turn_gallery_inner(s, p, session, media, cfg, width) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::turn_gallery(s, p, session, media, cfg, width) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn turn_gallery_impl<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, media: &TurnMediaFiles, cfg: &Config, width: f32,
) -> Option<El> {
    turn_gallery_inner(s, p, session, media, cfg, width)
}
