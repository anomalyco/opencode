//! Composer attachment encoding, clipboard media, file helpers, and thumbnail/file chip row (`p254`).

pub mod audio;
mod chips;

pub use chips::*;
pub(crate) use chips::{card_ink, card_slot, file_subtitle, path_subtitle};

use std::path::Path;

use opencode_kit::model::{Attachment, Message, Transcript};
use rune::{ClipboardContent, Tx};

use super::ComposerHost;
use crate::images::identity;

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
pub fn native_mime_for(path: &Path, input: opencode_kit::model::AttachmentInput) -> Option<&'static str> {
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
#[cfg(not(target_arch = "wasm32"))]
pub fn head(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut buf = Vec::with_capacity(4096);
    std::fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut buf))
        .map_err(|e| format!("{}: {e}", name_of(path)))?;
    Ok(buf)
}

/// Loads a native media file small enough to travel inline.
#[cfg(not(target_arch = "wasm32"))]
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
    #[inline]
    pub fn apply<S: ComposerHost>(self, s: &mut S, tx: &mut Tx) { self.apply_inner(s, tx); }

    #[inline(never)]
    fn apply_inner(self, s: &mut dyn super::ops::ComposerOps, tx: &mut Tx) {
        if s.composer_shell_mode() {
            let edit = s.composer_edit_mut();
            edit.paste(&self.text);
            edit.mark_edited();
        } else {
            match try_attach_pasted_text_inner(s, &self.text) {
                PasteOutcome::Attached => {
                    tx.animated();
                    tx.follow_edge();
                    return;
                }
                PasteOutcome::Rejected => {
                    tx.instant();
                    return;
                }
                PasteOutcome::Unhandled => {}
            }
            if self.own_pills
                && let Some(html) = self.html.as_deref()
                && super::pills::paste_own_pills(s, html, &self.text)
            {
                s.composer_edit_mut().mark_edited();
            } else {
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
            }
        }
        tx.animated();
        s.composer_on_change(tx);
    }
}

/// Byte threshold above which pasted text attaches as `pasted-text-N.txt` instead of inserting inline.
pub const LARGE_TEXT_PASTE_BYTES: usize = 16 * 1024;
/// Line threshold above which pasted text attaches as `pasted-text-N.txt` instead of inserting inline.
pub const LARGE_TEXT_PASTE_LINES: usize = 200;
/// Hard byte cap above which even explicit Paste Plain or offline/blocked pastes will not insert
/// inline into `TextEdit`, preventing megabyte-scale editor freezes.
pub const HARD_TEXT_PASTE_BYTES: usize = 512 * 1024;

/// Whether pasted clipboard text should be staged as a file attachment instead of inserted into
/// the composer's `TextEdit`, preventing editor shaping freezes on massive pastes.
pub fn is_large_text_paste(text: &str) -> bool {
    text.len() > LARGE_TEXT_PASTE_BYTES
        || memchr::memchr_iter(b'\n', text.as_bytes())
            .nth(LARGE_TEXT_PASTE_LINES - 1)
            .is_some()
}

/// Stages oversized clipboard text as a `pasted-text-N.txt` attachment outside shell mode.
#[inline]
pub fn try_attach_pasted_text<S: ComposerHost>(s: &mut S, text: &str) -> PasteOutcome {
    try_attach_pasted_text_inner(s, text)
}

#[inline(never)]
fn try_attach_pasted_text_inner(s: &mut dyn super::ops::ComposerOps, text: &str) -> PasteOutcome {
    if s.composer_shell_mode() || !is_large_text_paste(text) {
        return PasteOutcome::Unhandled;
    }
    s.composer_stage_pasted_text(text).unwrap_or(PasteOutcome::Unhandled)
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
    /// Rejected (silently when attachments are blocked, or with a user-visible toast such as >20 MiB
    /// inline, oversized or unavailable upload, or a host that does not stage images for non-vision
    /// models); do not fall through to another image decoder or double-toast.
    Rejected,
    Unhandled,
}

fn image_extension<'a>(mime: &str, ext: &'a str) -> &'a str {
    match mime.split(';').next().unwrap_or_default().trim() {
        m if m.eq_ignore_ascii_case("image/png") => "png",
        m if m.eq_ignore_ascii_case("image/jpeg") || m.eq_ignore_ascii_case("image/jpg") => "jpg",
        m if m.eq_ignore_ascii_case("image/webp") => "webp",
        m if m.eq_ignore_ascii_case("image/gif") => "gif",
        _ => {
            let trimmed = ext.trim().trim_start_matches('.');
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
                trimmed
            } else {
                "png"
            }
        }
    }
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
/// staging them as an uploaded path attachment when the selected model cannot read images inline
/// (falling back to a rejection toast when the host cannot stage them) and enforcing the 20 MiB
/// inline limit otherwise.
#[inline]
pub fn try_attach_pasted_image<S: ComposerHost>(
    s: &mut S,
    mime: &str,
    ext: &str,
    bytes: impl Into<std::sync::Arc<[u8]>>,
) -> PasteOutcome {
    if s.composer_shell_mode() {
        return PasteOutcome::Unhandled;
    }
    try_attach_pasted_image_inner(s, mime, ext, bytes.into())
}

