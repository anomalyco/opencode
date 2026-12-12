//! Desktop host adapter for `opencode-feature-composer-input::dropzone`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::dropzone::*;

use std::path::{Path, PathBuf};

use rune::{El, Tx};
use session_view::composer::ComposerHost as _;
use session_view::palette::Pal;
use session_view::pickers::PickerHost as _;

use crate::App;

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
        && !crate::free_limit::replaces_composer(s)
        && !crate::location_missing::replaces_composer(s)
        && !crate::plugin_host::services::ui::any_dialog_open(s)
        && !s.composer_shell_mode()
}

pub fn hover(s: &mut App, over: bool, tx: &mut Tx) {
    if !accepts_attachments(s) {
        opencode_feature_composer_input::dropzone::hover(s, false, tx);
        return;
    }
    opencode_feature_composer_input::dropzone::hover(s, over, tx);
}

fn take_dragged_tree_file(s: &App, path: &Path) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.get(&crate::open_in::OPEN_IN).take_dragged_rel(path)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, path);
        None
    }
}

pub fn drop(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    // A workspace file dragged from the Files/Review tree drops as an inline `@<path>` mention pill
    // and focuses the composer (`packages/app/src/composer/attachments/attachments.ts:217-223`).
    // Check this before external `.runecap` routing so an internal tree drag keeps its mention route.
    if paths.len() == 1
        && let Some(rel) = take_dragged_tree_file(s, &paths[0])
    {
        if !accepts_attachments(s) {
            opencode_feature_composer_input::dropzone::hover(s, false, tx);
            return;
        }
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
        return;
    }
    // Route a single external `.runecap` (case-insensitive) to the offline time-travel viewer drawer
    // before the no-composer exit, clearing drag hover on consumption without attaching to chat.
    #[cfg(not(target_arch = "wasm32"))]
    if crate::diag_viewer::try_open_dropped_paths(s, paths, tx) {
        opencode_feature_composer_input::dropzone::hover(s, false, tx);
        return;
    }
    if !accepts_attachments(s) {
        opencode_feature_composer_input::dropzone::hover(s, false, tx);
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
        let version = opencode_servers::health::version(health.as_ref()).unwrap_or_default();
        pickers.attachment_input_for_server(&model, Some(version))
    }
}
