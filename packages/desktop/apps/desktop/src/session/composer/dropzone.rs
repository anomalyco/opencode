//! Desktop host adapter for `opencode-feature-composer-input::dropzone`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::dropzone::*;

use std::path::{Path, PathBuf};

use opencode_pickers::PickerHost as _;
use rune::{El, Tx};
use session_view::composer::ComposerHost as _;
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
    accepts_attachments(s)
        && s.composer_mounted()
        && !s.dock_shown()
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
    opencode_feature_composer_input::dropzone::drop(s, &[], tx);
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
    opencode_feature_composer_input::dropzone::hover(s, over, tx);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn page(el: El) -> El {
    el.on_drop_files(mention)
        .accepts_drag(|s: &App, paths| tree_drag(s, paths) && accepts_drop(s))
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
    opencode_feature_composer_input::dropzone::drop(s, paths, tx);
}

pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    opencode_feature_composer_input::dropzone::poll(s, tx)
}

pub fn overlay(s: &App, p: &Pal, size: (f32, f32)) -> El {
    opencode_feature_composer_input::dropzone::overlay(s, p, size)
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
        // No health answer yet is unknown, not an old server: pass `None` so declared
        // audio on a forwarding route still inlines instead of degrading to a path.
        let version = opencode_servers::health::version(health.as_ref());
        pickers.attachment_input_for_server(&model, version)
    }
}
