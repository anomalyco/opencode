//! Shared OpenCode session composer (`p254`): OpenCode (Rune)'s auto-growing editor (`180pt` cap
//! with internal edge-faded scroll), attachment chips & image paste, prompt history (`history`),
//! `+` attach button, and instant Send / Stop button with `stop_glyph_swap()`.

pub mod attachments;
mod field_menu;
mod pills;
mod view;
pub use opencode_runtime::composer_mode as mode;
pub use opencode_ui::prompt_history as history;
pub use opencode_ui::widgets::{submit_button, submit_ink, submit_surface};
pub use view::{Embedded, composer, composer_in, composer_with_region, embedded, request_dock};

use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use rune::{
    El, KeyEvent, Spring, SpringPair, TextEdit, TextStyle, Transition, Tx, col, el, icon, spacer,
};
use rune_theme_opencode::icons as ic;

use opencode_ui::style::DICTATION_HEARD;

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::DOCK_SIDE;

/// The editor's height cap, its padding included (Desktop's `max-h-[180px]`).
pub const COMPOSER_MAX_H: f32 = 180.0;
pub const PROMPT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
/// Shell mode's editor (`editor.tsx:322`): the prompt's 13/20 at 440 in the mono face, -0.04 tracking.
pub const SHELL_PROMPT: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(20.0).tracking(-0.04);

// The recording knows whether its preview ever painted. Only the previous frame knows
// whether it is still visible. Defer the flight alone, never the edit or the send.
fn preview_origin(drawn: Option<([f32; 4], f32)>) -> &'static str {
    match drawn {
        Some(([_, _, w, h], opacity)) if w > 0.0 && h > 0.0 && opacity > 0.0 => DICTATION_HEARD,
        _ => "prompt",
    }
}

pub fn launch_queued(from: &str, target: String, landed: rune::Live<f32>, tx: &mut Tx) {
    if from == DICTATION_HEARD {
        tx.read_presented_erased(from, move |_, drawn, tx| tx.launch_gated(preview_origin(drawn), target, landed));
    } else {
        tx.launch_gated(from, target, landed);
    }
}

fn plain_line(text: &str) -> bool {
    text.len() <= 54 && !text.trim().is_empty() && !text.contains(['\r', '\n'])
        && !crate::user_markdown::scan_str(text).is_active()
        && opencode_kit::mention::session_tokens(text).is_empty()
        && opencode_kit::mention::plain_session_ids(text).is_empty()
}

mod ops {
    use opencode_kit::client::PathAttachment;
    use opencode_kit::model::{Attachment, Inbox, Transcript};
    use rune::{TextEdit, Tx};

    use super::{ComposerHost, attachments};
    use crate::TimelineHost;
    use crate::jump::Ends;
    use crate::working::Working;

    pub(super) type LayoutRead = Box<dyn FnOnce(&mut dyn LandOps, Option<[f32; 4]>, &mut Tx)>;
    pub(super) type PresentedRead =
        Box<dyn FnOnce(&mut dyn LandOps, Option<([f32; 4], f32)>, &mut Tx)>;

