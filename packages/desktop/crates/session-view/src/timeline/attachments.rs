//! A sent prompt's attachments, over its bubble, as Desktop's user message draws them
//! (`session-ui/src/message/message-content.tsx:505-648`, `message-part.css:26-125`,
//! `attachment-card.css`): first the files it named by path (`metadata.attachments`) as cards,
//! then its own files: an image as a 132×88 thumbnail that opens the viewer, anything else as a
//! card that shows the file. 8 apart, wrapping, flush right in the bubble's `min(82%, 64ch)`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use opencode_kit::model::{self, Assistant, Attachment, Message, Part};
use opencode_ui::virtual_key::{format_index_key, with_prefixed_key};
use rune::{El, FileDialogOptions, SurfaceFit, Tx, col, el, icon, row, text};

use crate::TimelineHost;
use crate::composer::attachments::{card_ink, card_slot, file_subtitle, path_subtitle};
use crate::images::{Fetched, OUTLINE_PHOTO, Strip, opens};
use crate::palette::Pal;
use crate::style::{UI, bubble_max};

/// All image states share one footprint (OpenCode 26f2522e60, `message-part.css`, `message-content.tsx`).
const THUMB: (f32, f32) = (132.0, 88.0);

/// Whether prompt `id` has anything [`view`] draws.
pub fn any(id: &str) -> bool {
    !model::user_files(id).is_empty() || !opencode_kit::mention::user_path_attachments(id).is_empty()
}

mod ops {
    use std::sync::Arc;

    use opencode_kit::model::Attachment;
    use rune::El;

    use super::{file_card, thumb};
    use crate::TimelineHost;
    use crate::palette::Pal;
    use crate::working::Fades;

    pub(super) trait AttachmentsOps: 'static {
        fn reduced_motion(&self) -> bool;
        fn clock(&self) -> f64;
        fn fades(&self) -> &Fades;
        fn thumb(&self, p: &Pal, message: &str, files: &Arc<[Attachment]>, i: usize) -> El;
        fn file_card(&self, card: El, i: usize, f: &Attachment) -> El;
    }

    const _: Option<&dyn AttachmentsOps> = None;

    impl<S: TimelineHost> AttachmentsOps for S {
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn clock(&self) -> f64 { <S as TimelineHost>::clock(self) }
        fn fades(&self) -> &Fades { &<S as TimelineHost>::working_state(self).fades }
        fn thumb(&self, p: &Pal, message: &str, files: &Arc<[Attachment]>, i: usize) -> El { thumb(self, p, message, files, i) }
        fn file_card(&self, card: El, i: usize, f: &Attachment) -> El { file_card::<S>(card, i, f) }
    }
}

#[inline]
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, id: &str) -> Option<El> {
    crate::composer::attachments::split_bridge::timeline_view(s, p, id)
}

#[inline]
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, id: &str) -> Option<El> {
    view_inner(s, p, id)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline(never)]
pub(crate) fn view_impl<S: TimelineHost>(s: &S, p: &Pal, id: &str) -> Option<El> {
    view_inner(s, p, id)
}

#[inline(never)]
fn view_inner(s: &dyn ops::AttachmentsOps, p: &Pal, id: &str) -> Option<El> {
    let files = model::user_files(id);
    let refs = opencode_kit::mention::user_path_attachments(id);
    if files.is_empty() && refs.is_empty() {
        return None;
    }
    let mut items = row().key("attachments").w_frac(0.82).max_w(bubble_max()).gap(8.0).flex_wrap().justify_end().items_start();
    // One tray count and one text-bearing card share an origin. A mixed
    // strip or a thumbnail has no such one-to-one handoff.
    let single = refs.len() + files.len() == 1 && !files.iter().any(|f| f.is_image());
    let delivery = if single && !s.reduced_motion() {
        s.fades().file_delivery(id, s.clock())
    } else { None };
    let delivered_card = |name: &str, mime: &str| {
        let sub = if mime == "application/pdf" {
            file_subtitle(p, "PDF".to_owned())
        } else {
            path_subtitle(p, name, mime == opencode_kit::prompt::DIRECTORY_MIME)
        };
        let card = card_ink(p, name, sub, delivery.as_ref().map(|d| &d.caption))
            .fill(p.hover).box_shadow(Pal::ring_in(p.border));
        match &delivery {
            Some(d) => card.origin(0.0, 0.0).live_scale(&d.grow).live_opacity(&d.surface),
            None => card,
        }
    };
    let mut key_buf = [0u8; 32];
    // A file or folder named by path shows as its card, its path on hover; the server reads it.
    for (i, r) in refs.iter().enumerate() {
        let key = format_index_key(b"ref-", i, &mut key_buf);
        items = items.child(delivered_card(&r.name, &r.mime).key(&*key).help(r.path.clone()));
    }
    for (i, f) in files.iter().enumerate() {
        items = items.child(if f.is_image() {
            s.thumb(p, id, &files, i)
        } else {
            let card = delivered_card(opencode_kit::path::basename(&f.name), &f.mime);
            s.file_card(card, i, f)
        });
    }
    if let Some(d) = delivery {
        // The real title stays first for launch_gated and never changes parent.
        // Bound long translations to the moving plate without shrinking the
        // departing glyphs on the first frame.
        let label = text(opencode_i18n::plural!("session.queue.attachments", 1))
            .key("delivery-count").font(UI).color(p.text).w_full().truncate_fade()
            .live_opacity(&d.count).live_blur(&d.soften);
        let overlay = row().pin(Some(0.0), Some(0.0), Some(0.0), None).justify_end()
            .inert().a11y_hidden().transition(rune::Transition::none())
            .child(card_slot().origin(0.0, 0.0).live_w_frac(&d.grow).clip_fade_x_edges(0.0, 8.0).child(label));
        items = items.child(overlay);
    }
    Some(row().w_full().justify_end().child(items))
}

