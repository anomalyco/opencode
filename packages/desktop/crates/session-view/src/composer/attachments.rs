//! Composer attachment encoding, clipboard media, file helpers, and thumbnail/file chip row (`p254`).

pub mod audio;

use std::path::Path;

use opencode_kit::model::{Attachment, Message, Transcript};
use rune::{ClipboardContent, El, Live, ScrollPos, SurfaceFit, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::ComposerHost;
use crate::focus::FocusExt;
use crate::images::{Fetched, Strip, identity, opens};
use crate::palette::Pal;
use crate::user_parts::{CARD_SUBTITLE, CARD_TITLE};

/// The server's cap on one inline attachment (20 MB).
pub const MAX_BYTES: usize = 20 << 20;

/// The MIME type by extension of media the model reads natively, else `None`.
pub fn native_mime(path: &Path) -> Option<&'static str> {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        Some("pdf") => Some("application/pdf"),
        Some(ext) => audio::mime_for_extension(ext),
        None => None,
    }
}

/// Like [`native_mime`], filtered to modalities the selected model reads natively
/// (`packages/app/src/composer/attachments/attachments.ts` `native`), extended to audio that
/// the server can forward (`packages/core/src/session/model-request.ts` `unsupportedMedia`).
pub fn native_mime_for(path: &Path, input: crate::pickers::AttachmentInput) -> Option<&'static str> {
    match native_mime(path)? {
        "application/pdf" if input.pdf => Some("application/pdf"),
        m if m.starts_with("image/") && input.image => Some(m),
        m if m.starts_with("audio/") && input.audio => Some(m),
        _ => None,
    }
}

/// `attachmentMime`: native media by extension; otherwise text when the first 4 KB has no NUL
/// and few control bytes, else binary.
pub fn mime_for(path: &Path, head: &[u8]) -> &'static str {
    if let Some(m) = native_mime(path) {
        return m;
    }
    let control = head.iter().filter(|&&b| b < 9 || (b > 13 && b < 32)).count();
    if head.contains(&0) || (!head.is_empty() && control as f32 / head.len() as f32 > 0.3) {
        return "application/octet-stream";
    }
    "text/plain"
}

pub fn name_of(path: &Path) -> String {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_owned()
}

/// Reads up to 4 KB from `path` for MIME sniffing.
pub fn head(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut buf = Vec::with_capacity(4096);
    std::fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut buf))
        .map_err(|e| format!("{}: {e}", name_of(path)))?;
    Ok(buf)
}

/// Loads a native media file small enough to travel inline.
pub fn from_path(path: &Path) -> Result<Attachment, String> {
    let name = name_of(path);
    let mime = native_mime(path).ok_or_else(|| format!("{name} doesn't go inline"))?;
    let bytes = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
    if bytes.len() > MAX_BYTES {
        return Err(format!("{name} is over 20 MB"));
    }
    Ok(Attachment { mime: mime.into(), name, bytes: bytes.into(), media: None })
}

pub use opencode_kit::prompt::{attachment_inputs as inputs, path_lines};

/// Whether the clipboard carries rich text (plain text plus RTF), as Word, Excel and other Office
/// apps put beside a rendered image. Browsers' "Copy image" can put plain text and HTML beside
/// the image, but never RTF (`shouldHandlePasteAsAttachment`, `opencode#68197`).
pub fn is_rich_text_paste(content: &ClipboardContent) -> bool {
    !content.text().is_empty()
        && (content.rtf().is_some()
            || content
                .offered_types()
                .iter()
                .any(|t| t.eq_ignore_ascii_case("text/rtf") || t.eq_ignore_ascii_case("application/rtf")))
}

/// Plain/HTML clipboard text kept as a fallback while an async media format read runs.
pub struct FallbackText {
    pub text: String,
    pub html: Option<String>,
    pub own_pills: bool,
}

impl FallbackText {
    /// Captures text and optional HTML when `content` carries non-empty plain text.
    pub fn from_content(content: &ClipboardContent) -> Option<Self> {
        (!content.text().is_empty()).then(|| Self {
            text: content.text().to_owned(),
            html: content.html().map(str::to_owned),
            own_pills: content.has_own_pills(),
        })
    }

    /// Inserts the saved text (or rich HTML, preserving Rune mention pills) at the caret.
    pub fn apply<S: ComposerHost>(self, s: &mut S, tx: &mut Tx) {
        let edit = s.composer_edit_mut();
        match self.html.as_deref().filter(|_| edit.is_rich() && !edit.is_secure()) {
            Some(html) if self.own_pills => {
                edit.paste_html_with_pills(html, &self.text);
            }
            Some(html) => {
                edit.paste_html(html, &self.text);
            }
            None => {
                edit.paste(&self.text);
            }
        }
        edit.mark_edited();
        tx.animated();
        s.composer_on_change(tx);
    }
}

