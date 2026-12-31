//! Typing or pasting on a page with a composer when nothing that takes text has focus goes to the
//! composer, as Desktop's `session/composer/region.tsx` does: a printable key focuses it and lands
//! at the end, and ⌘V / Ctrl+V (or Shift+Insert off macOS) pastes there (files and media attach).
//! Every other handler sees the key first, so shortcuts, focused fields and open menus keep theirs.
//!
//! Native focused-composer and context-menu pastes also enter through [`request_paste_focused`] /
//! [`request_paste_menu`] so the composer still attaches media when Rune's `Purpose::Paste` would
//! otherwise drop a `None` read (for example non-PNG formats like `image/jpeg` / `image/webp` /
//! `image/gif`, Windows Qt `"image/png"`, or packed Windows `CF_DIBV5` / `CF_DIB` screenshots that
//! fail `arboard` + `image` 0.25.10 decoding; `#2502`).

use rune::{ClipboardContent, Key, KeyEvent, KeyPlatform, Tx};
use session_view::composer::ComposerHost;
use session_view::composer::attachments::{self, FallbackText};

use crate::App;

/// Whether `ev` is a primary paste shortcut: `⌘V` on macOS, `Ctrl+V` or `Shift+Insert` elsewhere.
pub(crate) fn is_paste_key(ev: &KeyEvent, tx: &Tx) -> bool {
    let mac = tx.key_platform() == KeyPlatform::Mac;
    let m = ev.mods;
    let primary = if mac { m.cmd || m.logo } else { m.ctrl || m.cmd };
    let other = if mac { m.ctrl } else { m.logo };
    let v_key = ev.is_command('v')
        || (primary && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("v")));
    let primary_v = v_key && !m.alt && !m.shift && !other;
    let shift_insert = !mac
        && ev.key == Key::Insert
        && m.shift
        && !m.ctrl
        && !m.cmd
        && !m.alt
        && !m.logo;
    primary_v || shift_insert
}

/// Restores pointer-style focus (no keyboard focus ring) to the composer when the window regains
/// focus and no control, text selection, panel, menu, popover, or dialog owns it (`#2518`).
/// Keeps the composer's existing caret position and selection intact.
pub(crate) fn restore_focus_on_window_return(s: &mut App, tx: &mut Tx) {
    if s.composer.focused
        || tx.focused().is_some()
        || tx.text_selection().is_some()
        || tx.virtual_document_selection().is_some()
        || s.window.is_settings()
        || s.fixture_run.stage.is_some()
        || !crate::auto_focus_composer(tx)
        || crate::speech::system_screen_reader_active(s, tx)
        || !s.takes_stray_keys()
        || !s.composer_mounted()
        || s.kernel.slots.get(&crate::add_menu::ADD_MENU).open()
        || s.kernel.slots.get(&crate::find::FIND).is_open()
        || s.kernel.slots.get(&crate::suggestions::SUGGEST).state.is_open()
        || s.kernel.slots.get(&crate::quote::QUOTE).comment.key().is_some()
        || s.active_line_comment_card_key().is_some()
        || !matches!(s.plugins.overlay, crate::plugin_host::Overlay::Closed)
        || crate::plugin_host::services::ui::any_dialog_open(s)
        || (s.narrow()
            && (s.layout.narrow.tabs.is_open()
                || s.layout.narrow.more.is_open()
                || s.narrow_view() != crate::narrow::CONVERSATION))
    {
        return;
    }
    tx.instant();
    s.composer.focused = true;
    tx.focus("prompt", false);
}

/// Runs last in `keys::on_key`; true when the key went to the composer.
pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.takes_stray_keys() {
        return false;
    }
    if is_paste_key(ev, tx) {
        s.focus_for_stray_key(tx);
        request_paste(s, false, tx);
        return true;
    }
    // Space pages the timeline in Desktop; it never starts a prompt.
    let Key::Text(text) = &ev.key else { return false };
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.logo {
        return false;
    }
    if text.is_empty() || text == " " || text.chars().any(char::is_control) {
        return false;
    }
    // While an OS screen reader reads a document or caret-browsing surface, keep printable keys
    // (such as NVDA/JAWS/Narrator/VoiceOver/Orca browse-mode quick-nav keys) there instead of
    // stealing focus to the composer, while preserving `/` for slash-command entry. Use
    // `system_screen_reader()` instead of `assistive_technology()` so non-screen-reader
    // accessibility utilities (such as Raycast, Rectangle, or PowerToys) do not block typing;
    // it also returns `false` on `wasm32`, where browser screen readers intercept browse-mode
    // quick-nav keys before they reach the page. Explicit `ScreenReaderMode` overrides it.
    if text != "/" && crate::speech::system_screen_reader_active(s, tx) {
        return false;
    }
    s.focus_for_stray_key(tx);
    s.composer.key(ev, None);
    edited(s, tx);
    true
}

