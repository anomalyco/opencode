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
use crate::images::{Dragged, MediaStore, draggable, menu, viewer};
use crate::palette::Pal;
use crate::style::{INSTANT, UI_SMALL, arrow};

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
        .hover_motion(INSTANT, INSTANT)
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
        .hover_motion(INSTANT, INSTANT)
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

struct GalleryHooks<'a> {
    wire_toggle: &'a dyn Fn(El, String, String, Option<String>) -> El,
    flight: &'a dyn Fn() -> rune::Spring,
    wire_image: &'a dyn Fn(El, ImageTileWire, rune::Spring) -> El,
    build_video: &'a dyn Fn(usize, &str, &str, Option<&str>, (f32, f32)) -> El,
    wire_more: &'a dyn Fn(El, String) -> El,
    build_audio: &'a dyn Fn(usize, &str, &str, Option<&str>) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn render_gallery_inner(
    p: &Pal,
    ctx: ResolveItemsCtx<'_>,
    scope: &str,
    paths: &[String],
    mentioned: &[String],
    cfg: &Config,
    width: f32,
    show_toggle: bool,
    clip_sources: Vec<Option<String>>,
    hooks: &GalleryHooks<'_>,
) -> Option<El> {
    let store = ctx.store;
    let sid = ctx.sid;
    let dir = ctx.dir;
    let gallery_key = ctx.gallery_key;
    let (visuals, audios) = resolve_gallery_items(ctx, paths, clip_sources)?;

    let fold_key = build_fold_key(scope, paths, mentioned);
    let folded = show_toggle && store.media_ui.is_folded(&fold_key);
    let expanded = store.media_ui.is_expanded(&fold_key);
    let mut out = col().key(gallery_key).w_full().gap(6.0);

    if show_toggle {
        let toggle_btn = (hooks.wire_toggle)(
            toggle_button_face(p, paths, folded),
            fold_key.clone(),
            gallery_key.to_owned(),
            sid.map(str::to_owned),
        );
        out = out.child(toggle_btn);
    }

    if folded {
        return Some(out);
    }

    let mut content = col().key("content").w_full().gap(GALLERY_GAP);
    if !visuals.is_empty() {
        let (shown_count, hidden_count, bento) = compute_bento(&visuals, expanded, cfg, width);
        let mut block = el().key("bento").w(width).h(bento.height);
        let dir_owned = dir.map(str::to_owned);
        let viewing_id = store.viewing.as_ref().map(|v| v.id.as_str());
        let flight = (hooks.flight)();

        for (i, (item, frame)) in visuals[..shown_count]
            .iter()
            .zip(bento.frames.iter())
            .enumerate()
        {
            match item {
                VisualItem::Image {
                    path,
                    resolved_src,
                    image,
                    aspect,
                    size,
                } => {
                    let id = tile_id(gallery_key, path);
                    if viewing_id == Some(id.as_str()) {
                        block = block.child(
                            el().key(viewer::HELD)
                                .absolute(frame.x, frame.y)
                                .size(frame.width, frame.height),
                        );
                        continue;
                    }
                    let name = basename(path).to_owned();
                    let retain = store.markdown.retain_pin(dir, resolved_src);
                    let tile = image_tile_face(p, i, frame, image, *aspect, &name);
                    block = block.child((hooks.wire_image)(
                        tile,
                        ImageTileWire {
                            id,
                            name,
                            dir: dir_owned.clone(),
                            resolved_src: resolved_src.clone(),
                            image: image.clone(),
                            size: *size,
                            retain,
                        },
                        flight,
                    ));
                }
                VisualItem::Video {
                    path,
                    display_path,
                    folder_hint,
                    ..
                } => {
                    let tile = (hooks.build_video)(
                        i,
                        display_path,
                        path,
                        folder_hint.as_deref(),
                        (frame.width, frame.height),
                    );
                    block = block.child(video_tile_wrap(i, frame, tile));
                }
            }
        }

        if hidden_count > 0
            && let Some(last) = bento.frames.last()
        {
            let badge = (hooks.wire_more)(more_badge_face(p, last, hidden_count), fold_key.clone());
            block = block.child(badge);
        }

        content = content.child(block);
    }

    for (i, item) in audios.iter().enumerate() {
        content = content.child((hooks.build_audio)(
            i,
            &item.display_path,
            &item.path,
            item.folder_hint.as_deref(),
        ));
    }

    Some(out.child(content))
}