/// An image: its picture cropped to fill, with a 0.5 hairline over it, opening the viewer.
/// Still loading it holds the same space; failed, the photo glyph in it, and a press
/// asks again (`attachment-media-machine.ts`, `message-file.ts`).
fn thumb<S: TimelineHost>(s: &S, p: &Pal, message: &str, files: &std::sync::Arc<[Attachment]>, i: usize) -> El {
    let f = &files[i];
    let store = s.media_store();
    let mut key_buf = [0u8; 32];
    let key = format_index_key(b"file-", i, &mut key_buf);
    let (w, h) = THUMB;
    let ring = el().key("ring").absolute(0.0, 0.0).size(w, h).radius(6.0).box_shadow(Pal::ring_in(p.border)).inert().a11y_hidden();
    let tile = el().key(&*key).label(f.name.clone()).size(w, h).radius(6.0).fill(p.layer2);
    let inner = match store.image_sized(f, 264.0) {
        Some(img) if !img.is_ready() => tile.child(ring),
        Some(img) if img.error().is_none() => {
            let thumb = tile.pixels_fit(img.pixels(), SurfaceFit::Fill).child(ring);
            let held = with_prefixed_key(&key, "-held", |k| el().key(k)).size(w, h);
            opens(s, thumb, held, Strip::new(format!("user-attachments:{message}"), files.clone(), i), img, Some(message))
        }
        None if store.fetched(f) == Some(Fetched::Loading) => tile.child(ring),
        _ => {
            let retry = f.clone();
            tile.role("button")
                .label(opencode_i18n::t!("ui.fileMedia.state.error", kind = opencode_i18n::t!("ui.fileMedia.kind.image")))
                .center()
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    s.media_store().retry(&retry);
                })
                .child(icon(&OUTLINE_PHOTO, 20.0).color(p.icon_faint))
                .child(ring)
        }
    };
    let mut flight_buf = [0u8; 32];
    let flight_key = format_index_key(b"thumb-flight-", i, &mut flight_buf);
    let shell = el().key(&*flight_key).size(w, h).radius(6.0);
    let shell = match s.working_state().fades.launched_epoch(message) {
        Some(epoch) => shell
            .matched(format!("composer-att-{epoch}-{}", crate::images::identity(f)))
            .matched_motion(opencode_ui::roll::SLIDE),
        None => shell,
    };
    shell.child(inner)
}

/// Anything else: its card, titled by its file name with its type under it, that shows the
/// file where it is, or saves it when it has no path here (`region.tsx` `openAttachment`).
fn file_card<S: TimelineHost>(card: El, i: usize, f: &Attachment) -> El {
    let file = f.clone();
    let mut key_buf = [0u8; 32];
    let key = format_index_key(b"file-", i, &mut key_buf);
    card
        .key(&*key)
        .role("button")
        .focusable(true)
        .help(f.name.clone())
        .on_press(move |s: &mut S, tx: &mut Tx| open(s, &file, tx))
}

fn open<S: TimelineHost>(s: &mut S, f: &Attachment, tx: &mut Tx) {
    let path = Path::new(&f.name);
    if path.is_absolute() && s.reveal_file(path) {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let Some(bytes) = s.media_store().bytes(f) else { return };
    #[cfg(target_arch = "wasm32")]
    if s.media_store().bytes(f).is_none() {
        return;
    }
    let name = opencode_kit::path::basename(&f.name);
    let options = FileDialogOptions { file_name: Some(if name.is_empty() { "attachment".into() } else { name.to_owned() }), ..Default::default() };
    #[cfg(not(target_arch = "wasm32"))]
    tx.save_file(options, move |_: &mut S, answer, _| {
        if let Ok(Some(path)) = answer
            && let Err(e) = std::fs::write(&path, &bytes)
        {
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("save attachment: {e}\n")).ok();
        }
    });
    #[cfg(target_arch = "wasm32")]
    tx.save_file(options, |_: &mut S, _, _| {});
}

const DEDUP_HASH_THRESHOLD: usize = 16;
const TOOL_INDEX_THRESHOLD: usize = 2;