/// Pastes already-read clipboard content into the composer when stray keys go there.
pub(crate) fn paste_content(s: &mut App, content: &ClipboardContent, tx: &mut Tx) -> bool {
    if !s.takes_stray_keys() {
        return false;
    }
    s.focus_for_stray_key(tx);
    let draft = paste_target(s);
    paste(s, content, draft, false, tx);
    true
}

/// Reads the system clipboard for a focused native composer keyboard paste (`#2502`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_paste_focused(s: &App, tx: &mut Tx) {
    request_paste(s, true, tx);
}

/// Reads the system clipboard for the native composer right-click `Paste` menu item (`#2502`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn request_paste_menu(s: &App, tx: &mut Tx) {
    request_paste(s, false, tx);
}

/// Reads the system clipboard as plain text for a focused composer `PastePlain` shortcut,
/// bypassing media attachment and pill restoration (matching `PASTE_PLAIN_ID`).
pub(crate) fn request_paste_plain_focused(s: &App, tx: &mut Tx) {
    let draft = paste_target(s);
    tx.read_clipboard(move |s: &mut App, content, tx| {
        if can_paste_in(s, &draft, true) && !content.text().is_empty() {
            let edit = s.composer_edit_mut();
            edit.paste(content.text());
            edit.mark_edited();
            tx.animated();
            s.composer_on_change(tx);
        }
    });
}

fn paste_target(s: &App) -> Option<String> {
    let (server, id) = match &*s.route {
        crate::Route::Session { server, id } => (server.as_str(), id.as_str()),
        crate::Route::Draft(id) => {
            let server = s.tab(id).map_or_else(|| crate::servers::runtime::active(s), |t| &t.server);
            (server.as_str(), id.as_str())
        }
        crate::Route::Home | crate::Route::Automations => return None,
    };
    Some(format!("{}:{server}:{id}", server.len()))
}