    pub(super) trait LandOps: 'static {
        fn ends(&self) -> &Ends;
        fn return_to_end(&mut self, session: &str);
        fn watch_glide(&self, session: &str, tx: &mut Tx);
        fn inbox_for(&self, session: &str) -> Option<&Inbox>;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
        fn session_revert(&self, session: &str) -> Option<&str>;
        fn working_state(&self) -> &Working;
        fn smooth_timeline(&self) -> bool;
        fn smooth_scroll(&self) -> bool;
        fn reduced_motion(&self) -> bool;
        fn read_layout(&self, tx: &mut Tx, key: String, f: LayoutRead);
        fn read_presented(&self, tx: &mut Tx, key: String, f: PresentedRead);
        fn launch_prompt(&mut self, session: &str, local: &str, from: &str, tx: &mut Tx);
    }

    const _: Option<&dyn LandOps> = None;

    impl<S: TimelineHost> LandOps for S {
        fn ends(&self) -> &Ends { <S as TimelineHost>::ends(self) }
        fn return_to_end(&mut self, session: &str) { crate::jump::return_to_end(self, session); }
        fn watch_glide(&self, session: &str, tx: &mut Tx) { crate::jump::watch_glide(self, session, tx); }
        fn inbox_for(&self, session: &str) -> Option<&Inbox> {
            <S as TimelineHost>::inbox_for(self, session)
        }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
            let _ = <S as TimelineHost>::with_transcript(self, session, f);
        }
        fn session_revert(&self, session: &str) -> Option<&str> {
            <S as TimelineHost>::session_revert(self, session)
        }
        fn working_state(&self) -> &Working { <S as TimelineHost>::working_state(self) }
        fn smooth_timeline(&self) -> bool { <S as TimelineHost>::smooth_timeline(self) }
        fn smooth_scroll(&self) -> bool { <S as TimelineHost>::smooth_scroll(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn read_layout(&self, tx: &mut Tx, key: String, f: LayoutRead) {
            tx.read_layout(key, move |s: &mut S, rect, tx| f(s, rect, tx));
        }
        fn read_presented(&self, tx: &mut Tx, key: String, f: PresentedRead) {
            tx.read_presented(key, move |s: &mut S, drawn, tx| f(s, drawn, tx));
        }
        fn launch_prompt(&mut self, session: &str, local: &str, from: &str, tx: &mut Tx) {
            attachments::launch_prompt(self, session, local, from, tx);
        }
    }

    pub(super) trait ComposerOps: 'static {
        fn composer_edit(&self) -> &TextEdit;
        fn composer_edit_mut(&mut self) -> &mut TextEdit;
        fn composer_busy(&self) -> bool;
        fn composer_stop(&mut self, tx: &mut Tx);
        fn composer_attachments(&self) -> &[Attachment];
        fn composer_paste_attachment(&mut self, attachment: Attachment) -> bool;
        fn composer_accepts_images(&self) -> bool;
        fn composer_stage_pasted_image(
            &mut self,
            mime: &str,
            ext: &str,
            bytes: &[u8],
        ) -> Option<attachments::PasteOutcome>;
        fn composer_stage_pasted_text(&mut self, text: &str) -> Option<attachments::PasteOutcome>;
        fn composer_paste_rejected(&mut self, title: &str, description: &str);
        fn composer_paste_files(&mut self, files: &[std::path::PathBuf]) -> bool;
        #[cfg(target_arch = "wasm32")]
        fn composer_paste_web_files(&mut self, files: &[rune::WebFile]) -> bool;
        fn composer_path_attachments(&self) -> &[PathAttachment];
        fn composer_has_extra_payload(&self) -> bool;
        fn composer_shell_mode(&self) -> bool;
        fn composer_dictating(&self) -> bool;
        fn composer_on_change(&mut self, tx: &mut Tx);
        fn transcript_source_id(&self) -> u64;
        fn active_session_id(&self) -> Option<&str>;
        fn clock(&self) -> f64;
    }

    const _: Option<&dyn ComposerOps> = None;

    impl<S: ComposerHost> ComposerOps for S {
        fn composer_edit(&self) -> &TextEdit { <S as ComposerHost>::composer_edit(self) }
        fn composer_edit_mut(&mut self) -> &mut TextEdit {
            <S as ComposerHost>::composer_edit_mut(self)
        }
        fn composer_busy(&self) -> bool { <S as ComposerHost>::composer_busy(self) }
        fn composer_stop(&mut self, tx: &mut Tx) { <S as ComposerHost>::composer_stop(self, tx); }
        fn composer_attachments(&self) -> &[Attachment] {
            <S as ComposerHost>::composer_attachments(self)
        }
        fn composer_paste_attachment(&mut self, attachment: Attachment) -> bool {
            <S as ComposerHost>::composer_paste_attachment(self, attachment)
        }
        fn composer_accepts_images(&self) -> bool {
            <S as ComposerHost>::composer_accepts_images(self)
        }
        fn composer_stage_pasted_image(
            &mut self,
            mime: &str,
            ext: &str,
            bytes: &[u8],
        ) -> Option<attachments::PasteOutcome> {
            <S as ComposerHost>::composer_stage_pasted_image(self, mime, ext, bytes)
        }
        fn composer_stage_pasted_text(&mut self, text: &str) -> Option<attachments::PasteOutcome> {
            <S as ComposerHost>::composer_stage_pasted_text(self, text)
        }
        fn composer_paste_rejected(&mut self, title: &str, description: &str) {
            <S as ComposerHost>::composer_paste_rejected(self, title, description);
        }
        fn composer_paste_files(&mut self, files: &[std::path::PathBuf]) -> bool {
            <S as ComposerHost>::composer_paste_files(self, files)
        }
        #[cfg(target_arch = "wasm32")]
        fn composer_paste_web_files(&mut self, files: &[rune::WebFile]) -> bool {
            <S as ComposerHost>::composer_paste_web_files(self, files)
        }
        fn composer_path_attachments(&self) -> &[PathAttachment] {
            <S as ComposerHost>::composer_path_attachments(self)
        }
        fn composer_has_extra_payload(&self) -> bool {
            <S as ComposerHost>::composer_has_extra_payload(self)
        }
        fn composer_shell_mode(&self) -> bool { <S as ComposerHost>::composer_shell_mode(self) }
        fn composer_dictating(&self) -> bool { <S as ComposerHost>::composer_dictating(self) }
        fn composer_on_change(&mut self, tx: &mut Tx) {
            <S as ComposerHost>::composer_on_change(self, tx);
        }
        fn transcript_source_id(&self) -> u64 { <S as TimelineHost>::transcript_source_id(self) }
        fn active_session_id(&self) -> Option<&str> {
            <S as TimelineHost>::active_session_id(self)
        }
        fn clock(&self) -> f64 { <S as TimelineHost>::clock(self) }
    }
}

