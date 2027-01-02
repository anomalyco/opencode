//! Non-generic reply-strip scanning, lightbox resolution polling, and viewer chrome helpers
//! outlined from [`super`].

use opencode_kit::model::Transcript;
use rune::{El, Spring, SpringPair, SurfaceFit, Transition, el};

use super::super::MediaStore;
use super::{
    GalleryItem, GalleryStrip, Resolution, ResolutionEvent, Viewing, find_item_from,
    find_tool_files, markdown_images, natural_of, push_attachments, push_media_images,
};
use crate::palette::Pal;

pub(super) struct ReplyStripCtx<'a> {
    pub(super) index: Option<&'a crate::media::index::ReplyIndex>,
    pub(super) directory: Option<&'a str>,
    pub(super) transcript_media: bool,
    pub(super) knobs: &'a rune_knobs::Knobs,
    pub(super) detail: crate::detail::Detail,
    pub(super) line_hold: &'a crate::line_reveal::Hold,
    pub(super) md: &'a super::super::markdown::MdStore,
}

#[inline(never)]
pub(super) fn reply_strip_in(
    t: &Transcript,
    proj: &crate::timeline::Projection,
    ctx: &ReplyStripCtx<'_>,
    target_id: &str,
    chips: &dyn Fn(&str) -> Option<String>,
) -> Option<GalleryStrip> {
    let mut reply_items: Vec<GalleryItem> = Vec::new();
    let mut found: Option<usize> = None;
    for row in proj.iter() {
        match &row.content {
            crate::timeline::RowContent::User { .. }
            | crate::timeline::RowContent::UserImages { .. }
            | crate::timeline::RowContent::Pending { .. }
            | crate::timeline::RowContent::Compaction { .. }
            | crate::timeline::RowContent::CompactionQueued(_)
            | crate::timeline::RowContent::ForkOrigin(_) => {
                if let Some(at) = found {
                    return (reply_items.len() >= 2).then(|| GalleryStrip {
                        items: reply_items.into(),
                        at,
                    });
                }
                reply_items.clear();
            }
            crate::timeline::RowContent::TurnText { message, part, .. } => {
                if let Some(opencode_kit::model::Message::Assistant(a)) = t.messages.get(*message)
                    && let Some(opencode_kit::model::Part::Text { text: body }) = a.parts.get(*part)
                {
                    let body_cow = body.as_cow();
                    let body = ctx
                        .line_hold
                        .paced(&t.session, &a.id, *part)
                        .filter(|&n| body_cow.is_char_boundary(n))
                        .map_or(body_cow.as_ref(), |n| &body_cow[..n]);
                    let chipped = chips(body);
                    let src = chipped.as_deref().unwrap_or(body);
                    let before = reply_items.len();
                    if src.contains("![") {
                        markdown_images(&row.key, ctx.directory, src, &mut reply_items);
                    }
                    if ctx.transcript_media && (src.contains('`') || ctx.index.is_some_and(|i| i.contains(&a.id))) {
                        let cfg = crate::media::Config::read(true, ctx.knobs);
                        let skip = if cfg.dedupe == crate::media::Dedupe::Tools {
                            let range = crate::media::turn::turn_range(t, *message);
                            crate::media::turn::turn_tool_media(&t.messages[range], ctx.detail)
                        } else {
                            Vec::new()
                        };
                        let (groups, folders) =
                            crate::media::parse::reply_groups(src, &skip, ctx.index.map(|index| index.message(&a.id)));
                        if cfg.placement == crate::media::Placement::Reply {
                            let gkey = format!("{}-media-end", row.key);
                            for g in &groups {
                                push_media_images(
                                    ctx.md,
                                    ctx.directory,
                                    ctx.index.is_none() && cfg.lookup,
                                    &gkey,
                                    &g.paths,
                                    &folders,
                                    &mut reply_items,
                                );
                            }
                        } else {
                            for (idx, g) in groups.iter().enumerate() {
                                let gkey = format!("{}-media-{idx}", row.key);
                                push_media_images(
                                    ctx.md,
                                    ctx.directory,
                                    ctx.index.is_none() && cfg.lookup,
                                    &gkey,
                                    &g.paths,
                                    &folders,
                                    &mut reply_items,
                                );
                            }
                        }
                    }
                    found = found.or_else(|| find_item_from(&reply_items, before, target_id));
                }
            }
            crate::timeline::RowContent::TurnFooter {
                reply: Some(reply),
                interrupted: false,
                ..
            } if ctx.transcript_media => {
                let cfg = crate::media::Config::read(true, ctx.knobs);
                if cfg.turn {
                    let idx = *reply as usize;
                    let range = crate::media::turn::turn_range(t, idx);
                    let last_text = crate::timeline::parts::last_reply_text(&t.messages[idx])
                        .filter(|p| p.may_have_tick() || ctx.index.is_some())
                        .map_or(
                            std::borrow::Cow::Borrowed(""),
                            opencode_kit::model::ProseText::as_cow,
                        );
                    if let Some(media) = crate::media::turn::gallery_for_turn(
                        crate::media::turn::turn_id(t, idx),
                        &t.messages[range],
                        &last_text,
                        &cfg,
                        ctx.detail,
                        ctx.index,
                    ) {
                        let before = reply_items.len();
                        let gkey = format!("turn-media-{}", media.id);
                        push_media_images(
                            ctx.md,
                            ctx.directory,
                            ctx.index.is_none() && cfg.lookup,
                            &gkey,
                            &media.paths,
                            &media.folders,
                            &mut reply_items,
                        );
                        found = found.or_else(|| find_item_from(&reply_items, before, target_id));
                    }
                }
            }
            crate::timeline::RowContent::ToolImages { start, end, tools } => {
                let (start, end) = (
                    *start as usize,
                    proj.turn_bounds(*start as usize, *end as usize, false).0,
                );
                let slice = t
                    .messages
                    .get(start..end.min(t.messages.len()))
                    .unwrap_or(&[]);
                let key = tools.first().map_or_else(
                    || "tool-images".to_owned(),
                    |id| format!("tool-images-{id}"),
                );
                let named = if ctx.transcript_media
                    && crate::media::Config::read(true, ctx.knobs).dedupe
                        == crate::media::Dedupe::Reply
                {
                    crate::media::turn::turn_media(slice, "", &[])
                } else {
                    Vec::new()
                };
                let mut idx = 0usize;
                for tool_id in tools {
                    if let Some(files) = find_tool_files(slice, tool_id) {
                        let shown = if ctx.transcript_media {
                            crate::media::turn::shown_tool_images(&files, &named)
                        } else {
                            files.iter().collect()
                        };
                        push_attachments(
                            &key,
                            shown,
                            &mut idx,
                            target_id,
                            &mut found,
                            &mut reply_items,
                        );
                    }
                }
            }
            crate::timeline::RowContent::Turn {
                start, end, detail, ..
            } => {
                let crate::timeline::TurnRowKind::Calls {
                    kind: crate::turns::Calls::One,
                    group,
                    ..
                } = &detail.kind
                else {
                    continue;
                };
                let (end, _) = proj.turn_bounds(*start, *end, false);
                if let Some(first_loc) = group.first() {
                    let msg_idx = *start + first_loc.entry as usize;
                    let slice_end = (msg_idx + 1).min(end).min(t.messages.len());
                    if let Some(slice) = t.messages.get(*start..slice_end)
                        && let Some(step) = first_loc.step(slice)
                        && let Some(tool) = step.tool_ref()
                        && !crate::tools::media::own_media(tool.name, tool.status, tool.payload)
                    {
                        let key = format!("step-images-{}", tool.id);
                        let named = if ctx.transcript_media
                            && crate::media::Config::read(true, ctx.knobs).dedupe
                                == crate::media::Dedupe::Reply
                        {
                            let range = crate::media::turn::turn_range(t, msg_idx);
                            crate::media::turn::turn_media(&t.messages[range], "", &[])
                        } else {
                            Vec::new()
                        };
                        let files = crate::images::shown_tool_files(tool.name, tool.payload, tool.files);
                        let shown = if ctx.transcript_media {
                            crate::media::turn::shown_tool_images(&files, &named)
                        } else {
                            files.iter().collect()
                        };
                        let mut idx = 0usize;
                        push_attachments(
                            &key,
                            shown,
                            &mut idx,
                            target_id,
                            &mut found,
                            &mut reply_items,
                        );
                    }
                }
            }
            _ => {}
        }
    }
    found.and_then(|at| {
        (reply_items.len() >= 2).then(|| GalleryStrip {
            items: reply_items.into(),
            at,
        })
    })
}