/// Supported inline image clipboard format names across Linux (MIME), macOS (UTI), and Windows
/// (registered names), ordered from lossless/preferred to fallback.
const IMAGE_FORMATS: &[(&[&str], &str, &str)] = &[
    (&["image/png", "public.png", "png"], "image/png", "png"),
    (&["image/webp", "org.webmproject.webp", "webp"], "image/webp", "webp"),
    (&["image/jpeg", "image/jpg", "public.jpeg", "jfif"], "image/jpeg", "jpg"),
    (&["image/gif", "com.compuserve.gif", "gif"], "image/gif", "gif"),
];

/// Picks the highest-priority natively attachable image format advertised in `offered`, returning
/// `(raw_offered_name, canonical_mime, extension)`.
pub fn clipboard_image_format(offered: &[String]) -> Option<(String, &'static str, &'static str)> {
    for &(aliases, mime, ext) in IMAGE_FORMATS {
        if let Some(found) = offered.iter().find(|entry| {
            let ty = entry.split(';').next().unwrap_or_default().trim();
            aliases.iter().any(|alias| ty.eq_ignore_ascii_case(alias))
        }) {
            return Some((found.clone(), mime, ext));
        }
    }
    None
}

/// Validates magic header bytes for raw clipboard image payloads (non-empty).
pub fn has_image_magic(mime: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    match mime {
        "image/png" => bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && &bytes[12..16] == b"IHDR",
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// Validates size (`1..=MAX_BYTES`) and magic header bytes for raw clipboard image payloads.
pub fn valid_image_bytes(mime: &str, bytes: &[u8]) -> bool {
    bytes.len() <= MAX_BYTES && has_image_magic(mime, bytes)
}

/// Result of attempting to attach clipboard files or pasted media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteOutcome {
    Attached,
    /// Rejected with a user-visible toast (e.g. >20 MiB or non-vision model); do not fall through
    /// to another image decoder or double-toast.
    Rejected,
    Unhandled,
}

/// Picks the lowest unused `pasted-image-N.<ext>` name across `existing`.
pub fn next_pasted_image_name(existing: &[Attachment], ext: &str) -> String {
    next_pasted_name("image", ext, |name| existing.iter().any(|a| a.name == name))
}

/// Clipboard bytes have no filename; reuse an available number when a chip is removed.
pub fn next_pasted_name(kind: &str, ext: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut n = 1usize;
    loop {
        let candidate = format!("pasted-{kind}-{n}.{ext}");
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Attaches decoded or raw clipboard image bytes as the lowest unused `pasted-image-N.<ext>`,
/// enforcing the 20 MiB inline limit and the selected model's vision support with a clear toast.
pub fn try_attach_pasted_image<S: ComposerHost>(
    s: &mut S,
    mime: &str,
    ext: &str,
    bytes: impl Into<std::sync::Arc<[u8]>>,
) -> PasteOutcome {
    if s.composer_shell_mode() {
        return PasteOutcome::Unhandled;
    }
    let bytes: std::sync::Arc<[u8]> = bytes.into();
    if bytes.is_empty() {
        return PasteOutcome::Unhandled;
    }
    if bytes.len() > MAX_BYTES {
        let title = opencode_i18n::t!("rune.attach.failed");
        let desc = opencode_i18n::t!("desktop.picker.error.sizeLimit", limit = MAX_BYTES >> 20);
        s.composer_paste_rejected(title, &desc);
        return PasteOutcome::Rejected;
    }
    if !s.composer_accepts_images() {
        let title = opencode_i18n::t!("rune.attach.failed");
        s.composer_paste_rejected(title, "The selected model does not support image attachments.");
        return PasteOutcome::Rejected;
    }
    let name = next_pasted_image_name(s.composer_attachments(), ext);
    if s.composer_paste_attachment(Attachment {
        mime: mime.into(),
        name,
        bytes,
        media: None,
    }) {
        PasteOutcome::Attached
    } else {
        PasteOutcome::Unhandled
    }
}

/// Attaches decoded or raw clipboard image bytes as the lowest unused `pasted-image-N.<ext>`.
pub fn attach_pasted_image<S: ComposerHost>(
    s: &mut S,
    mime: &str,
    ext: &str,
    bytes: impl Into<std::sync::Arc<[u8]>>,
) -> bool {
    try_attach_pasted_image(s, mime, ext, bytes) == PasteOutcome::Attached
}

/// Synchronously attaches files or a pre-decoded PNG image from `content`, reporting whether an
/// attachment landed or was explicitly rejected.
pub fn paste_immediate_outcome<S: ComposerHost>(s: &mut S, content: &ClipboardContent) -> PasteOutcome {
    if s.composer_shell_mode() {
        return PasteOutcome::Unhandled;
    }
    if !content.files().is_empty() && s.composer_paste_files(content.files()) {
        return PasteOutcome::Attached;
    }
    let Some(img) = content.image() else { return PasteOutcome::Unhandled };
    try_attach_pasted_image(s, "image/png", "png", img.png())
}

/// Synchronously attaches files or a pre-decoded PNG image from `content`.
pub fn paste_immediate<S: ComposerHost>(s: &mut S, content: &ClipboardContent) -> bool {
    paste_immediate_outcome(s, content) == PasteOutcome::Attached
}

/// Pastes files or an image from the clipboard into the host's composer attachments.
pub fn paste<S: ComposerHost>(s: &mut S, content: &ClipboardContent, tx: &mut Tx) -> bool {
    // Word, Excel and other Office apps add RTF and a rendered image beside the text; let the
    // text field paste the text instead of attaching the rendered image (`opencode#68197`).
    // Shell mode (`!`) accepts only text, never binary or file attachments.
    if s.composer_shell_mode() || is_rich_text_paste(content) {
        return false;
    }
    match paste_immediate_outcome(s, content) {
        PasteOutcome::Attached => {
            tx.follow_edge();
            return true;
        }
        PasteOutcome::Rejected => {
            tx.instant();
            return true;
        }
        PasteOutcome::Unhandled => {}
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((raw_fmt, mime, ext)) = clipboard_image_format(content.offered_types()) {
        let fallback = FallbackText::from_content(content);
        tx.read_clipboard_format(raw_fmt, move |s: &mut S, data, tx| {
            if !s.composer_shell_mode()
                && let Some(bytes) = data.filter(|b| has_image_magic(mime, b))
            {
                match try_attach_pasted_image(s, mime, ext, bytes) {
                    PasteOutcome::Attached => {
                        tx.animated();
                        tx.follow_edge();
                    }
                    PasteOutcome::Rejected => tx.instant(),
                    PasteOutcome::Unhandled => {
                        if let Some(fb) = fallback {
                            fb.apply(s, tx);
                        }
                    }
                }
            } else if let Some(fb) = fallback {
                fb.apply(s, tx);
            }
        });
        return true;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = tx;
    false
}

/// Deduplicating push helper for a host's `Vec<Attachment>`; returns `true` if inserted.
pub fn push_unique(list: &mut Vec<Attachment>, a: Attachment) -> bool {
    if list.iter().any(|f| f.bytes == a.bytes && f.media == a.media) {
        return false;
    }
    list.push(a);
    true
}

/// A direct send has already appended its user message. A busy send or edited
/// steer only exists in the inbox, even though it flies to the same bubble key.
fn transcript_prompt<S: crate::TimelineHost>(s: &S, session: &str, local: &str) -> Option<bool> {
    s.with_transcript(session, |t| match t.messages.iter().rev().find(|m| matches!(m, Message::User { .. } | Message::Note { .. })) {
        Some(Message::User { id, text }) if id == local => Some(!text.is_blank()),
        _ => None,
    }).flatten()
}

pub(super) fn launch_prompt<S: crate::TimelineHost>(
    s: &mut S,
    session: &str,
    local: &str,
    from: &str,
    tx: &mut Tx,
) {
    let prompt = transcript_prompt(s, session, local);
    let has_text = prompt.unwrap_or_else(|| s.inbox_for(session)
        .and_then(|i| i.items.iter().find(|i| i.id == local))
        .is_some_and(|i| !i.text.trim().is_empty()));
    let refs = opencode_kit::mention::user_path_attachments(local);
    let files = opencode_kit::model::user_files(local);
    let has_bubble = has_text
        || !opencode_kit::model::user_comments(local).is_empty()
        || (refs.is_empty() && files.is_empty() && opencode_kit::model::user_secrets(local).is_empty());
    let fades = &s.working_state().fades;
    if files.iter().any(|f| f.is_image()) { fades.launch_attachments(local); }
    // Pending owns its own presence fade. Only a real opening flight can hold Working.
    let gate = (prompt.is_some() && (has_bubble || !refs.is_empty() || files.iter().any(|f| !f.is_image())))
        .then(|| fades.launch(local));
    let mut launch = |source: String, target: String| {
        if let Some(gate) = &gate {
            tx.launch_gated(source, target, gate.clone());
        } else {
            tx.launch(source, target);
        }
    };
    for (i, r) in refs.iter().enumerate() {
        launch(format!("attachments-strip/path-{}", r.path), format!("ui-{local}/attachments/ref-{i}"));
    }
    for (i, f) in files.iter().enumerate().filter(|(_, f)| !f.is_image()) {
        launch(format!("attachments-strip/chip-{}", identity(f)), format!("ui-{local}/attachments/file-{i}"));
    }
    if has_bubble {
        launch(from.to_owned(), format!("u-{local}/bubble"));
    }
}

/// Settles local prompt echoes against freshly fetched server messages.
pub fn reconcile(echoes: &mut Vec<(String, String, String)>, t: &mut Transcript, fresh: &[Message]) {
    echoes.retain(|(session, id, body)| {
        if *session != t.session {
            return true;
        }
        if fresh.iter().any(|m| m.id() == id) {
            return false;
        }
        let known = |mid: &str| t.messages.iter().any(|m| m.id() == mid);
        let twin = fresh.iter().any(|m| {
            matches!(m, Message::User { id: mid, text } if mid != id && text.with_str(|s| s.trim() == body) && !known(mid))
        });
        if twin {
            t.messages.retain(|m| m.id() != id);
        }
        !twin
    });
}

/// Image and loading footprint (OpenCode 26f2522e60, `packages/app/src/composer/editor/editor.tsx`).
const THUMB: (f32, f32) = (78.0, 52.0);

/// Renders the composer's attachment chips: quote cards, image thumbnails, `160px` file
/// cards, and in-progress uploads, each with a round hover remove button.
pub fn chips<S: ComposerHost>(s: &S, p: &Pal) -> Option<El> {
    let quotes = s.composer_quote_chips(p);
    let secrets = s.composer_secret_chips(p);
    let files = s.composer_attachments();
    let paths = s.composer_path_attachments();
    let uploading = s.composer_uploading();
    if quotes.is_empty() && secrets.is_empty() && files.is_empty() && paths.is_empty() && uploading.is_empty() {
        FADE_LEFT.with(|o| o.set(0.0));
        FADE_RIGHT.with(|o| o.set(0.0));
        return None;
    }
    let active_att = s.composer_active_attachment();
    let alt_held = s.composer_alt_held();
    let att_epoch = s.working_state().fades.attachment_epoch();
    let queue_card = |card: El, file: &str| match s.composer_queue_card_key(file) {
        Some(key) => card.matched(key),
        None => card,
    };
    let chip_fade = opencode_ui::popover::motion::slide(s.knobs());
    let focus_ring = rune::Shadow { spread: 2.0, color: p.v2.border_focus, ..rune::Shadow::default() };
    // Chips come and go as the composer's height is already animating; their own exit must not
    // fade in place for 180 ms under Reduce Motion and overlap the row that takes their place.
    let mut r = row()
        .key("attachments-strip")
        .px(8.0)
        .pt(8.0)
        .pb(4.0)
        .gap(8.0)
        .child_exit(Transition::none())
        .children(quotes);
    for f in files {
        let id = identity(f);
        let att_key = opencode_kit::prompt::inline_attachment_key(f);
        let active = active_att.as_deref() == Some(att_key.as_str());
        let store = s.media_store();
        let (w, body) = match store.image_sized(f, 160.0).filter(|img| img.error().is_none()) {
            Some(img) => {
                let mut thumb = el().key("attachment-thumb").size(THUMB.0, THUMB.1).radius(6.0).fill(p.layer2).pixels_fit(img.pixels(), SurfaceFit::Fill);
                if !active {
                    thumb = thumb.child(el().key("thumb-ring").absolute(0.0, 0.0).size(THUMB.0, THUMB.1).radius(6.0).box_shadow(Pal::ring_in(p.border)));
                }
                let inner = if alt_held {
                    with_alt_mention::<S>(thumb, true, &att_key)
                } else {
                    let held = el().key("held").size(THUMB.0, THUMB.1);
                    opens(s, thumb, held, Strip::new(format!("composer:{id}"), std::sync::Arc::from([f.clone()]), 0), img, None)
                };
                (THUMB.0, thumb_flight(att_epoch, &id).child(inner))
            }
            None if f.is_image() && store.fetched(f) == Some(Fetched::Loading) => (THUMB.0, thumb_flight(att_epoch, &id)),
            None => {
                let face = card(p, &f.name, type_label(&f.name)).help(f.name.clone()).help_above();
                let face = if f.is_image() { face } else { queue_card(face, &att_key) };
                (160.0, with_alt_mention::<S>(face, alt_held, &att_key))
            }
        };
        let gone = id.clone();
        let remove = remove_button(p, &f.name, w, move |s: &mut S| s.composer_remove_attachment(&gone));
        r = r.child(attachment_chip(format!("chip-{id}"), active, active_att.is_some() && !active, chip_fade, focus_ring, body, remove));
    }
    for f in paths {
        let gone = f.path.clone();
        let att_key = opencode_kit::prompt::path_attachment_key(&f.path);
        let active = active_att.as_deref() == Some(att_key.as_str());
        let remove = remove_button(p, &f.name, 160.0, move |s: &mut S| s.composer_remove_path_attachment(&gone));
        // Official wraps composer file cards in `<Tooltip value={file.path} placement="top">` (`editor.tsx:848`).
        let body = with_alt_mention::<S>(queue_card(path_card(p, f), &att_key).help(f.path.clone()).help_above(), alt_held, &att_key);
        r = r.child(attachment_chip(format!("path-{}", f.path), active, active_att.is_some() && !active, chip_fade, focus_ring, body, remove));
    }
    // An upload's card and its cancel (`editor.tsx:880-899`).
    for (id, name, percent) in uploading {
        let gone = id.clone();
        let cancel = remove_button(p, &name, 160.0, move |s: &mut S| s.composer_cancel_upload(&gone)).label_static(opencode_i18n::t!("ui.promptInput.cancelUpload"));
        r = r.child(el().key(format!("uploading-{id}")).hover_group_focus().hover_motion(crate::style::INSTANT, crate::style::INSTANT).child(upload_card(p, &name, percent)).child(cancel));
    }
    r = r.children(secrets);
    // One row that scrolls sideways with no bar (`editor.tsx:758-910`), and a 24 pt bg-base
    // fade on each side that shows while chips hide under it (`attachments.css`).
    let fade = |key: &str, side: &'static std::thread::LocalKey<Live<f32>>, angle: f32| {
        let (left, right) = if angle > 0.0 { (Some(0.0), None) } else { (None, Some(0.0)) };
        side.with(|o| {
            el().key(key.to_owned())
                .pin(left, Some(0.0), right, Some(0.0))
                .w(24.0)
                .linear_gradient(angle, [(0.0, p.bg_base), (1.0, p.bg_base.alpha(0.0))])
                .live_opacity(o)
                .inert()
        })
    };
    let strip = el()
        .key("attachments-scroll")
        .w_full()
        .scroll_x()
        .on_scroll_offset(|at: ScrollPos| {
            FADE_LEFT.with(|o| o.set(if at.offset[0] > 0.1 { 1.0 } else { 0.0 }));
            FADE_RIGHT.with(|o| o.set(if at.max[0] > 0.0 && at.offset[0] < at.max[0] - 1.0 { 1.0 } else { 0.0 }));
        })
        .child(r);
    // Let the slot open before the first card becomes legible. The slot's
    // feather ends in the strip's 4 pt bottom padding, clear of the resting card.
    let arrival = if s.smooth_timeline() && !s.reduced_motion() {
        let mut tr = Transition::opacity().springs(rune::SpringPair::new(opencode_ui::roll::SLIDE, rune::Spring::NONE));
        tr.insertion.opacity_window = (0.35, 1.0);
        tr
    } else {
        Transition::none()
    };
    Some(
        el().key("attachments")
            .transition(arrival)
            .w_full()
            // The fades keep to the composer's rounded top corners.
            .clip_corners([10.0, 10.0, 0.0, 0.0])
            // Only the outer strip fades in. The individual chips mount whole.
            .child(strip.instant_entrances())
            .child(fade("attachments-fade-left", &FADE_LEFT, std::f32::consts::FRAC_PI_2).instant_entrances())
            .child(fade("attachments-fade-right", &FADE_RIGHT, -std::f32::consts::FRAC_PI_2).instant_entrances()),
    )
}

thread_local! {
    /// Whether chips hide under the strip's left and right edges: one composer shows at a time.
    static FADE_LEFT: Live<f32> = Live::new(0.0);
    static FADE_RIGHT: Live<f32> = Live::new(0.0);
}

/// The round button on a chip's corner that shows on hover, for a chip `w` wide.
pub fn remove_button<S: 'static>(
    p: &Pal,
    _name: &str,
    w: f32,
    on: impl Fn(&mut S) + 'static,
) -> El {
    el()
        .key("remove")
        .role("button")
        .label_static(opencode_i18n::t!("ui.promptInput.removeAttachment"))
        .absolute(w - 12.0, -4.0)
        .size(16.0, 16.0)
        .radius(8.0)
        .center()
        .focus_default(p)
        .fill(p.icon_muted)
        .outline(1.0, 0.0, p.icon_contrast)
        .group_opacity(if crate::style::hover_none() { 1.0 } else { 0.0 }, 1.0)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.follow_edge();
            on(s);
        })
        .child(icon(&ic::XMARK_SMALL, 12.0).color(p.icon_contrast))
}

fn thumb_flight(att_epoch: u64, id: &str) -> El {
    el().key("thumb-flight")
        .size(THUMB.0, THUMB.1)
        .radius(6.0)
        .matched(format!("composer-att-{att_epoch}-{id}"))
        .matched_motion(opencode_ui::roll::SLIDE)
}

fn with_alt_mention<S: super::ComposerHost>(el: El, alt_held: bool, att_key: &str) -> El {
    if !alt_held {
        return el;
    }
    let mk = att_key.to_owned();
    el.preserve_focus_on_press(true).on_press(move |s: &mut S, tx: &mut Tx| {
        s.composer_mention_attachment(&mk, tx);
    })
}

fn attachment_chip(
    key: String,
    active: bool,
    dimmed: bool,
    chip_fade: rune::Spring,
    focus_ring: rune::Shadow,
    body: El,
    remove: El,
) -> El {
    let mut chip = el()
        .key(key)
        .self_start()
        .radius(6.0)
        .opacity(if dimmed { 0.55 } else { 1.0 })
        .opacity_motion(chip_fade)
        .hover_group_focus()
        .hover_motion(crate::style::INSTANT, crate::style::INSTANT);
    if active {
        chip = chip.box_shadow(focus_ring);
    }
    chip.child(body).child(remove)
}

fn card_frame(p: &Pal, fill: rune::Color, title: &str, subtitle: El) -> El {
    card_ink(p, title, subtitle, None).fill(fill).box_shadow(Pal::ring_in(p.border))
}

/// Also positions the queue label over a single arriving card, even in a narrow row.
pub(crate) fn card_slot() -> El {
    col().w(160.0).padding(8.0).gap(6.0).radius(6.0)
}

pub(crate) fn card_ink(p: &Pal, title: &str, subtitle: El, opacity: Option<&rune::Tween<f32>>) -> El {
    let ink = |el: El| match opacity { Some(a) => el.live_opacity(a), None => el };
    let name = text(title.to_owned()).font(CARD_TITLE).color(p.text).truncate_fade().w_full();
    card_slot().key("card").child(ink(name)).child(ink(subtitle))
}

fn card_icon_subtitle(p: &Pal, glyph: &'static rune::Icon, label: String) -> El {
    row().key("subtitle").w_full().min_h(16.0).gap(4.0).center_y()
        .child(icon(glyph, 12.0).color(p.muted))
        .child(text(label).font(CARD_SUBTITLE).color(p.muted).truncate_fade().shrink().min_w(0.0))
}

/// Card for a path-referenced attachment: directories (`application/x-directory`) render a
/// folder glyph beside the localized `Folder` subtitle; files use [`card`] with [`type_label`].
pub fn path_card(p: &Pal, r: &opencode_kit::prompt::PathAttachment) -> El {
    card_frame(p, p.hover, &r.name, path_subtitle(p, &r.name, r.mime == opencode_kit::prompt::DIRECTORY_MIME))
}

/// Card for an attached write-only environment secret (`editor.tsx:957-983`, `message-content.tsx:539-548`).
/// `base_surface` uses the composer's `surface="base"` fill; timeline cards use `p.hover`.
pub fn secret_card(p: &Pal, name: &str, scope: opencode_kit::model::EnvSecretScope, base_surface: bool) -> El {
    let label = match scope {
        opencode_kit::model::EnvSecretScope::Project => opencode_i18n::t!("ui.secret.card.project"),
        opencode_kit::model::EnvSecretScope::Global => opencode_i18n::t!("ui.secret.card.global"),
    };
    let fill = if base_surface && !p.dark { p.bg_base } else { p.hover };
    card_frame(p, fill, name, card_icon_subtitle(p, &ic::LOCK, label.to_owned()))
}

/// `AttachmentCard` (`attachment-card.css`): 160 wide, 8 in, its title over its subtitle 6
/// apart (the subtitle's line at least 16 tall), on the hover overlay with a 0.5 hairline in
/// `border-base`.
pub fn card(p: &Pal, title: &str, subtitle: String) -> El {
    card_frame(p, p.hover, title, file_subtitle(p, subtitle))
}

pub(crate) fn file_subtitle(p: &Pal, subtitle: String) -> El {
    row().key("subtitle").w_full().min_h(16.0).center_y().child(text(subtitle).font(CARD_SUBTITLE).color(p.muted).truncate_fade())
}

/// Reuse the composer's exact two lines while its surface morphs into a queue row.
pub fn file_caption(p: &Pal, name: &str, folder: bool) -> El {
    card_ink(p, name, path_subtitle(p, name, folder), None)
}

pub(crate) fn path_subtitle(p: &Pal, name: &str, folder: bool) -> El {
    if !folder { return file_subtitle(p, type_label(name)); }
    card_icon_subtitle(p, &ic::FOLDER, opencode_i18n::t!("deepLink.open.folder").to_owned())
}

/// An upload's card (`editor.tsx:880-890`): its file's name over the progress ring and the
/// percent 4 apart.
pub fn upload_card(p: &Pal, title: &str, percent: u32) -> El {
    let subtitle = row()
        .key("subtitle")
        .w_full()
        .min_h(16.0)
        .gap(4.0)
        .center_y()
        .child(progress_circle(p, percent))
        .child(text(opencode_i18n::t!("ui.promptInput.uploading", percent = percent)).font(CARD_SUBTITLE).color(p.muted).truncate_fade());
    card_frame(p, p.hover, title, subtitle)
}

/// `ProgressCircle`'s compact look (`progress-circle.css`): a 14 pt ring, 1.5 wide, its track
/// `bg-layer-04` and the part done `icon-base` from twelve o'clock clockwise, which moves on
/// `stroke-dashoffset 0.35s cubic-bezier(0.65, 0, 0.35, 1)`. Each half of the ring is a
/// half-circle turning into a clip of its own, so the arc grows as the halves turn.
pub fn progress_circle(p: &Pal, percent: u32) -> El {
    const SIZE: f32 = 14.0;
    const STROKE: f32 = 1.5;
    let r = SIZE / 2.0 - STROKE / 2.0;
    // Clockwise from twelve o'clock, `from` to `to` turns.
    let arc = |from: f32, to: f32| -> Vec<[f32; 2]> {
        (0..=24).map(|i| {
            let t = std::f32::consts::TAU * (from + (to - from) * i as f32 / 24.0);
            [SIZE / 2.0 + r * t.sin(), SIZE / 2.0 - r * t.cos()]
        }).collect()
    };
    let ring = |from: f32, to: f32, color: rune::Color| rune::Shape::new().view_box(SIZE, SIZE).stroke_with(arc(from, to), false, STROKE, rune::LineCap::Butt, color);
    let done = (percent.min(100) as f32) / 100.0;
    // Settled software renderers paint the exact arc directly without rotated layers (`NeedsGpu::TurnedLayer`).
    if crate::style::settled_software() {
        let mut out = el().key("progress-circle").size(SIZE, SIZE).shape(ring(0.0, 1.0, p.q.layer4));
        if done > 0.0 {
            out = out.child(el().key("progress-arc").absolute(0.0, 0.0).size(SIZE, SIZE).shape(ring(0.0, done, p.icon)));
        }
        return out;
    }
    let curve = || rune::Curve::tween(0.35, rune::Easing::cubic(0.65, 0.0, 0.35, 1.0));
    // A half turned `turn` of half a circle about the ring's centre, seen through the half at `x`.
    let half = |key: &'static str, x: f32, from: f32, turn: f32| {
        el().key(key).absolute(x, 0.0).size(SIZE / 2.0, SIZE).clip_soft(0.0).child(
            el().absolute(-x, 0.0).size(SIZE, SIZE).shape(ring(from, from + 0.5, p.icon)).rotate(turn * std::f32::consts::PI).rotate_motion(curve()),
        )
    };
    el()
        .key("progress-circle")
        .size(SIZE, SIZE)
        .shape(ring(0.0, 1.0, p.q.layer4))
        .child(half("progress-right", SIZE / 2.0, 0.5, (done * 2.0).min(1.0)))
        .child(half("progress-left", 0.0, 0.0, (done * 2.0 - 1.0).max(0.0)))
}

