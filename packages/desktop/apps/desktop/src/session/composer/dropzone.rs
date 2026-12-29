//! Desktop host adapter for `opencode-feature-composer-input::dropzone`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::dropzone::{
    AttachmentInput, Dropzone, DropzoneHost, Due, Effect, Event, fade,
};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_composer_input::dropzone::{label, layer};

use std::path::{Path, PathBuf};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_composer_input::dropzone::step;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kernel::AppEnv;

use opencode_pickers::PickerHost as _;
use rune::{El, Tx};
use session_view::composer::ComposerHost as _;
use session_view::dock::DockHost as _;
use session_view::palette::Pal;

use crate::{App, Route};

impl DropzoneHost for App {
    fn dropzone(&self) -> Dropzone {
        self.composer_ext.attach.drop
    }

    fn dropzone_mut(&mut self) -> &mut Dropzone {
        &mut self.composer_ext.attach.drop
    }

    fn attachment_input(&self) -> AttachmentInput {
        App::attachment_input(self)
    }

    fn attach_path(&mut self, path: &Path) {
        App::attach_path(self, path);
    }
}

/// Whether the composer may currently accept dropped files or pasted binary/file attachments:
/// blocked when no composer is visible, Settings is open, any modal dialog is open, or Shell
/// Mode (`!`) is active.
pub(crate) fn accepts_attachments(s: &App) -> bool {
    s.has_composer()
        && !s.settings_open()
        && !crate::location_missing::replaces_composer(s)
        && !crate::plugin_host::services::ui::any_dialog_open(s)
        && !s.composer_shell_mode()
}

/// Rune checks this on hover and again at release. Keyboard focus may belong to a
/// side pane or a popover; the destination is always the visible prompt on this route.
fn accepts_drop(s: &App) -> bool {
    let question = session_view::dock::question::Target::current(s).is_some();
    ((question && !s.settings_open() && !crate::plugin_host::services::ui::any_dialog_open(s))
        || (accepts_attachments(s) && s.composer_mounted() && !s.dock_shown()))
        && match &*s.route {
            Route::Session { id, .. } => {
                (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION)
                    && s.displayed_session(id) == Some(id.as_str())
            }
            Route::Draft(_) => true,
            Route::Home | Route::Automations => false,
        }
}

