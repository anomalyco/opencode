//! A sent prompt's attachments, over its bubble, as Desktop's user message draws them
//! (`session-ui/src/message/message-content.tsx:505-648`, `message-part.css:26-125`,
//! `attachment-card.css`): first the files it named by path (`metadata.attachments`) as cards,
//! then its own files: an image as a 132×88 thumbnail that opens the viewer, anything else as a
//! card that shows the file. 8 apart, wrapping, flush right in the bubble's `min(82%, 64ch)`.

use std::borrow::Cow;
use std::path::Path;

use opencode_kit::model::{self, Attachment, Message, Part};
use rune::{El, FileDialogOptions, SurfaceFit, Tx, col, el, icon, row, text};

use crate::TimelineHost;
use crate::composer::attachments::{card, path_card, secret_card, type_label};
use crate::images::{Fetched, OUTLINE_PHOTO, Strip, opens};
use crate::palette::Pal;
use crate::style::{BUBBLE_MAX, UI};

/// All image states share one footprint (OpenCode 26f2522e60, `message-part.css`, `message-content.tsx`).
const THUMB: (f32, f32) = (132.0, 88.0);

/// Whether prompt `id` has anything [`view`] draws.
pub fn any(id: &str) -> bool {
    !model::user_files(id).is_empty()
        || !opencode_kit::mention::user_path_attachments(id).is_empty()
        || !model::user_secrets(id).is_empty()
}

pub fn view<S: TimelineHost>(s: &S, p: &Pal, id: &str) -> Option<El> {
    let files = model::user_files(id);
    let refs = opencode_kit::mention::user_path_attachments(id);
    let secrets = model::user_secrets(id);
    if files.is_empty() && refs.is_empty() && secrets.is_empty() {
        return None;
    }
    let mut items = row().key("attachments").w_frac(0.82).max_w(BUBBLE_MAX).gap(8.0).flex_wrap().justify_end().items_start();
    let fades = &s.working_state().fades;
    let delivery = fades.delivery.borrow();
    // Rune lowers the gate when it captures a real source, before building
    // this row. A missing tray row or a later scroll-in gets ordinary cards.
    let flight = delivery.as_deref().filter(|d| {
        d.prompt.as_ref() == id && fades.launched(id) && fades.pending_gate.get() == 0.0
            && secrets.is_empty() && !s.reduced_motion()
    });
    let mut count = flight.map(|_| refs.len() + files.len());
    let mut arrive = |card: El| {
        let Some(d) = flight else { return card };
        let card = card.transition(rune::Transition::none()).live_opacity(&d.cards);
        let Some(n) = count.take() else { return card };
        // Same localized line as queue/view/row.rs. Pin it to the first title's
        // inset, after the actual card: launch_gated anchors on the first text.
        let label = text(opencode_i18n::plural!("session.queue.attachments", n))
            .font(UI).color(p.text).absolute(8.0, 8.0).truncate_fade()
            .inert().a11y_hidden().transition(rune::Transition::none())
            .live_opacity(&d.count).live_blur(&d.soften);
        col().transition(rune::Transition::none()).child(card).child(label)
    };
    // Attached write-only environment secrets show first (`message-content.tsx:539-548`).
    for (i, sec) in secrets.iter().enumerate() {
        items = items.child(secret_card(p, &sec.name, sec.scope, false).key(format!("secret-{i}")));
    }
    // A file or folder named by path shows as its card, its path on hover; the server reads it.
    for (i, r) in refs.iter().enumerate() {
        items = items.child(arrive(path_card(p, r)).key(format!("ref-{i}")).help(r.path.clone()));
    }
    for (i, f) in files.iter().enumerate() {
        items = items.child(if f.is_image() { thumb(s, p, id, &files, i) } else { file_card::<S>(p, i, f, &mut arrive) });
    }
    Some(row().w_full().justify_end().child(items))
}