// Virtual rows may be unmounted, including a steer that has just moved into
// the transcript. Measure plain words directly. A badge can display a title
// of any width, so only trust the actual laid-out bubble for rich content.
#[inline(never)]
fn prior_width(s: &dyn ops::LandOps, session: &str, local: &str, tx: &mut Tx) -> std::rc::Rc<std::cell::Cell<f32>> {
    use opencode_kit::model::{Message, NoticeKind};
    let widest = std::rc::Rc::new(std::cell::Cell::new(0.0_f32));
    let mut include = |id: &str, text: Option<&str>| {
        if id == local || !widest.get().is_finite() { return; }
        if crate::timeline::attachments::any(id) || !opencode_kit::model::user_comments(id).is_empty() {
            widest.set(f32::INFINITY);
            return;
        }
        if let Some(text) = text.filter(|v| plain_line(v))
            && opencode_kit::mention::user_mentions(id).is_empty()
        {
            let w = crate::fold::one_line_bubble(text, crate::style::bubble_max() - 24.0);
            widest.set(widest.get().max(w.unwrap_or(f32::INFINITY)));
            return;
        }
        let width = widest.clone();
        s.read_layout(tx, format!("u-{id}/bubble"), Box::new(move |_, rect, tx| {
            tx.live_only();
            let one_line = crate::style::bubble_font(true).line_px() + 16.5;
            let w = rect.filter(|r| r[2] > 0.0 && r[3] > 0.0 && r[3] <= one_line)
                .map_or(f32::INFINITY, |r| r[2]);
            width.set(width.get().max(w));
        }));
    };
    if let Some(inbox) = s.inbox_for(session) {
        for item in inbox.steering() {
            if !item.files.is_empty() { widest.set(f32::INFINITY); break; }
            include(&item.id, Some(&item.text));
        }
    }
    s.visit_transcript(session, &mut |t| {
        for msg in t.messages[..t.visible_len(s.session_revert(session))].iter().rev() {
            // A job report can fold into the turn between two delivered
            // prompts. Keep looking through it, without inflating cold text.
            match msg {
                Message::User { id, text } => include(id, text.as_live_str()),
                Message::Notice(n) if !matches!(n.kind, NoticeKind::Idle(_)) => continue,
                _ => break,
            }
        }
    });
    widest
}

/// Read the source and the actual Jump button (including localized pill styles)
/// before the commit clears the editor. Both use window coordinates.
#[inline]
pub fn land_steer<S: TimelineHost>(s: &mut S, session: &str, local: &str, text: &str, tx: &mut Tx) {
    land_steer_inner(s, session, local, text, tx);
}