/// Whether a modal, full-page screen, overlay, browser prompt, or narrow non-conversation view
/// hides or blocks the composer. Intentionally allows the composer's own `SUGGEST` popover so
/// async pastes while typing a mention or slash command still land.
fn modal_or_narrow_blocks_composer(s: &App) -> bool {
    if s.window.is_settings()
        || s.settings_open()
        || crate::servers::connect_screen::should_show(s)
        || !s.kernel.overlays.is_empty()
        || s.plugins.overlay.is_open()
        || crate::plugin_host::services::ui::any_dialog_open(s)
        || crate::background_notice::is_open(s)
        || (s.narrow()
            && (s.layout.narrow.tabs.is_open()
                || s.layout.narrow.more.is_open()
                || s.narrow_view() != crate::narrow::CONVERSATION))
    {
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if s.kernel
        .slots
        .try_untracked(&crate::surfaces::browser::prompts::BROWSER_PROMPTS)
        .is_some_and(|p| p.dialog_target.is_some() || p.auth_target.is_some())
    {
        return true;
    }
    false
}

fn request_paste(s: &App, require_focused: bool, tx: &mut Tx) {
    let draft = paste_target(s);
    tx.read_clipboard(move |s: &mut App, content, tx| {
        paste(s, content, draft, require_focused, tx);
    });
}

/// Whether the composer targeted by `draft` is still mounted and eligible to receive an async paste.
pub(crate) fn can_paste_in(s: &App, draft: &Option<String>, require_focused: bool) -> bool {
    s.composer_mounted()
        && !modal_or_narrow_blocks_composer(s)
        && (!require_focused || s.composer.focused)
        && !s.other_editor_active()
        && paste_target(s) == *draft
}

/// The composer's own paste: files, media, and oversized text attach; smaller text lands at the caret.
fn paste(s: &mut App, content: &ClipboardContent, draft: Option<String>, require_focused: bool, tx: &mut Tx) {
    if !can_paste_in(s, &draft, require_focused) {
        return;
    }
    // Shell mode (`!`) accepts only plain text, never file or media attachments.
    if s.composer_shell_mode() {
        if let Some(fb) = FallbackText::from_content(content) {
            fb.apply(s, tx);
        }
        return;
    }
    // Rich-text Office pastes carry a rendered image beside the text; skip files/images
    // (`opencode#68197`), but still stage oversized text as a file attachment.
    if attachments::is_rich_text_paste(content) {
        match attachments::try_attach_pasted_text(s, content.text()) {
            attachments::PasteOutcome::Attached => {
                tx.animated();
                tx.follow_edge();
                return;
            }
            attachments::PasteOutcome::Rejected => {
                tx.instant();
                return;
            }
            attachments::PasteOutcome::Unhandled => {}
        }
        if let Some(fb) = FallbackText::from_content(content) {
            fb.apply(s, tx);
        }
        return;
    }
    match attachments::paste_immediate_outcome(s, content) {
        attachments::PasteOutcome::Attached => {
            tx.animated();
            tx.follow_edge();
            return;
        }
        attachments::PasteOutcome::Rejected => {
            tx.instant();
            return;
        }
        attachments::PasteOutcome::Unhandled => {}
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(format @ (_, mime, _)) = clipboard_media(content.offered_types()) {
            let fallback = FallbackText::from_content(content);
            // Hex offers a transcript alongside lazy audio. Use the text paste from
            // `packages/app/src/composer/editor/interaction.ts` before requesting audio we can't send.
            match fallback {
                Some(text) if mime.starts_with("audio/") && !s.attachment_input().audio => text.apply(s, tx),
                fallback => read_named_media(format, draft, require_focused, fallback, tx),
            }
            return;
        }
        // When only a media format that Rune's standard read doesn't decode is on the clipboard,
        // `read_clipboard` yields an empty `ClipboardContent` with no `offered_types`. Probe the
        // advertised formats directly (and fall back to Win32 `CF_DIBV5`/`CF_DIB` on Windows).
        if content.is_empty() {
            tx.clipboard_formats(move |s: &mut App, formats, tx| {
                if !can_paste_in(s, &draft, require_focused) {
                    return;
                }
                if let Some(format) = clipboard_media(&formats) {
                    read_named_media(format, draft, require_focused, None, tx);
                } else {
                    #[cfg(target_os = "windows")]
                    if crate::session::composer::win_clipboard::has_dib() {
                        crate::session::composer::win_clipboard::spawn(s, draft, require_focused, None, tx);
                    }
                }
            });
            return;
        }
        #[cfg(target_os = "windows")]
        if crate::session::composer::win_clipboard::has_dib() {
            let fallback = FallbackText::from_content(content);
            crate::session::composer::win_clipboard::spawn(s, draft, require_focused, fallback, tx);
            return;
        }
    }

    match attachments::try_attach_pasted_text(s, content.text()) {
        attachments::PasteOutcome::Attached => {
            tx.animated();
            tx.follow_edge();
            return;
        }
        attachments::PasteOutcome::Rejected => {
            tx.instant();
            return;
        }
        attachments::PasteOutcome::Unhandled => {}
    }

    if let Some(fb) = FallbackText::from_content(content) {
        fb.apply(s, tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn clipboard_media(formats: &[String]) -> Option<(String, &'static str, &'static str)> {
    attachments::clipboard_image_format(formats).or_else(|| attachments::audio::clipboard_format(formats))
}

#[cfg(not(target_arch = "wasm32"))]
fn paste_audio(s: &mut App, mime: &str, ext: &str, bytes: Vec<u8>) -> attachments::PasteOutcome {
    if !crate::dropzone::accepts_attachments(s) || !attachments::audio::has_magic(mime, &bytes) {
        return attachments::PasteOutcome::Unhandled;
    }
    let a = &s.composer_ext.attach;
    let name = attachments::next_pasted_name("audio", ext, |name| {
        a.files.iter().any(|f| f.name == name)
            || a.paths.iter().any(|p| p.name == name)
            || a.uploads.list().iter().any(|u| u.name == name)
    });
    if bytes.len() > attachments::MAX_BYTES || !s.attachment_input().audio {
        crate::attachments::upload_clipboard(s, name, mime, bytes);
    } else if !s.composer_paste_attachment(opencode_kit::model::Attachment {
        mime: mime.to_owned(), name, bytes: bytes.into(), media: None,
    }) {
        return attachments::PasteOutcome::Unhandled;
    }
    attachments::PasteOutcome::Attached
}

#[cfg(not(target_arch = "wasm32"))]
fn read_named_media(
    (raw_fmt, mime, ext): (String, &'static str, &'static str),
    draft: Option<String>,
    require_focused: bool,
    fallback: Option<FallbackText>,
    tx: &mut Tx,
) {
    tx.read_clipboard_format(raw_fmt, move |s: &mut App, data, tx| {
        if !can_paste_in(s, &draft, require_focused) {
            return;
        }
        if s.composer_shell_mode() {
            if let Some(fb) = fallback {
                fb.apply(s, tx);
            }
            return;
        }
        if let Some(bytes) = data {
            // WeChat for Linux answers every image type, `image/png` included, with BMP bytes
            // (`#77602`), which models don't accept. Windows reads the bitmap itself below.
            #[cfg(not(target_os = "windows"))]
            if mime.starts_with("image/") && bytes.starts_with(b"BM") {
                let png = move || session_view::images::menu::to_png(&bytes);
                crate::session::composer::pasted_image::spawn(
                    s, "clipboard-bmp-paste", png, draft, require_focused, fallback, tx,
                );
                return;
            }
            let outcome = if mime.starts_with("audio/") {
                paste_audio(s, mime, ext, bytes)
            } else if attachments::has_image_magic(mime, &bytes) {
                attachments::try_attach_pasted_image(s, mime, ext, bytes)
            } else {
                attachments::PasteOutcome::Unhandled
            };
            match outcome {
                attachments::PasteOutcome::Attached => {
                    tx.animated();
                    tx.follow_edge();
                    return;
                }
                attachments::PasteOutcome::Rejected => {
                    tx.instant();
                    return;
                }
                attachments::PasteOutcome::Unhandled => {}
            }
        }
        #[cfg(target_os = "windows")]
        if crate::session::composer::win_clipboard::has_dib() {
            crate::session::composer::win_clipboard::spawn(s, draft, require_focused, fallback, tx);
            return;
        }
        if let Some(fb) = fallback {
            fb.apply(s, tx);
        }
    });
}

fn edited(s: &mut App, tx: &mut Tx) {
    s.composer.mark_edited();
    s.composer_on_change(tx);
}

impl App {
    /// A page whose composer shows, with no field, panel, menu or dialog that keys belong to.
    pub(crate) fn takes_stray_keys(&self) -> bool {
        self.composer_uncovered() && !self.other_editor_active()
    }

    pub(crate) fn other_editor_active(&self) -> bool {
        self.kernel.slots.get(&crate::panels::SIDE).focus.is_focused()
            || self.kernel.slots.get(&crate::find::FIND).input.focused
            || crate::find::split::is_loading_pending(self)
            || crate::line_comments::split::is_pending_modal_open(self)
            || self.search.focused
            || crate::plugin_host::field_focused(self)
            || self.kernel.slots.get(&crate::session_menu::MENUS).renaming().is_some()
            || self.kernel.slots.get(&crate::tabs::sections::SECTIONS).naming.editing().is_some()
            || self.kernel.slots.get(&crate::quote::QUOTE).comment.draft().is_some_and(|d| d.focused)
            || crate::files::split::ready_module(self).is_some_and(|m| (m.find_focused)(self))
    }

    /// An explicit mic click and the original editor's pending words only need
    /// the composer to be visible. Focus flags may still describe the previous frame.
    pub(crate) fn composer_uncovered(&self) -> bool {
        let menus = self.kernel.slots.get(&crate::session_menu::MENUS);
        self.composer_mounted()
            && !modal_or_narrow_blocks_composer(self)
            && !self.kernel.slots.get(&crate::switcher::SWITCHER).is_open()
            && !self.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).is_open()
            && !self.kernel.slots.get(&crate::fork::FORK).is_open()
            && !self.kernel.slots.get(&crate::message_nav::JUMP).open()
            && menus.on.is_none()
            && menus.confirming().is_none()
            && self.composer_ext.pickers.open().is_none()
            && self.kernel.slots.get(&crate::rewind::REWIND).menu.is_none()
            && !self.popup.is_open()
            && !self.project_state.home_menu_open
            && crate::pill_menu::current(self) == crate::pill_menu::PillMenu::Closed
            && !self.kernel.slots.get(&crate::connect::CONNECT).is_modal_open()
            && self.kernel.slots.get(&crate::mcp::MCP).open.is_none()
            && !self.plugins.dialog_open()
            && !self.timeline_fx.diagram.is_open()
            && !crate::files::split::ready_module(self).is_some_and(|m| (m.has_fullscreen_video)(self))
            && !crate::deep_links::asking(self)
            && !self.question_shown()
            && !self.dock_shown()
    }

    /// Whether the active route renders the composer instead of a server/session cover panel or
    /// subagent status bar.
    pub(crate) fn composer_mounted(&self) -> bool {
        if !self.has_composer() || crate::location_missing::replaces_composer(self) {
            return false;
        }
        match &*self.route {
            crate::Route::Draft(id) => self
                .tab(id)
                .is_none_or(|t| crate::view::server_unavailable::cover(&t.server).is_none()),
            crate::Route::Session { id, .. } => {
                crate::launch::saved::page_tab::root_of(self, id) == id
                    && crate::session_state::view(self, id) == crate::session_state::View::Session
            }
            crate::Route::Home | crate::Route::Automations => false,
        }
    }

    /// Focuses the composer with its caret at the end, unless it already has focus (a second
    /// key before the field took it lands after the first).
    fn focus_for_stray_key(&mut self, tx: &mut Tx) {
        if !self.composer.focused {
            let end = self.composer.text.len();
            self.composer.set_selection(end, end);
        }
        self.focus_composer(tx);
    }
}