/// A file sent as context without a mention (`editor.tsx:802-830`): the card on the base
/// surface (the hover overlay in dark, `attachment-card.css`), its subtitle the file's 12 pt
/// icon, then its type and lines (`TypeScript:12-20`).
pub fn context_card(p: &Pal, title: &str, icon: El, label: String) -> El {
    let sub = row().h(16.0).gap(4.0).center_y().child(icon).child(text(label).font(CARD_SUBTITLE).color(p.muted).truncate_fade().shrink().min_w(0.0));
    card_frame(p, if p.dark { p.hover } else { p.bg_base }, title, sub)
}

/// Desktop's `typeLabel` (`message-file.ts`): a source file's language by its extension, any
/// other extension in capitals, and File without one (a dotfile has none).
pub fn type_label(name: &str) -> String {
    let base = opencode_kit::path::basename(name);
    let ext = match base.rfind('.') {
        Some(i) if i > 0 => base[i + 1..].to_ascii_lowercase(),
        _ => return opencode_i18n::t!("ui.common.file").into(),
    };
    if ext == "pdf" {
        return "PDF".into();
    }
    LANGUAGES.iter().find(|(_, exts)| exts.contains(&ext.as_str())).map_or_else(|| ext.to_uppercase(), |(lang, _)| (*lang).to_owned())
}