#[inline(never)]
fn land_steer_inner(s: &mut dyn ops::LandOps, session: &str, local: &str, text: &str, tx: &mut Tx) {
    if s.ends().at_end(session) || !s.smooth_timeline() || !s.smooth_scroll() || s.reduced_motion()
        || s.ends().recall.marks(session).has_activity_lane()
        || !plain_line(text)
    {
        return land_inner(s, session, local, "prompt", tx);
    }
    tx.animated();
    tx.motion(opencode_ui::roll::SLIDE);
    tx.follow_edge();
    let scroll = format!("scroll-{session}");
    let prior = prior_width(s, session, local, tx);
    let was_far = s.ends().is_far_untracked(session);
    s.return_to_end(session);
    s.watch_glide(session, tx);
    let words = text.to_owned();
    let local = local.to_owned();
    let left = std::rc::Rc::new(std::cell::Cell::new(None));
    let start = left.clone();
    s.read_presented(tx, "prompt".to_owned(), Box::new(move |_, drawn, tx| {
        tx.live_only();
        // Align the editor's 16 pt text inset with the bubble's 12 pt inset.
        start.set(drawn.map(|(r, _)| r[0] + 4.0));
    }));
    let edge = std::rc::Rc::new(std::cell::Cell::new(None));
    let jump = edge.clone();
    s.read_presented(tx, "jump-latest".to_owned(), Box::new(move |_, drawn, tx| {
        tx.live_only();
        jump.set(drawn.filter(|(_, alpha)| *alpha > 0.0).map(|(r, _)| r[0]));
    }));
    s.read_layout(tx, scroll.clone(), Box::new(move |_, rect, tx| {
        let Some((r, w)) = rect.and_then(|r| {
            let w = crate::fold::one_line_bubble(&words, crate::fold::text_width(r[2], false))?;
            Some((r, w))
        }) else {
            return tx.scroll_to(scroll, 0.0, f32::MAX);
        };
        tx.scroll_to_glide(scroll, 0.0, f32::MAX, rune::ScrollGlide::new()
            .spring(Spring::new(0.225, 0.0)).pre_jump(false));
        let Some(x) = left.get() else { return };
        // The launch bends toward the right. Keep its initial turn clear of Jump.
        if opencode_i18n::direction() == opencode_i18n::Direction::Rtl
            || rune::Direction::of(&words) == Some(rune::Direction::Rtl) { return; }
        if let Some(button) = edge.get() {
            if x + w + 8.0 > button { return; }
        } else if was_far { return; }
        let row = crate::fold::row_width(r[2]);
        let right = r[0] + (r[2] + row) * 0.5;
        // A wider bubble even two rows back can cross the bend.
        let travel = row.min(right - x) - w;
        if travel > 0.0 && prior.get() <= travel * 0.72 {
            tx.launch_rising("prompt", format!("u-{local}/bubble"), 106.0);
        }
    }));
}

/// Follow the timeline to its end (packages/app/src/session/timeline/virtualizer.tsx).
/// While catching up, let the new row rise with the scroll rather than launching
/// toward a mounted but off-screen destination behind the composer.
#[inline]
pub fn land<S: TimelineHost>(s: &mut S, session: &str, local: &str, from: &str, tx: &mut Tx) {
    land_inner(s, session, local, from, tx);
}

#[inline(never)]
fn land_inner(s: &mut dyn ops::LandOps, session: &str, local: &str, from: &str, tx: &mut Tx) {
    let at_end = s.ends().at_end(session);
    let smooth = s.smooth_timeline() && !s.reduced_motion();
    let smooth_scroll = s.smooth_scroll() && !s.reduced_motion();
    let target = format!("scroll-{session}");
    if !at_end {
        s.return_to_end(session);
        if smooth_scroll {
            s.watch_glide(session, tx);
            tx.scroll_to(target, 0.0, f32::MAX);
        } else {
            tx.scroll_to_y(target, f32::MAX);
        }
    } else {
        // Selecting text at the bottom detaches bottom-following without moving the viewport off
        // its end; re-pin it so the new prompt and reply stay in view.
        tx.scroll_to_y(target, f32::MAX);
    }
    if !smooth {
        // An instant commit would also cancel the independent scroll glide.
        if !at_end && smooth_scroll { tx.animated(); } else { tx.instant(); }
        return;
    }
    tx.animated();
    tx.motion(opencode_ui::roll::SLIDE);
    tx.follow_edge();
    if at_end && s.ends().can_launch_prompt(session) {
        tx.unclipped_flights();
        if from == DICTATION_HEARD {
            let (session, local) = (session.to_owned(), local.to_owned());
            s.read_presented(tx, from.to_owned(), Box::new(move |s, drawn, tx| {
                s.launch_prompt(&session, &local, preview_origin(drawn), tx);
            }));
        } else {
            s.launch_prompt(session, local, from, tx);
        }
    }
}