/// Only the page takes workspace tree drags, so starting a drag in Files or Review
/// doesn't immediately offer to mention the file in its own pane.
#[cfg(not(target_arch = "wasm32"))]
fn tree_drag(s: &App, paths: &[PathBuf]) -> bool {
    paths.len() == 1 && s.kernel.slots.untracked(&crate::open_in::OPEN_IN).is_dragged_path(&paths[0])
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn screen(el: El, covered: bool) -> El {
    // Rune delivers browser `File` drops through `on_drop_file_handles` and does not evaluate
    // `accepts_drag` for opaque web drags, so check `!covered && accepts_drop(s)` in
    // `drop_feedback` (for browser `dropEffect` and drop-time refusal), `on_drop_hover` (overlay
    // visibility), and `drop_handles` (defense-in-depth).
    el.on_drop_file_handles(move |s: &mut App, handles, tx| drop_handles(s, handles, tx, covered))
        .drop_feedback(move |s: &App, _| {
            if !covered && accepts_drop(s) {
                rune::DropFeedback::copy()
            } else {
                rune::DropFeedback::none()
            }
        })
        .on_drop_hover(move |s: &mut App, over, tx| {
            let over = over && !covered && accepts_drop(s);
            hover(s, over, tx);
        })
}

#[cfg(target_arch = "wasm32")]
fn drop_handles(s: &mut App, handles: &[rune::FileHandle], tx: &mut Tx, covered: bool) {
    if covered || !accepts_drop(s) {
        return;
    }
    if let Some(target) = session_view::dock::question::Target::current(s) {
        hover(s, false, tx);
        s.dock_read_images(target, handles.to_vec());
        return;
    }
    self::drop(s, &[], tx);
    if !handles.is_empty() {
        tx.follow_edge();
        crate::attachments::attach_handles(s, handles.to_vec());
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn screen(el: El, covered: bool) -> El {
    el.on_drop_files(drop)
        .accepts_files(|path| !session_view::images::drag::is_own(path))
        .accepts_drag(move |s: &App, paths| {
            // Captures open even without a composer. A tree drag of a .runecap
            // stays a mention and doesn't fall back to the diagnostic viewer.
            if crate::diag_viewer::is_single_external_runecap_for(s, paths) {
                return true;
            }
            if tree_drag(s, paths) {
                return false;
            }
            !covered && accepts_drop(s)
        })
        .on_drop_hover(hover)
}

pub(crate) fn composer(el: El) -> El {
    el.on_drop_files(drop)
        .accepts_files(session_view::images::drag::is_own)
        .accepts_drag(|s: &App, _| accepts_drop(s))
        .on_drop_hover(hover)
}

pub fn hover(s: &mut App, over: bool, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    let over = over && !tx.drag_paths().is_some_and(|paths| crate::diag_viewer::is_single_external_runecap_for(s, paths));
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (crate::attachments::split::eager_module().dropzone_hover)(s, over, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = crate::attachments::split::ready_module(s) {
        (m.dropzone_hover)(s, over, tx);
    } else {
        hover_unloaded(s, over, tx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn page(el: El) -> El {
    el.on_drop_files(mention)
        .accepts_drag(|s: &App, paths| !s.dock_shown() && tree_drag(s, paths) && accepts_drop(s))
        .on_drop_hover(hover)
}

#[cfg(not(target_arch = "wasm32"))]
fn mention(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    if let Some(rel) = s.kernel.slots.get(&crate::open_in::OPEN_IN).take_dragged_rel(&paths[0]) {
        opencode_feature_composer_input::dropzone::drop(s, &[], tx);
        let shown = crate::mentions::shown_path(&rel);
        let caret = s.composer.focus.min(s.composer.text.len());
        s.composer.replace_with_pill(caret..caret, format!("file:{shown}"), &format!("@{shown}"));
        s.composer.insert(" ");
        s.composer.focused = true;
        s.composer.mark_edited();
        s.composer_on_change(tx);
        tx.focus("prompt", false);
        tx.instant();
    }
}

pub fn drop(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::diag_viewer::try_open_dropped_paths(s, paths, tx) {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if s.dock_shown() {
        hover(s, false, tx);
        if let Some(target) = session_view::dock::question::Target::current(s) {
            s.dock_read_images(target, paths.iter().map(rune::FileHandle::from_path).collect());
        }
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (crate::attachments::split::eager_module().dropzone_drop)(s, paths, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = crate::attachments::split::ready_module(s) {
        (m.dropzone_drop)(s, paths, tx);
    } else {
        drop_unloaded(s, paths, tx);
    }
}

pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (crate::attachments::split::eager_module().dropzone_poll)(s, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = crate::attachments::split::ready_module(s) {
        (m.dropzone_poll)(s, tx)
    } else {
        poll_unloaded(s, tx)
    }
}

pub fn overlay(s: &App, p: &Pal, size: (f32, f32)) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (crate::attachments::split::eager_module().dropzone_overlay)(s, p, size)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = crate::attachments::split::lazy::ready_tracked(s) {
        (m.dropzone_overlay)(s, p, size)
    } else {
        overlay_unloaded(s, size)
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn apply_drop_effect(effect: Option<Effect>, tx: &mut Tx) -> bool {
    match effect {
        Some(Effect::Fade) => tx.animated(),
        Some(Effect::FadeUntil(due)) => {
            tx.animated();
            tx.wake_at(due);
        }
        Some(Effect::Instant) => tx.instant(),
        None => return false,
    }
    true
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn hover_unloaded(s: &mut App, over: bool, tx: &mut Tx) {
    let cur = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop;
    if !over && cur == Dropzone::Idle {
        return;
    }
    let event = if over {
        Event::Enter
    } else {
        Event::Leave { now: tx.clock(), input: s.attachment_input() }
    };
    let _applied = apply_drop_effect(step(&mut s.composer_ext.attach.drop, event), tx);
    if over {
        crate::attachments::split::lazy::request_background_load(s, tx);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn drop_unloaded(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    let cur = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop;
    if paths.is_empty() && cur == Dropzone::Idle {
        return;
    }
    if cur != Dropzone::Idle {
        let _applied = apply_drop_effect(step(&mut s.composer_ext.attach.drop, Event::Dropped), tx);
    }
    if !paths.is_empty() {
        tx.follow_edge();
        for p in paths {
            s.attach_path(p);
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn poll_unloaded(s: &mut App, tx: &mut Tx) -> bool {
    let zone = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop;
    if !matches!(zone, Dropzone::Landed | Dropzone::Leaving { .. }) {
        return false;
    }
    let now = tx.clock();
    let event = match zone {
        Dropzone::Landed => Event::Settled { now, input: s.attachment_input() },
        _ => Event::Tick { now },
    };
    apply_drop_effect(step(&mut s.composer_ext.attach.drop, event), tx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn overlay_unloaded(s: &App, (w, h): (f32, f32)) -> El {
    let zone = s.composer_ext.attach.drop;
    if zone.present() && w > 0.0 && h > 0.0 {
        crate::attachments::split::lazy::maybe_schedule_background_load(s);
    }
    let curve = if AppEnv::reduced_motion(s) { rune::Anim::INSTANT } else { fade().into() };
    rune::el()
        .key("drop-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .inert()
        .opacity(if zone.shown() { 1.0 } else { 0.0 })
        .opacity_motion(curve)
}

impl App {
    /// What the selected model reads natively besides text.
    pub fn attachment_input(&self) -> AttachmentInput {
        let model = self.selection().model;
        let pickers = &self.composer_ext.pickers;
        if !self.live() {
            return pickers.attachment_input(&model);
        }
        let health = crate::servers::health::get(crate::servers::runtime::active(self));
        let version = opencode_servers::health::version(health.as_ref()).unwrap_or_default();
        pickers.attachment_input_for_server(&model, Some(version))
    }
}