#[inline(never)]
fn try_attach_pasted_image_inner(
    s: &mut dyn super::ops::ComposerOps,
    mime: &str,
    ext: &str,
    bytes: std::sync::Arc<[u8]>,
) -> PasteOutcome {
    if s.composer_shell_mode() || bytes.is_empty() {
        return PasteOutcome::Unhandled;
    }
    let accepts = s.composer_accepts_images();
    if !accepts
        && let Some(outcome) = s.composer_stage_pasted_image(mime, image_extension(mime, ext), &bytes)
    {
        return outcome;
    }
    if bytes.len() > MAX_BYTES {
        let title = opencode_i18n::t!("rune.attach.failed");
        let desc = opencode_i18n::t!("desktop.picker.error.sizeLimit", limit = MAX_BYTES >> 20);
        s.composer_paste_rejected(title, &desc);
        return PasteOutcome::Rejected;
    }
    if !accepts {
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
#[inline]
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
#[inline]
pub fn paste_immediate_outcome<S: ComposerHost>(s: &mut S, content: &ClipboardContent) -> PasteOutcome {
    paste_immediate_outcome_inner(s, content)
}

/// Rune offers a pasted browser raster image in both `web_files()` and `image()`. Let a single
/// decoded raster image keep the synchronous `image()` path (PNG transcode, `pasted-image-N.png`
/// naming, and `@`-mention pill) while routing non-image files and multi-file pastes as files.
#[cfg(target_arch = "wasm32")]
fn is_single_decoded_raster_image(content: &ClipboardContent) -> bool {
    let [file] = content.web_files() else { return false };
    if !content.image().is_some_and(|img| !img.png().is_empty()) {
        return false;
    }
    let mime = file.mime().split(';').next().unwrap_or_default().trim();
    mime.as_bytes().get(..6).is_some_and(|p| p.eq_ignore_ascii_case(b"image/"))
        && !mime.eq_ignore_ascii_case("image/svg+xml")
}

#[inline(never)]
fn paste_immediate_outcome_inner(
    s: &mut dyn super::ops::ComposerOps,
    content: &ClipboardContent,
) -> PasteOutcome {
    if s.composer_shell_mode() {
        return PasteOutcome::Unhandled;
    }
    if !content.files().is_empty() && s.composer_paste_files(content.files()) {
        return PasteOutcome::Attached;
    }
    #[cfg(target_arch = "wasm32")]
    if !content.web_files().is_empty()
        && !is_single_decoded_raster_image(content)
        && s.composer_paste_web_files(content.web_files())
    {
        return PasteOutcome::Attached;
    }
    let Some(img) = content.image() else { return PasteOutcome::Unhandled };
    let png = img.png();
    if png.is_empty() {
        return PasteOutcome::Unhandled;
    }
    try_attach_pasted_image_inner(s, "image/png", "png", png.into())
}

/// Synchronously attaches files or a pre-decoded PNG image from `content`.
#[inline]
pub fn paste_immediate<S: ComposerHost>(s: &mut S, content: &ClipboardContent) -> bool {
    paste_immediate_outcome_inner(s, content) == PasteOutcome::Attached
}

#[inline(never)]
fn paste_sync(
    s: &mut dyn super::ops::ComposerOps,
    content: &ClipboardContent,
    tx: &mut Tx,
) -> Option<bool> {
    // Shell mode (`!`) accepts only text, never binary or file attachments.
    if s.composer_shell_mode() {
        return Some(false);
    }
    // Word, Excel and other Office apps add RTF and a rendered image beside the text; skip
    // file/image interception (`opencode#68197`), but still stage oversized text as a file.
    if is_rich_text_paste(content) {
        return Some(match try_attach_pasted_text_inner(s, content.text()) {
            PasteOutcome::Attached => {
                tx.follow_edge();
                true
            }
            PasteOutcome::Rejected => {
                tx.instant();
                true
            }
            PasteOutcome::Unhandled => false,
        });
    }
    match paste_immediate_outcome_inner(s, content) {
        PasteOutcome::Attached => {
            tx.follow_edge();
            Some(true)
        }
        PasteOutcome::Rejected => {
            tx.instant();
            Some(true)
        }
        PasteOutcome::Unhandled => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(never)]
fn finish_clipboard_image(
    s: &mut dyn super::ops::ComposerOps,
    mime: &str,
    ext: &str,
    data: Option<Vec<u8>>,
    fallback: Option<FallbackText>,
    tx: &mut Tx,
) {
    if !s.composer_shell_mode()
        && let Some(bytes) = data.filter(|b| has_image_magic(mime, b))
    {
        match try_attach_pasted_image_inner(s, mime, ext, bytes.into()) {
            PasteOutcome::Attached => {
                tx.animated();
                tx.follow_edge();
            }
            PasteOutcome::Rejected => tx.instant(),
            PasteOutcome::Unhandled => {
                if let Some(fb) = fallback {
                    fb.apply_inner(s, tx);
                }
            }
        }
    } else if let Some(fb) = fallback {
        fb.apply_inner(s, tx);
    }
}

#[inline(never)]
fn paste_own_pills(
    s: &mut dyn super::ops::ComposerOps,
    content: &ClipboardContent,
    tx: &mut Tx,
) -> bool {
    if s.composer_shell_mode() || !content.has_own_pills() {
        return false;
    }
    let Some(html) = content.html() else { return false };
    let before_fp = s.composer_edit().text_fingerprint();
    if !super::pills::paste_own_pills(s, html, content.text()) {
        return false;
    }
    s.composer_edit_mut().mark_edited();
    if s.composer_edit().text_fingerprint() == before_fp {
        s.composer_on_change(tx);
    }
    true
}

/// Pastes files, images, oversized text, or app-owned mention pills from the clipboard into the host's composer.
pub fn paste<S: ComposerHost>(s: &mut S, content: &ClipboardContent, tx: &mut Tx) -> bool {
    if let Some(handled) = paste_sync(s, content, tx) {
        return handled || paste_own_pills(s, content, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((raw_fmt, mime, ext)) = clipboard_image_format(content.offered_types()) {
        let fallback = FallbackText::from_content(content);
        tx.read_clipboard_format(raw_fmt, move |s: &mut S, data, tx| {
            finish_clipboard_image(s, mime, ext, data, fallback, tx);
        });
        return true;
    }
    match try_attach_pasted_text_inner(s, content.text()) {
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
    paste_own_pills(s, content, tx)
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
#[inline(never)]
fn transcript_prompt(s: &dyn super::ops::LandOps, session: &str, local: &str) -> Option<(bool, bool)> {
    let mut found = None;
    s.visit_transcript(session, &mut |t| {
        found = match t.messages.iter().rev().find(|m| matches!(m, Message::User { .. } | Message::Note { .. })) {
            Some(Message::User { id, text }) if id == local => Some((!text.is_blank(), t.messages.len() == 1)),
            _ => None,
        };
    });
    found
}

/// The first prompt starts in the middle of the window. Start Working's wipe
/// once the bubble has cleared the lane, not at the end of its spring tail.
/// The launch still releases the gate if either element disappears.
#[inline(never)]
fn reveal_when_clear(s: &dyn super::ops::LandOps, tx: &mut Tx, prompt: String) {
    let bottom = std::rc::Rc::new(std::cell::Cell::new(None));
    let drawn_bottom = bottom.clone();
    s.read_presented(tx, format!("u-{prompt}/bubble"), Box::new(move |_, drawn, tx| {
        tx.live_only();
        drawn_bottom.set(drawn.map(|([_, y, _, h], _)| y + h));
    }));
    s.read_presented(tx, format!("tail-{prompt}/lane/status"), Box::new(move |s, drawn, tx| {
        tx.live_only();
        let fades = &s.working_state().fades;
        if !fades.launched(&prompt) || fades.pending_gate.get() != 0.0 { return; }
        let (Some(edge), Some(([_, top, _, _], _))) = (bottom.get(), drawn) else { return };
        if edge + 4.0 <= top {
            fades.pending_gate.set(1.0);
        } else {
            reveal_when_clear(s, tx, prompt);
        }
    }));
}

#[inline]
pub(super) fn launch_prompt<S: crate::TimelineHost>(
    s: &mut S,
    session: &str,
    local: &str,
    from: &str,
    tx: &mut Tx,
) {
    launch_prompt_inner(s, session, local, from, tx);
}

#[inline(never)]
fn launch_prompt_inner(
    s: &dyn super::ops::LandOps,
    session: &str,
    local: &str,
    from: &str,
    tx: &mut Tx,
) {
    let prompt = transcript_prompt(s, session, local);
    let has_text = prompt.map(|(text, _)| text).unwrap_or_else(|| s.inbox_for(session)
        .and_then(|i| i.items.iter().find(|i| i.id == local))
        .is_some_and(|i| !i.text.trim().is_empty()));
    let refs = opencode_kit::mention::user_path_attachments(local);
    let files = opencode_kit::model::user_files(local);
    let has_bubble = has_text || !opencode_kit::model::user_comments(local).is_empty() || (refs.is_empty() && files.is_empty());
    let fades = &s.working_state().fades;
    if files.iter().any(|f| f.is_image()) { fades.launch_attachments(local); }
    // Pending owns its own presence fade. Only a real opening flight can hold Working.
    let gate = (prompt.is_some() && (has_bubble || !refs.is_empty() || files.iter().any(|f| !f.is_image())))
        .then(|| fades.launch(local));
    if prompt == Some((true, true)) && refs.is_empty() && files.is_empty() && from == "prompt" {
        // Read the first flight frame after the send has committed.
        let prompt = local.to_owned();
        s.read_presented(tx, from.to_owned(), Box::new(move |s, _, tx| {
            tx.live_only();
            reveal_when_clear(s, tx, prompt);
        }));
    }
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