/// Like [`land`], but keeps a scrolled-up timeline where it is instead of jumping to the end.
#[inline]
pub fn land_in_place<S: TimelineHost>(s: &mut S, session: &str, local: &str, from: &str, tx: &mut Tx) {
    land_in_place_inner(s, session, local, from, tx);
}

#[inline(never)]
fn land_in_place_inner(s: &mut dyn ops::LandOps, session: &str, local: &str, from: &str, tx: &mut Tx) {
    if s.ends().at_end(session) {
        land_inner(s, session, local, from, tx);
    } else if s.smooth_timeline() && !s.reduced_motion() {
        tx.animated();
        tx.motion(opencode_ui::roll::SLIDE);
    } else {
        tx.instant();
    }
}

/// The composer box's corner radius: Desktop's form is `rounded-xl`, 10 px (`editor.tsx:254`).
/// The new-session Easter egg's paddle grows out of the composer from this radius.
pub use opencode_ui::style::COMPOSER_RADIUS as RADIUS;

/// Renders the shared composer in its bottom dock (`12pt` side and bottom inset, matching
/// `jump-lane` so the timeline runs right down to its top edge).
pub fn dock<S: ComposerHost>(s: &S, p: &Pal) -> El {
    col()
        .key("dock")
        .w_full()
        .center()
        .px(DOCK_SIDE)
        .pb(DOCK_SIDE)
        .child(composer(s, p))
}

pub use opencode_ui::style::composer_fill;

/// The two glyphs of the submit button changing places: the leaving one shrinks away as the
/// arriving one grows in, quickly and without bounce.
pub fn stop_glyph_swap() -> Transition {
    Transition::scale(0.5)
        .allow_small_scale()
        .springs(SpringPair::new(Spring::new(0.2, 0.0), Spring::new(0.14, 0.0)))
}

/// Whether `ev` is one of `prompt.stop`'s keys (Esc and Ctrl+G unless Settings changed them),
/// which stop a running session in the composer.
pub fn is_stop_shortcut(ev: &KeyEvent) -> bool { crate::keymap::Bind::Stop.matches(ev) }

/// `is_stop_shortcut`, following keyboard layout and physical-key fallback on non-Latin layouts
/// (`packages/app/src/shell/commands/keymap.ts`, `opencode#66179`).
pub fn is_stop_shortcut_tx(ev: &KeyEvent, tx: &Tx) -> bool { crate::keymap::Bind::Stop.matches_tx(ev, tx) }