/// An image: its picture cropped to fill, with a 0.5 hairline over it, opening the viewer.
/// Still loading it holds the same space; failed, the photo glyph in it, and a press
/// asks again (`attachment-media-machine.ts`, `message-file.ts`).
fn thumb<S: TimelineHost>(s: &S, p: &Pal, message: &str, files: &std::sync::Arc<[Attachment]>, i: usize) -> El {
    let f = &files[i];
    let store = s.media_store();
    let key = format!("file-{i}");
    let image = store.image_sized(f, 264.0).filter(|img| img.error().is_none());
    let (w, h) = THUMB;
    let ring = el().key("ring").absolute(0.0, 0.0).size(w, h).radius(6.0).box_shadow(Pal::ring_in(p.border)).inert();
    let tile = el().key(key.clone()).label(f.name.clone()).size(w, h).radius(6.0).fill(p.layer2);
    let inner = match image {
        Some(img) => {
            let thumb = tile.pixels_fit(img.pixels(), SurfaceFit::Fill).child(ring);
            let held = el().key(format!("{key}-held")).size(w, h);
            opens(s, thumb, held, Strip::new(format!("user-attachments:{message}"), files.clone(), i), img, Some(message))
        }
        None if store.fetched(f) == Some(Fetched::Loading) => tile.child(ring),
        None => {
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
    let shell = el().key(format!("thumb-flight-{i}")).size(w, h).radius(6.0);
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
fn file_card<S: TimelineHost>(p: &Pal, i: usize, f: &Attachment, arrive: &mut dyn FnMut(El) -> El) -> El {
    let name = opencode_kit::path::basename(&f.name).to_owned();
    let label = if f.mime == "application/pdf" { "PDF".to_owned() } else { type_label(&f.name) };
    let file = f.clone();
    arrive(card(p, &name, label))
        .key(format!("file-{i}"))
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
    let Some(bytes) = s.media_store().bytes(f) else { return };
    let name = opencode_kit::path::basename(&f.name);
    let options = FileDialogOptions { file_name: Some(if name.is_empty() { "attachment".into() } else { name.to_owned() }), ..Default::default() };
    tx.save_file(options, move |_: &mut S, answer, _| {
        if let Ok(Some(path)) = answer
            && let Err(e) = std::fs::write(&path, &bytes)
        {
            eprintln!("save attachment: {e}");
        }
    });
}

/// Unique source tool call IDs in a folded group whose results carry displayable images, in step
/// order (`packages/session-ui/src/timeline-next/tools/context-group.tsx:370-373`).
pub(super) fn group_tool_image_ids(steps: &[crate::turns::Step<'_>]) -> Vec<String> {
    let mut tools = Vec::new();
    for st in steps {
        if let Some(t) = st.tool_ref()
            && crate::images::shows(t.files)
        {
            let call_id = t.summary().raw_source_call_id().filter(|s| !s.is_empty()).unwrap_or(t.id);
            if !tools.iter().any(|existing: &String| existing == call_id) {
                tools.push(call_id.to_owned());
            }
        }
    }
    tools
}

/// One combined gallery for all image-returning tool calls in a group, placed `--timeline-gap-s`
/// (16 pt) below the group row's 6 pt bottom overhang (`timeline-next.css:757-759`,
/// `context-group.tsx:370-373`).
pub(super) fn tool_images<S: TimelineHost>(s: &S, p: &Pal, messages: &[Message], tools: &[String]) -> El {
    let find = |tool_id: &str| -> Option<&[Attachment]> {
        messages.iter().find_map(|m| {
            let step = match m {
                Message::Assistant(a) => Some(a),
                Message::Note { step, .. } => Some(&**step),
                _ => None,
            };
            step?.parts.iter().find_map(|part| match part {
                Part::Tool(t) if &*t.id == tool_id => Some(t.files()),
                _ => None,
            })
        })
    };
    let files: Cow<'_, [Attachment]> = if let [only] = tools {
        Cow::Borrowed(find(only).unwrap_or(&[]))
    } else {
        let mut combined = Vec::new();
        for tool_id in tools {
            if let Some(f) = find(tool_id) {
                combined.extend(f.iter().cloned());
            }
        }
        Cow::Owned(combined)
    };
    let key = tools.first().map_or_else(|| "tool-images".to_owned(), |id| format!("tool-images-{id}"));
    let cfg = crate::media::Config::read(s.transcript_media(), s.knobs());
    let named = if cfg.enabled && cfg.dedupe == crate::media::Dedupe::Reply {
        crate::media::turn::turn_media(messages, "", &[])
    } else {
        Vec::new()
    };
    crate::media::tools::gallery_for_tool(s, p, &key, &files, &named)
        .map_or_else(col, |g| g.pt(super::rhythm::S - super::rhythm::LINE_INSET))
}