#[inline(never)]
pub(super) fn viewing_in(store: &MediaStore, strip: GalleryStrip) -> Option<Viewing> {
    match strip.items.get(strip.at)?.clone() {
        GalleryItem::Attachment { id, file } => {
            let fallback = store
                .image(&file)
                .filter(|img| img.is_ready() && img.error().is_none())?;
            Some(Viewing::for_attachment(
                store,
                id,
                file,
                fallback,
                Some(strip),
            ))
        }
        GalleryItem::Markdown {
            id,
            name,
            directory,
            src,
        } => {
            let md = &store.markdown;
            let fallback = md
                .image(directory.as_deref(), &src)
                .filter(|img| img.is_ready() && img.error().is_none())?;
            Some(Viewing::for_markdown(
                md,
                id,
                name,
                directory,
                src,
                fallback,
                None,
                Some(strip),
            ))
        }
    }
}

#[inline(never)]
pub(super) fn next_strip_viewing(store: &MediaStore, left: bool) -> Option<Viewing> {
    let strip = store.viewing.as_ref().and_then(|v| v.strip.clone())?;
    let at = |j| {
        viewing_in(
            store,
            GalleryStrip {
                at: j,
                ..strip.clone()
            },
        )
    };
    if left {
        (0..strip.at).rev().find_map(at)
    } else {
        (strip.at + 1..strip.items.len()).find_map(at)
    }
}