/// Default `+` attach button at the start of the toolbar (`⌘U`). The pickers start 4 after it
/// (`ms-1`), the toolbar's 2 pt gap and its own 2.
pub fn attach_button<S: ComposerHost>(p: &Pal) -> El {
    el()
        .key("add")
        .role("button")
        .label_static(opencode_i18n::t!("ui.promptInput.add"))
        .help(opencode_i18n::t!("ui.promptInput.add"))
        .help_keys(crate::keymap::Bind::Attach.keycaps())
        .size(28.0, 28.0)
        .mr(2.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(S::composer_pick_attachment)
        .child(icon(&ic::PLUS, 16.0).color(p.icon_muted))
}

/// Per-window composer state (`ViewState::composer`) for hosts that manage multiple sessions by ID.
#[derive(Clone, Debug, Default)]
pub struct ComposerState {
    pub files: std::collections::HashMap<String, Vec<Attachment>>,
    pub paths: std::collections::HashMap<String, Vec<PathAttachment>>,
    pub uploading: std::collections::HashMap<String, Vec<String>>,
    pub history: history::PromptHistory<String>,
    pub stopped: std::collections::HashSet<String>,
}

impl ComposerState {
    pub fn files(&self, session: &str) -> &[Attachment] { self.files.get(session).map_or(&[], Vec::as_slice) }
    pub fn paths(&self, session: &str) -> &[PathAttachment] { self.paths.get(session).map_or(&[], Vec::as_slice) }
    pub fn uploading(&self, session: &str) -> &[String] { self.uploading.get(session).map_or(&[], Vec::as_slice) }

    pub fn add_file(&mut self, session: &str, a: Attachment) {
        attachments::push_unique(self.files.entry(session.to_owned()).or_default(), a);
    }

    pub fn remove_file(&mut self, session: &str, id: &str) {
        if let Some(list) = self.files.get_mut(session) { list.retain(|f| crate::images::identity(f) != id); }
    }

    pub fn add_path(&mut self, session: &str, p: PathAttachment) {
        let list = self.paths.entry(session.to_owned()).or_default();
        if !list.iter().any(|x| x.path == p.path) { list.push(p); }
    }

    pub fn remove_path(&mut self, session: &str, path: &str) {
        if let Some(list) = self.paths.get_mut(session) { list.retain(|f| f.path != path); }
    }

    pub fn take(&mut self, session: &str) -> (Vec<Attachment>, Vec<PathAttachment>) {
        (self.files.remove(session).unwrap_or_default(), self.paths.remove(session).unwrap_or_default())
    }

    pub fn restore(&mut self, session: &str, files: Vec<Attachment>, paths: Vec<PathAttachment>) {
        for a in files { self.add_file(session, a); }
        for p in paths { self.add_path(session, p); }
    }
}

/// Host hooks for the shared session composer. Defaults give a minimal host auto-grow,
/// attachment chips, image paste, `+` attach button, and Send / Stop with ~20 lines of glue,
/// while letting OpenCode (Rune) plug in its pickers, slash/mention menus, queue face, and dictation.
pub trait ComposerHost: TimelineHost {
    fn composer_edit(&self) -> &TextEdit;
    fn composer_edit_mut(&mut self) -> &mut TextEdit;

    fn composer_busy(&self) -> bool {
        self.active_session_id().is_some_and(|id| self.is_session_live(id))
    }
    fn composer_send(&mut self, tx: &mut Tx);
    fn composer_send_in_place(&mut self, tx: &mut Tx) {
        self.composer_send(tx);
    }
    fn composer_shift_held(&self) -> bool { false }
    /// Whether bare Alt/Option is currently held (for `Alt+Click` to `@`-mention an attachment,
    /// `editor.tsx:990-1018`, `opencode#68157`).
    fn composer_alt_held(&self) -> bool { false }
    /// Attachment key (`inline_attachment_key` or `path_attachment_key`) highlighted in the open
    /// `@` mentions popover, used to highlight that chip and dim the others (`editor.tsx:207`).
    fn composer_active_attachment(&self) -> Option<String> { None }
    /// Inserts an inline `@` mention pill for composer attachment `key` (`opencode#68157`).
    fn composer_mention_attachment(&mut self, _key: &str, _tx: &mut Tx) {}
    fn composer_stop(&mut self, tx: &mut Tx);

    fn composer_attachments(&self) -> &[Attachment] { &[] }
    /// Shared surface for the first file card when a file-only draft goes to the queue.
    fn composer_queue_card_key(&self, _file: &str) -> Option<String> { None }
    fn composer_remove_attachment(&mut self, _identity: &str) {}
    fn composer_paste_attachment(&mut self, _attachment: Attachment) -> bool { false }
    /// Whether the currently selected model accepts inline image attachments.
    fn composer_accepts_images(&self) -> bool { true }
    /// Stages pathless clipboard image bytes as an uploaded path attachment when the selected model
    /// cannot read images inline; returning `None` falls back to [`Self::composer_paste_rejected`].
    fn composer_stage_pasted_image(
        &mut self,
        _mime: &str,
        _ext: &str,
        _bytes: &[u8],
    ) -> Option<attachments::PasteOutcome> {
        None
    }
    /// Stages large pasted clipboard text as an uploaded `pasted-text-N.txt` path attachment so
    /// oversized pastes do not block editor shaping; returning `None` falls back to inline paste.
    fn composer_stage_pasted_text(&mut self, _text: &str) -> Option<attachments::PasteOutcome> {
        None
    }
    /// Surfaces a toast when a pasted image is rejected (size limit, or non-vision host without staging).
    fn composer_paste_rejected(&mut self, _title: &str, _description: &str) {}
    /// Files pasted from the clipboard (Finder's ⌘C); true when the host attached them.
    fn composer_paste_files(&mut self, _files: &[std::path::PathBuf]) -> bool { false }
    /// Browser files pasted from the clipboard on web; true when the host accepted them.
    #[cfg(target_arch = "wasm32")]
    fn composer_paste_web_files(&mut self, _files: &[rune::WebFile]) -> bool { false }
    /// Reads the clipboard into the composer (used by the native context-menu Paste item).
    fn composer_request_paste(&mut self, tx: &mut Tx) { tx.request_paste(); }
    fn composer_pick_attachment(&mut self, _tx: &mut Tx) {}

    fn composer_path_attachments(&self) -> &[PathAttachment] { &[] }
    fn composer_remove_path_attachment(&mut self, _path: &str) {}
    /// Uploads still copying, by id, file name and percent sent.
    fn composer_uploading(&self) -> Vec<(String, String, u32)> { Vec::new() }
    /// The upload card's cancel.
    fn composer_cancel_upload(&mut self, _id: &str) {}
    fn composer_quote_chips(&self, _p: &Pal) -> Vec<El> { Vec::new() }
    fn composer_has_extra_payload(&self) -> bool { false }

    /// The key of the suggestion row the composer's popover highlights (`@`, `/`), which the
    /// prompt names as its active descendant while focus stays in it.
    fn composer_active_option(&self) -> Option<String> { None }
    /// The key of the currently open composer suggestion listbox (`"mentions"`, `"directory"`, or
    /// `"commands"`) while focus belongs to the prompt, even when the popup has zero matches.
    fn composer_active_popup(&self) -> Option<&'static str> {
        None
    }
    fn composer_placeholder(&self) -> String {
        opencode_i18n::t!("ui.promptInput.placeholder.normal", slash = "/", at = "@")
    }
    /// Optional inline plugin ghost text `(text, kind)` (`"suggestion" | "hint" | "status"`),
    /// hidden while IME composing and rendered without shifting composer layout height.
    fn composer_ghost_text(&self) -> Option<(&str, &str)> { None }
    fn composer_shell_mode(&self) -> bool { false }
    /// The host renders the touch actions below the window, independently of the editor.
    fn composer_docked_actions(&self) -> bool { false }
    /// The app's spell checking setting (Desktop's `spellcheck`): the prompt marks misspelled
    /// words while it is on, outside shell mode (`editor.tsx:318`).
    fn composer_spellcheck(&self) -> bool { false }
    fn composer_dictating(&self) -> bool { false }
    /// The composer sits on docks above it (`data-dock-border-underlay`, a session's): a 0.5 pt
    /// ring of the page's colour under its elevation masks the tray edges it overlaps.
    fn composer_border_underlay(&self) -> bool { false }
    /// A queued prompt is open in the composer for an edit: Return confirms it, never stops.
    fn composer_editing(&self) -> bool { false }
    fn composer_face(&self, _p: &Pal) -> Option<Vec<El>> { None }
    fn composer_face_transition(&self) -> Transition { Transition::none() }
    /// Optional shared-element flight key when the composer transitions between a centered draft
    /// page and its docked session position on the same window.
    fn composer_flight_key(&self) -> Option<String> {
        None
    }
    /// Whether this composer is the docked session destination of [`Self::composer_flight_key`]
    /// (`true`) rather than the centered draft source (`false`).
    fn composer_flight_destination(&self) -> bool {
        self.composer_border_underlay()
    }
    /// Whether the face draws its own surfaces (the Classic question's raised body over its
    /// footer tray), so the composer's card steps back while it shows.
    fn composer_face_bare(&self) -> bool { false }
    fn composer_toolbar_items(&self, p: &Pal, _scope: &str, _queues: bool) -> Vec<El> {
        vec![attach_button::<Self>(p), spacer().key("room").h(28.0).min_w(0.0)]
    }
    /// Trailing toolbar controls placed immediately before `submit-slot` so they travel together
    /// with `submit-slot` as one right-aligned cluster during width changes and launch flights.
    fn composer_toolbar_trailing(&self, _p: &Pal, _scope: &str) -> Vec<El> {
        Vec::new()
    }
    fn composer_before_editor(&self, _p: &Pal) -> Option<El> { None }
    /// Optional replacement for the prompt input area alone, keeping attachment chips and the
    /// bottom toolbar intact (for example, an empty-draft dictation stage).
    fn composer_editor_face(&self, _p: &Pal) -> Option<El> { None }
    /// The height the composer holds while previews of other sizes replace its draft (Desktop's
    /// history list keeps the height it opened over, `editor.tsx:249`).
    fn composer_held_height(&self) -> Option<f32> { None }
    fn composer_on_change(&mut self, tx: &mut Tx) { tx.follow_edge(); }
    /// Called when the prompt caret or selection changes without text mutation (and immediately
    /// after [`Self::composer_on_change`] when an edit also moves the caret).
    fn composer_on_selection(&mut self, _tx: &mut Tx) {}
    fn composer_on_key(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }
    /// Right-click on an inline mention pill inside the composer (`El::on_pill_secondary`).
    fn composer_on_pill_secondary(&mut self, _id: &str, _press: rune::PointerPress, _tx: &mut Tx) -> bool { false }
}