const LANGUAGES: &[(&str, &[&str])] = &[
    ("Assembly", &["asm", "s"]),
    ("Astro", &["astro"]),
    ("Batch File", &["bat", "cmd"]),
    ("C", &["c", "h"]),
    ("C#", &["cs"]),
    ("C++", &["cpp", "cc", "cxx", "hpp", "hh", "hxx"]),
    ("Clojure", &["clj", "cljs", "cljc", "edn"]),
    ("CSS", &["css"]),
    ("CUDA", &["cu", "cuh"]),
    ("Dart", &["dart"]),
    ("Diff", &["diff", "patch"]),
    ("Elixir", &["ex", "exs"]),
    ("Elm", &["elm"]),
    ("Erlang", &["erl", "hrl"]),
    ("F#", &["fs", "fsi", "fsx"]),
    ("Fortran", &["f", "f77", "f90", "f95", "f03", "f08", "for"]),
    ("GDScript", &["gd"]),
    ("Gleam", &["gleam"]),
    ("GLSL", &["glsl", "vert", "frag", "geom", "comp"]),
    ("Go", &["go"]),
    ("GraphQL", &["graphql", "gql"]),
    ("Groovy", &["groovy", "gradle"]),
    ("Haskell", &["hs"]),
    ("HCL", &["hcl"]),
    ("HLSL", &["hlsl"]),
    ("HTML", &["html", "htm"]),
    ("Java", &["java"]),
    ("JavaScript", &["js", "cjs", "mjs"]),
    ("JSON", &["json"]),
    ("JSON Lines", &["jsonl"]),
    ("JSON with Comments", &["jsonc"]),
    ("JSON5", &["json5"]),
    ("JSX", &["jsx"]),
    ("Julia", &["jl"]),
    ("Kotlin", &["kt", "kts"]),
    ("LaTeX", &["tex", "latex"]),
    ("Less", &["less"]),
    ("Lua", &["lua"]),
    ("Markdown", &["md", "markdown"]),
    ("MDX", &["mdx"]),
    ("Nim", &["nim"]),
    ("Nix", &["nix"]),
    ("OCaml", &["ml", "mli"]),
    ("Perl", &["pl", "pm"]),
    ("PHP", &["php"]),
    ("PowerShell", &["ps1", "psm1"]),
    ("Protocol Buffer", &["proto"]),
    ("Python", &["py", "pyi"]),
    ("R", &["r"]),
    ("Ruby", &["rb"]),
    ("Rust", &["rs"]),
    ("Sass", &["sass"]),
    ("Scala", &["scala", "sbt"]),
    ("SCSS", &["scss"]),
    ("Shell", &["sh", "bash", "zsh"]),
    ("Solidity", &["sol"]),
    ("SQL", &["sql"]),
    ("Svelte", &["svelte"]),
    ("SVG", &["svg"]),
    ("Swift", &["swift"]),
    ("Terraform", &["tf", "tfvars"]),
    ("TOML", &["toml"]),
    ("TSX", &["tsx"]),
    ("TypeScript", &["ts", "cts", "mts"]),
    ("Vue", &["vue"]),
    ("WebAssembly", &["wat", "wasm"]),
    ("WGSL", &["wgsl"]),
    ("XML", &["xml"]),
    ("YAML", &["yaml", "yml"]),
    ("Zig", &["zig"]),
];