/// Unique source tool call IDs in a folded group whose results carry displayable images, in step
/// order (`packages/session-ui/src/timeline-next/tools/context-group.tsx:370-373`).
pub(super) fn group_tool_image_ids(steps: &[crate::turns::Step<'_>]) -> Vec<String> {
    let mut tools: Vec<&str> = Vec::new();
    let mut seen: Option<HashSet<&str>> = None;
    for st in steps {
        if let Some(t) = st.tool_ref()
            && crate::images::shows_tool(t.name, t.payload, t.files)
        {
            let call_id = t.summary().raw_source_call_id().filter(|s| !s.is_empty()).unwrap_or(t.id);
            if seen.is_none() && tools.len() < DEDUP_HASH_THRESHOLD {
                if !tools.contains(&call_id) {
                    tools.push(call_id);
                }
                continue;
            }
            let set = seen.get_or_insert_with(|| {
                let mut set = HashSet::with_capacity(tools.len() + 1);
                set.extend(tools.iter().copied());
                set
            });
            if set.insert(call_id) {
                tools.push(call_id);
            }
        }
    }
    tools.into_iter().map(str::to_owned).collect()
}

fn message_step(m: &Message) -> Option<&Assistant> {
    match m {
        Message::Assistant(a) => Some(a),
        Message::Note { step, .. } => Some(step),
        _ => None,
    }
}

fn find_tool_files<'a>(messages: &'a [Message], tool_id: &str) -> Option<Cow<'a, [Attachment]>> {
    messages.iter().find_map(|m| {
        message_step(m)?.parts.iter().find_map(|part| match part {
            Part::Tool(t) if &*t.id == tool_id => {
                Some(crate::images::shown_tool_files(&t.name, &t.payload, t.files()))
            }
            _ => None,
        })
    })
}

/// Visits the first matching `Part::Tool` slice in `messages` for each ID in `tools`,
/// preserving `tools` order (including `Some(&[])` hits and `None` misses).
fn for_each_tool_files(
    messages: &[Message],
    tools: &[String],
    visit: &mut dyn FnMut(Option<&[Attachment]>),
) {
    if messages.is_empty() || tools.len() <= TOOL_INDEX_THRESHOLD {
        for tool_id in tools {
            let found = find_tool_files(messages, tool_id);
            visit(found.as_deref());
        }
        return;
    }
    let mut index: HashMap<&str, Option<Cow<'_, [Attachment]>>> = HashMap::with_capacity(tools.len());
    for tool_id in tools {
        index.insert(tool_id.as_str(), None);
    }
    let mut remaining = index.len();
    'messages: for m in messages {
        let Some(step) = message_step(m) else { continue };
        for part in &step.parts {
            if let Part::Tool(t) = part
                && let Some(slot) = index.get_mut(&*t.id)
                && slot.is_none()
            {
                *slot = Some(crate::images::shown_tool_files(&t.name, &t.payload, t.files()));
                remaining -= 1;
                if remaining == 0 {
                    break 'messages;
                }
            }
        }
    }
    for tool_id in tools {
        visit(index.get(tool_id.as_str()).and_then(Option::as_deref));
    }
}

/// Content/identity fingerprint of the attachment slices matched by `tools` in `messages`.
pub(super) fn tool_images_stamp(messages: &[Message], tools: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    for_each_tool_files(messages, tools, &mut |found| match found {
        Some(files) => {
            (true, files.len()).hash(&mut h);
            for f in files {
                (f.mime.as_str(), f.name.as_str(), f.bytes.as_ptr() as usize, f.bytes.len(), f.media.as_deref()).hash(&mut h);
            }
        }
        None => false.hash(&mut h),
    });
    h.finish()
}

/// One combined gallery for all image-returning tool calls in a group, placed `--timeline-gap-s`
/// (16 pt) below the group row's 6 pt bottom overhang (`timeline-next.css:757-759`,
/// `context-group.tsx:370-373`).
pub(super) fn tool_images<S: TimelineHost>(s: &S, p: &Pal, messages: &[Message], tools: &[String]) -> El {
    let files: Cow<'_, [Attachment]> = if let [only] = tools {
        find_tool_files(messages, only).unwrap_or(Cow::Borrowed(&[]))
    } else {
        let mut combined = Vec::new();
        for_each_tool_files(messages, tools, &mut |found| {
            if let Some(f) = found {
                combined.extend(f.iter().cloned());
            }
        });
        Cow::Owned(combined)
    };
    let cfg = crate::media::Config::read(s.transcript_media(), s.knobs());
    let named = if cfg.enabled && cfg.dedupe == crate::media::Dedupe::Reply {
        crate::media::turn::turn_media(messages, "", &[])
    } else {
        Vec::new()
    };
    let render = |key: &str| crate::media::tools::gallery_for_tool(s, p, key, &files, &named);
    let gallery = match tools.first() {
        Some(id) => with_prefixed_key("tool-images-", id, render),
        None => render("tool-images"),
    };
    gallery.map_or_else(col, |g| g.pt(super::rhythm::S - super::rhythm::LINE_INSET))
}