/// Whether the composer holds something to send: words (whitespace doesn't count), or files,
/// paths and quotes outside shell mode.
#[inline]
pub fn ready<S: ComposerHost>(s: &S) -> bool { ready_inner(s) }

#[inline(never)]
fn ready_inner(s: &dyn ops::ComposerOps) -> bool {
    let has_extra = !s.composer_attachments().is_empty()
        || !s.composer_path_attachments().is_empty()
        || s.composer_has_extra_payload();
    !s.composer_edit().text.trim().is_empty() || (has_extra && !s.composer_shell_mode())
}

/// Whether Send shows as Stop: the open session is busy and there's nothing to send.
#[inline]
pub fn stopping<S: ComposerHost>(s: &S) -> bool { stopping_inner(s) }

#[inline(never)]
fn stopping_inner(s: &dyn ops::ComposerOps) -> bool {
    s.composer_busy() && !ready_inner(s) && !s.composer_dictating()
}

/// Match packages/app/src/composer/editor/editor.tsx's 400 ms double-click
/// protection, scoped to one button and one pair of pointer presses.
pub const STOP_AFTER_SEND_SECS: f64 = 0.4;

#[derive(Clone, Copy, Default)]
enum StopGuard {
    #[default]
    Ready,
    Sent { surface: u64, at: f64, point: rune::PointerEvent },
}