/// Renders one media gallery (images + video in a bento, audio players under it), with optional
/// fold toggle button (`show_toggle`) and `+N` overflow scrim when `cfg.limit` is exceeded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_gallery<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    gallery_key: &str,
    scope: &str,
    paths: &[String],
    mentioned: &[String],
    folders: &HashMap<String, String>,
    cfg: &Config,
    width: f32,
    show_toggle: bool,
    origin: Origin<&str>,
) -> Option<El> {
    if paths.is_empty() || !(width > 0.0) {
        return None;
    }
    let width = width.min(s.reply_media_width());
    let store = s.media_store();
    let sid = (!session.is_empty())
        .then_some(session)
        .or_else(|| s.active_session_id());
    let dir = sid.and_then(|id| s.session_directory(id));
    let clips = clip_requests(paths, folders);
    let clip_sources = s.reply_media_sources(session, &clips, cfg.lookup);
    let wire_toggle = |btn: El, fk: String, gk: String, pause_sid: Option<String>| {
        btn.on_press(move |s: &mut S, tx: &mut Tx| {
            let active = pause_sid
                .clone()
                .or_else(|| s.active_session_id().map(str::to_owned));
            let store = s.media_store_mut();
            let now_folded = store.media_ui.toggle_fold(&fk);
            if now_folded {
                store.videos.pause_prefix(active.as_deref(), &gk);
                store.audio.pause_prefix(active.as_deref(), &gk);
            }
            if s.smooth_timeline() && !s.reduced_motion() {
                tx.animated();
            } else {
                tx.instant();
            }
        })
    };
    let wire_image = |tile: El, w: ImageTileWire, flight: rune::Spring| {
        let ImageTileWire {
            id,
            name,
            dir,
            resolved_src,
            image,
            size,
            retain,
        } = w;
        let dragged = Dragged::Markdown {
            directory: dir.clone(),
            src: resolved_src.clone(),
        };
        let message = if let Origin::Reply(id) = origin { id } else { None };
        let tile = menu::on_image::<S>(draggable::<S>(tile, dragged.clone()), dragged, message);
        let open_id = id.clone();
        tile.matched(id)
            .token_motion(flight)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                let _ = &retain;
                viewer::open_markdown_image(
                    s,
                    &open_id,
                    &name,
                    dir.as_deref(),
                    &resolved_src,
                    image.clone(),
                    Some(size),
                    tx,
                );
            })
    };
    let build_video =
        |i: usize, display: &str, path: &str, hint: Option<&str>, size: (f32, f32)| {
            store.videos.view_in_gallery(
                s,
                p,
                session,
                gallery_key,
                i,
                display,
                path,
                hint,
                cfg.lookup,
                size,
            )
        };
    let wire_more = |btn: El, fk: String| {
        let session = session.to_owned();
        let origin = origin.owned();
        btn.on_press(move |s: &mut S, tx: &mut Tx| {
            if s.reply_index(&session).is_some()
                && let Some(ids) = s.with_transcript(&session, |t| origin.messages(t)).flatten()
                && s.open_turn_media(&session, &ids, tx)
            {
                return;
            }
            s.media_store_mut().media_ui.expand(&fk);
            if s.smooth_timeline() && !s.reduced_motion() {
                tx.animated();
            } else {
                tx.instant();
            }
        })
    };
    let build_audio = |i: usize, display: &str, path: &str, hint: Option<&str>| {
        store.audio.view(
            s,
            p,
            session,
            gallery_key,
            i,
            display,
            path,
            hint,
            cfg.lookup,
        )
    };
    render_gallery_inner(
        p,
        ResolveItemsCtx {
            store,
            sid,
            dir,
            gallery_key,
            folders,
            lookup: cfg.lookup,
        },
        scope,
        paths,
        mentioned,
        cfg,
        width,
        show_toggle,
        clip_sources,
        &GalleryHooks {
            wire_toggle: &wire_toggle,
            flight: &|| viewer::flight(s),
            wire_image: &wire_image,
            build_video: &build_video,
            wire_more: &wire_more,
            build_audio: &build_audio,
        },
    )
}

type RenderGalleryFn<'a> =
    dyn Fn(&str, &[String], &[String], &HashMap<String, String>) -> Option<El> + 'a;

#[inline(never)]
fn reply_markdown_inner(
    row_key: &str,
    src: &str,
    cfg: &Config,
    skip: &[String],
    indexed: Option<&[super::index::ReplyAsset]>,
    render_gal: &RenderGalleryFn<'_>,
    render_slice: &dyn Fn(Range<usize>, &str) -> El,
) -> Option<El> {
    if !cfg.enabled {
        return None;
    }
    let (groups, folders) = reply_groups(src, skip, indexed);
    if groups.is_empty() {
        return None;
    }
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn reply_markdown<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    row_key: &str,
    src: &str,
    cfg: &Config,
    skip: &[String],
    message: Option<&str>,
    width: f32,
    render_slice: impl Fn(Range<usize>, &str) -> El,
) -> Option<El> {
    let indexed = message.and_then(|id| s.reply_index(session).map(|index| index.message(id)));
    let cfg = &Config { lookup: indexed.is_none() && cfg.lookup, ..*cfg };
    let render_gal =
        |gkey: &str, paths: &[String], mentioned: &[String], folders: &HashMap<String, String>| {
            render_gallery(
                s, p, session, gkey, row_key, paths, mentioned, folders, cfg, width, true, Origin::Reply(message),
            )
        };
    reply_markdown_inner(row_key, src, cfg, skip, indexed, &render_gal, &render_slice)
}

/// Renders the finished turn's summary media gallery above the turn footer
/// (`TurnMediaGallery`, `packages/session-ui/src/media/turn-gallery.tsx`).
pub(crate) fn turn_gallery<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    media: &TurnMediaFiles,
    cfg: &Config,
    width: f32,
) -> Option<El> {
    let cfg = &Config { lookup: s.reply_index(session).is_none() && cfg.lookup, ..*cfg };
    with_prefixed_key("turn:", &media.id, |scope| {
        with_prefixed_key("turn-media-", &media.id, |gkey| {
            render_gallery(
                s,
                p,
                session,
                gkey,
                scope,
                &media.paths,
                &media.paths,
                &media.folders,
                cfg,
                width,
                false,
                Origin::Turn(&media.id),
            )
        })
    })
    .map(|el| el.mt(4.0).mb(12.0))
}
