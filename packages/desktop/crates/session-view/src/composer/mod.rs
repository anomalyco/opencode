//! Shared OpenCode session composer (`p254`): OpenCode (Rune)'s auto-growing editor (`180pt` cap
//! with internal edge-faded scroll), attachment chips & image paste, prompt history (`history`),
//! `+` attach button, and instant Send / Stop button with `stop_glyph_swap()`.

pub mod attachments;
mod field_menu;
mod view;
pub use opencode_runtime::composer_mode as mode;
pub use opencode_ui::prompt_history as history;
pub use view::{composer, composer_in, composer_with_region, request_dock};

use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use rune::{
    Color, El, KeyEvent, MotionIntent, Shadow, Spring, SpringPair, TextEdit, TextStyle,
    Transition, Tx, col, el, icon, row, spacer, text,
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

// Virtual rows may be unmounted, including a steer that has just moved into
// the transcript. Measure plain words directly. A badge can display a title
// of any width, so only trust the actual laid-out bubble for rich content.
fn prior_width<S: TimelineHost>(s: &S, session: &str, local: &str, tx: &mut Tx) -> std::rc::Rc<std::cell::Cell<f32>> {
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
        tx.read_layout(format!("u-{id}/bubble"), move |_: &mut S, rect, tx| {
            tx.live_only();
            let one_line = crate::style::bubble_font(true).line_px() + 16.5;
            let w = rect.filter(|r| r[2] > 0.0 && r[3] > 0.0 && r[3] <= one_line)
                .map_or(f32::INFINITY, |r| r[2]);
            width.set(width.get().max(w));
        });
    };
    if let Some(inbox) = s.inbox_for(session) {
        for item in inbox.steering() {
            if !item.files.is_empty() { widest.set(f32::INFINITY); break; }
            include(&item.id, Some(&item.text));
        }
    }
    let _ = s.with_transcript(session, |t| {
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
pub fn land_steer<S: TimelineHost>(s: &mut S, session: &str, local: &str, text: &str, tx: &mut Tx) {
    if s.ends().at_end(session) || !s.smooth_timeline() || !s.smooth_scroll() || s.reduced_motion()
        || s.ends().recall.marks(session).has_activity_lane()
        || !plain_line(text)
    {
        return land(s, session, local, "prompt", tx);
    }
    tx.animated();
    tx.motion(opencode_ui::roll::SLIDE);
    tx.follow_edge();
    let scroll = format!("scroll-{session}");
    let prior = prior_width(s, session, local, tx);
    let words = text.to_owned();
    let (session, local) = (session.to_owned(), local.to_owned());
    let left = std::rc::Rc::new(std::cell::Cell::new(None));
    let start = left.clone();
    tx.read_presented("prompt", move |_: &mut S, drawn, tx| {
        tx.live_only();
        // Align the editor's 16 pt text inset with the bubble's 12 pt inset.
        start.set(drawn.map(|(r, _)| r[0] + 4.0));
    });
    let edge = std::rc::Rc::new(std::cell::Cell::new(None));
    let jump = edge.clone();
    tx.read_presented("jump-latest", move |_: &mut S, drawn, tx| {
        tx.live_only();
        jump.set(drawn.filter(|(_, alpha)| *alpha > 0.0).map(|(r, _)| r[0]));
    });
    tx.read_layout(scroll.clone(), move |s: &mut S, rect, tx| {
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
        } else if s.ends().is_far_untracked(&session) { return; }
        let row = crate::fold::row_width(r[2]);
        let right = r[0] + (r[2] + row) * 0.5;
        // A wider bubble even two rows back can cross the bend.
        let travel = row.min(right - x) - w;
        if travel > 0.0 && prior.get() <= travel * 0.72 {
            tx.launch_rising("prompt", format!("u-{local}/bubble"), 106.0);
        }
    });
}

/// Follow the timeline to its end (packages/app/src/session/timeline/virtualizer.tsx).
/// While catching up, let the new row rise with the scroll rather than launching
/// toward a mounted but off-screen destination behind the composer.
pub fn land<S: TimelineHost>(s: &mut S, session: &str, local: &str, from: &str, tx: &mut Tx) {
    let at_end = s.ends().at_end(session);
    let smooth = s.smooth_timeline() && !s.reduced_motion();
    let smooth_scroll = s.smooth_scroll() && !s.reduced_motion();
    if !at_end {
        let target = format!("scroll-{session}");
        if smooth_scroll {
            tx.scroll_to(target, 0.0, f32::MAX);
        } else {
            s.ends_mut().set_at_end(session, true);
            tx.scroll_to_y(target, f32::MAX);
        }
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
            tx.read_presented(from, move |s: &mut S, drawn, tx| {
                attachments::launch_prompt(s, &session, &local, preview_origin(drawn), tx);
            });
        } else {
            attachments::launch_prompt(s, session, local, from, tx);
        }
    }
}

/// Like [`land`], but keeps a scrolled-up timeline where it is instead of jumping to the end.
pub fn land_in_place<S: TimelineHost>(s: &mut S, session: &str, local: &str, from: &str, tx: &mut Tx) {
    if s.ends().at_end(session) {
        land(s, session, local, from, tx);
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

/// Ghost toolbar button around any label: `button-v2` ghost-muted at size normal
/// (`button.css:41-44, 247-283`), 28 tall with 6 pt corners and 11 in from its start. The chevron
/// (`editor.tsx:1108`, `-ms-0.5 -me-1` on the 6 pt gap) sits 4 after the label and 7 in from the
/// end, in `icon-icon-muted` (`icon-icon-base` while `open`). Its keyboard ring sits 2 inside it
/// (`editor.css:70-73`).
pub fn ghost_with(p: &Pal, key: &str, label: El, chevron: bool, open: bool) -> El {
    let room = chevron;
    row()
        .key(key)
        .role("button")
        .h(28.0)
        .pl(11.0)
        .pr(if room { 7.0 } else { 11.0 })
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(crate::style::INSTANT, crate::style::INSTANT)
        .focus_inset(p)
        .child(label)
        .children(room.then(|| icon(&ic::CHEVRON_DOWN, 16.0).key("chevron").color(if open { p.icon } else { p.icon_muted }).opacity_motion(crate::style::INSTANT)))
}

/// The `/` between a provider and its model (`slash.css`): the neighbouring text's size and
/// the page's 440 (`var(--font-weight-normal)` is never set), `icon-icon-faint`, 6 pt of space
/// to its ink on each side.
pub fn slash(p: &Pal, gap: f32) -> El {
    // The margins less the glyph's side bearings (`margin-inline: -0.25px -0.34px`).
    text("/").font(SLASH).color(p.icon_faint).ml((gap - 0.5).max(0.0) - 0.25).mr((gap - 0.5).max(0.0) - 0.34)
}

const SLASH: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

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
    /// Surfaces a toast when a pasted image is rejected (size limit or non-vision model).
    fn composer_paste_rejected(&mut self, _title: &str, _description: &str) {}
    /// Files pasted from the clipboard (Finder's ⌘C); true when the host attached them.
    fn composer_paste_files(&mut self, _files: &[std::path::PathBuf]) -> bool { false }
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
    fn composer_secret_chips(&self, _p: &Pal) -> Vec<El> { Vec::new() }
    fn composer_secret_editor(&self, _p: &Pal) -> Option<El> { None }
    fn composer_has_extra_payload(&self) -> bool { false }

    /// The key of the suggestion row the composer's popover highlights (`@`, `/`), which the
    /// prompt names as its active descendant while focus stays in it.
    fn composer_active_option(&self) -> Option<String> { None }
    fn composer_placeholder(&self) -> String { opencode_i18n::t!("ui.promptInput.placeholder.normal", slash = "/", at = "@") }
    /// Optional inline plugin ghost text `(text, kind)` (`"suggestion" | "hint" | "status"`),
    /// hidden while IME composing and rendered without shifting composer layout height.
    fn composer_ghost_text(&self) -> Option<(&str, &str)> { None }
    fn composer_shell_mode(&self) -> bool { false }
    /// The host renders the touch actions below the window, independently of the editor.
    fn composer_docked_actions(&self) -> bool { false }
    /// The app's spell checking setting (Desktop's `spellcheck`): the prompt marks misspelled
    /// words while it is on, outside shell mode (`editor.tsx:318`).
    fn composer_spellcheck(&self) -> bool { false }
    /// Whether the prompt shows the line-number gutter (Settings › General → Composer line
    /// numbers). On by default so hosts that don't override it keep the editor look.
    fn composer_line_numbers(&self) -> bool { true }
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
    fn composer_below_toolbar(&self, _p: &Pal) -> Option<El> { None }
    /// The height the composer holds while previews of other sizes replace its draft (Desktop's
    /// history list keeps the height it opened over, `editor.tsx:249`).
    fn composer_held_height(&self) -> Option<f32> { None }
    fn composer_on_change(&mut self, tx: &mut Tx) { tx.follow_edge(); }
    fn composer_set_hovered(&mut self, _hovered: bool) {}
    fn composer_on_key(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }
    /// Right-click on an inline mention pill inside the composer (`El::on_pill_secondary`).
    fn composer_on_pill_secondary(&mut self, _id: &str, _press: rune::PointerPress, _tx: &mut Tx) -> bool { false }
}

/// Whether the composer holds something to send: words (whitespace doesn't count), or files,
/// paths and quotes outside shell mode.
pub fn ready<S: ComposerHost>(s: &S) -> bool {
    let has_extra = !s.composer_attachments().is_empty()
        || !s.composer_path_attachments().is_empty()
        || s.composer_has_extra_payload();
    !s.composer_edit().text.trim().is_empty() || (has_extra && !s.composer_shell_mode())
}

/// Whether Send shows as Stop: the open session is busy and there's nothing to send.
pub fn stopping<S: ComposerHost>(s: &S) -> bool {
    s.composer_busy() && !ready(s) && !s.composer_dictating()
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
pub fn submit_id<S: ComposerHost>(s: &S, scope: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    (std::ptr::from_ref(s.composer_edit()), s.transcript_source_id(), scope).hash(&mut hash);
    hash.finish()
}

fn submit_target<S: ComposerHost>(s: &S, surface: u64) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    (surface, s.active_session_id()).hash(&mut hash);
    hash.finish()
}

pub fn record_send_click<S: ComposerHost>(s: &S, surface: u64, tx: &Tx) {
    SUBMIT_STOP_GUARD.set(match tx.press_point() {
        Some(point) => StopGuard::Sent { surface: submit_target(s, surface), at: s.clock(), point },
        None => StopGuard::Ready,
    });
}

pub fn stop_from_click<S: ComposerHost>(s: &mut S, surface: u64, tx: &mut Tx) {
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

/// Desktop's composer submit (`editor.tsx:1483-1497`): `icon-button-v2` in the `submit`
/// variant at `size-7 rounded-md`, as `submit.css` paints it. `bg-icon-button-contrast` under
/// the top-lit `--submit-highlight` (white at 20%, 60% on dark's light fill), ringed and
/// lifted by `--v2-elevation-button-contrast` (`theme.css:358-361,507-510`); hover and press
/// lay `--submit-hover` and `overlay-contrast-pressed` over it. Without anything to send it
/// is disabled: the same button at 40% (`submit.css:74-80`), with no hover.
pub fn submit_button(p: &Pal, live: bool) -> El {
    submit_surface(el().key("submit").role("button").size(28.0, 28.0).radius(6.0).center(), p, live)
}

/// Foreground ink for [`submit_button`] / [`submit_surface`] against `surface`: blends to 40%
/// when disabled, matching `.opacity(0.4)` without allocating an isolated GPU layer.
pub fn submit_ink(p: &Pal, surface: Color, live: bool) -> Color {
    if live { p.q.submit_text } else { crate::palette::over(surface, p.q.submit_text, 0.4) }
}

/// Button-v2 submit elevation, including the disabled 40% alpha colors, for icon and labelled buttons.
pub fn submit_surface(base: El, p: &Pal, live: bool) -> El {
    let a = if live { 1.0 } else { 0.4 };
    let dim = |c: Color| c.alpha(c.a * a);
    let shadow = |y: f32, blur: f32, spread: f32, color: Color, inset: bool| Shadow { y, blur, spread, color: dim(color), inset, ..Shadow::default() };
    let (white, black) = (Color::WHITE, Color::BLACK);
    let elevation = if p.dark {
        vec![
            shadow(1.0, 2.0, 0.0, black.alpha(0.4), false),
            shadow(0.0, 0.0, 0.5, p.q.submit_ring, false),
            shadow(-0.5, 0.0, 0.0, white.alpha(0.3), false),
        ]
    } else {
        vec![
            shadow(1.0, 1.5, 0.0, black.alpha(0.2), false),
            shadow(0.0, 0.0, 0.5, p.q.submit_ring, false),
            shadow(1.0, 2.0, 0.0, white.alpha(0.14), true),
            shadow(-1.0, 2.0, 0.0, black.alpha(0.06), true),
        ]
    };
    let b = elevation
        .into_iter()
        .fold(base.fill(dim(p.q.submit)), El::box_shadow)
        .gradient(white.alpha((if p.dark { 0.6 } else { 0.2 }) * a), white.alpha(0.0))
        .motion(Spring::NONE)
        .motion_intent(MotionIntent::CUT);
    if !live {
        // Disabled, so neither clickable nor a Tab stop (`editor.tsx:1548`), under the not-allowed cursor
        // (`packages/ui/src/actions/submit.css:79`; Desktop's cursor reset leaves `:disabled` alone).
        return b.disabled(true).focusable(false).hit().cursor(rune::Cursor::NotAllowed);
    }
    let (hover, pressed) = if p.dark { (black.alpha(0.08), black.alpha(0.4)) } else { (white.alpha(0.12), white.alpha(0.24)) };
    b.hover(hover).press(pressed).focus_default(p)
}