thread_local! {
    static SUBMIT_STOP_GUARD: std::cell::Cell<StopGuard> = const { std::cell::Cell::new(StopGuard::Ready) };
}

/// Capture the mounted button, then resolve its session at press time. Send
/// synchronously promotes a draft into the session the second click will see.
#[inline]
pub fn submit_id<S: ComposerHost>(s: &S, scope: &str) -> u64 { submit_id_inner(s, scope) }

#[inline(never)]
fn submit_id_inner(s: &dyn ops::ComposerOps, scope: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    (std::ptr::from_ref(s.composer_edit()), s.transcript_source_id(), scope).hash(&mut hash);
    hash.finish()
}

#[inline(never)]
fn submit_target(s: &dyn ops::ComposerOps, surface: u64) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    (surface, s.active_session_id()).hash(&mut hash);
    hash.finish()
}

#[inline]
pub fn record_send_click<S: ComposerHost>(s: &S, surface: u64, tx: &Tx) {
    record_send_click_inner(s, surface, tx);
}

#[inline(never)]
fn record_send_click_inner(s: &dyn ops::ComposerOps, surface: u64, tx: &Tx) {
    SUBMIT_STOP_GUARD.set(match tx.press_point() {
        Some(point) => StopGuard::Sent { surface: submit_target(s, surface), at: s.clock(), point },
        None => StopGuard::Ready,
    });
}

#[inline]
pub fn stop_from_click<S: ComposerHost>(s: &mut S, surface: u64, tx: &mut Tx) {
    stop_from_click_inner(s, surface, tx);
}

#[inline(never)]
fn stop_from_click_inner(s: &mut dyn ops::ComposerOps, surface: u64, tx: &mut Tx) {
    // Consume once. Rune pairs clicks within four window points. Keyboard and
    // accessibility activation have no press point and always reach Stop.
    if let StopGuard::Sent { surface: sent, at, point } = SUBMIT_STOP_GUARD.take()
        && sent == submit_target(s, surface) && (0.0..STOP_AFTER_SEND_SECS).contains(&(s.clock() - at))
        && let Some(p) = tx.press_point()
        && p.pointer_kind() == point.pointer_kind() && p.pointer_id() == point.pointer_id()
        && (p.window_x - point.window_x).hypot(p.window_y - point.window_y) <= 4.0
    {
        return;
    }
    s.composer_stop(tx);
}