#[inline(never)]
pub(super) fn poll_resolution_event(
    store: &MediaStore,
) -> Option<(ResolutionEvent, Option<[u32; 2]>)> {
    match store.viewing.as_ref().map(|v| (&v.resolution, &v.dragged)) {
        Some((Resolution::Fetching { .. }, dragged)) => {
            let (load, nat) = match dragged {
                super::super::Dragged::File(f) => (store.full_load(f), store.natural_size(f)),
                super::super::Dragged::Markdown { directory, src } => (
                    store.markdown.full_load(directory.as_deref(), src),
                    store.markdown.natural_size(directory.as_deref(), src),
                ),
            };
            match load {
                super::super::FullLoad::Fetching => None,
                settled => Some((ResolutionEvent::Refetched(settled), nat)),
            }
        }
        Some((Resolution::Decoding { full, .. }, _)) if full.is_ready() => {
            Some((ResolutionEvent::DecodeSettled, None))
        }
        _ => None,
    }
}

#[inline(never)]
pub(super) fn apply_resolution_event(
    store: &mut MediaStore,
    ev: ResolutionEvent,
    nat: Option<[u32; 2]>,
) -> (bool, bool) {
    let mut size_changed = false;
    let promoted = store.viewing.as_mut().is_some_and(|v| {
        let before = natural_of(v);
        if v.natural.is_none() {
            v.natural = nat;
        }
        let did = v.resolution.step(ev);
        size_changed = natural_of(v) != before;
        did || size_changed
    });
    (promoted, size_changed)
}

#[inline(never)]
pub(super) fn rect_in_port(home: Option<[f32; 4]>, port: Option<[f32; 4]>) -> bool {
    let (Some(home), Some(port)) = (home, port) else {
        return false;
    };
    home[0] >= port[0] - 0.5
        && home[1] >= port[1] - 0.5
        && home[0] + home[2] <= port[0] + port[2] + 0.5
        && home[1] + home[3] <= port[1] + port[3] + 0.5
}

#[inline(never)]
pub(super) fn viewer_scrim_and_picture(
    p: &Pal,
    v: &Viewing,
    store: &MediaStore,
    flight: Spring,
    fade: SpringPair,
) -> (El, El, [f32; 2]) {
    let scrim = el()
        .key("image-viewer-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(p.scrim)
        .transition(Transition::opacity().springs(fade));
    let shown = v.resolution.shown();
    let natural = natural_of(v).map_or([1.0, 1.0], |[w, h]| [w as f32, h as f32]);
    let kit = crate::palette::kit(p);
    let arrive = Transition::scale(0.96).springs(fade);
    let picture = el()
        .key("image-viewer-picture")
        .w_full()
        .h_full()
        .radius(kit.radius.md * store.zoom.view().scale)
        .matched(v.id.clone())
        .token_motion(flight)
        .pixels_fit(shown.pixels(), SurfaceFit::Fill)
        .transition(arrive);
    let picture = if store.zoom.gliding() {
        picture
    } else {
        picture.animated_changes()
    };
    (scrim, picture, natural)
}
