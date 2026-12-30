//! Plain-function-pointer vtable returned across the `#[rune::split("composer_input")]` boundary.
//!
//! On split `wasm32` builds, [`build_module`] only coerces `&App` / `&mut App` to
//! `&dyn SlashHost` and `&dyn SuggestionsHost`; the 14 attachment and dropzone entries delegate
//! through `super::attach_split` (`#[rune::split("composer_attachments")]`) so `composer_input`
//! and `main.wasm` never pull in `opencode-feature-composer-input::{attachments, dropzone}` runtime
//! code or `dyn AttachmentsHost` / `dyn DropzoneHost` vtables.

#![deny(unsafe_code)]

use std::path::{Path, PathBuf};

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_composer_input::{attachments, dropzone, slash, suggestions};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_composer_input::{slash, suggestions};
#[cfg(target_arch = "wasm32")]
use rune::{FileHandle, WebFile};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Waker;
use rune::{Cx, El, KeyEvent, Tx};
use session_view::palette::Pal;

use crate::App;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) type PickedHandlesResult = Result<Option<Vec<FileHandle>>, String>;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("composer_input")]`.
#[derive(Clone, Copy)]
pub(crate) struct ComposerInputModule {
    pub(crate) attach_path: fn(&mut App, &Path),
    #[cfg(target_arch = "wasm32")]
    pub(crate) attach_handles: fn(&mut App, Vec<FileHandle>),
    #[cfg(target_arch = "wasm32")]
    pub(crate) attach_web_files: fn(&mut App, Vec<WebFile>),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) handle_picked_file_handles: fn(&mut App, PickedHandlesResult, &mut Tx),
    pub(crate) upload_clipboard: fn(&mut App, String, &str, Vec<u8>),
    pub(crate) stage_incompatible_audio: fn(&mut App) -> bool,
    pub(crate) poll_uploads: fn(&mut App, &mut Tx) -> bool,
    pub(crate) cancel_upload: fn(&mut App, &str),
    pub(crate) pick_attachment: fn(&mut App, &mut Tx),
    pub(crate) toast_card: fn(&App, &Pal, bool) -> El,

    pub(crate) dropzone_hover: fn(&mut App, bool, &mut Tx),
    pub(crate) dropzone_drop: fn(&mut App, &[PathBuf], &mut Tx),
    pub(crate) dropzone_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) dropzone_overlay: fn(&App, &Pal, (f32, f32)) -> El,

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) slash_set_waker: fn(&mut App, Waker),
    pub(crate) slash_list: fn(&App) -> Vec<slash::Item>,
    pub(crate) slash_items: fn(&App) -> Vec<slash::Item>,
    pub(crate) slash_matches: fn(&App, &str) -> Vec<slash::Item>,
    pub(crate) slash_item_ids: fn(&App) -> Vec<String>,
    pub(crate) pick_command: fn(&mut App, &str, bool, &mut Tx),
    pub(crate) run_slash: fn(&mut App, &str, &mut Tx) -> bool,
    pub(crate) poll_commands: fn(&mut App, &mut Tx) -> bool,
    pub(crate) slash_command: fn(&App, &str) -> Option<(String, String)>,
    pub(crate) commands_view: fn(&App, &Pal, &Cx<App>) -> Option<El>,

    pub(crate) suggest: for<'a> fn(&mut App, suggestions::machine::Event<'a>, &mut Tx) -> bool,
    pub(crate) suggestion_ids: fn(&App) -> Vec<String>,
    pub(crate) refresh_suggestions: fn(&mut App, &mut Tx),
    pub(crate) suggest_input: fn(&mut App, &mut Tx),
    pub(crate) suggest_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) history_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) open_commands: fn(&mut App, &mut Tx),
    pub(crate) open_context: fn(&mut App, &mut Tx),
    pub(crate) suggest_mode: fn(&mut App),
    pub(crate) suggest_drop: fn(&mut App),
    pub(crate) suggest_edited: fn(&mut App),
    pub(crate) suggest_query: fn(&mut App, &mut Tx),
    pub(crate) suggest_pointed: fn(&mut App, &str, &mut Tx),
    pub(crate) suggest_pick: fn(&mut App, &str, &mut Tx),
    pub(crate) poll_suggestions: fn(&mut App, &mut Tx) -> bool,
    pub(crate) history_rows: fn(&App, &str) -> Vec<(String, String)>,
    pub(crate) history_view: fn(&App, &Pal, &Cx<App>) -> Option<El>,
    pub(super) directory_view: fn(&App, &Pal, &Cx<App>) -> Option<El>,
}

fn suggest_impl(s: &mut App, event: suggestions::machine::Event<'_>, tx: &mut Tx) -> bool {
    suggestions::suggest(s, event, tx)
}

pub(super) fn build_module() -> ComposerInputModule {
    ComposerInputModule {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        attach_path: |s, path| attachments::attach_path(s, path),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        attach_path: super::attach_split::attach_path,
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        attach_handles: |s, handles| attachments::attach_handles(s, handles),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        attach_handles: super::attach_split::attach_handles,
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        attach_web_files: |s, files| attachments::attach_web_files(s, files),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        attach_web_files: super::attach_split::attach_web_files,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        handle_picked_file_handles: super::attach_split::handle_picked_file_handles,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        upload_clipboard: |s, name, mime, bytes| attachments::upload_clipboard(s, name, mime, bytes),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        upload_clipboard: super::attach_split::upload_clipboard,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        stage_incompatible_audio: |s| attachments::stage_incompatible_audio(s),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        stage_incompatible_audio: super::attach_split::stage_incompatible_audio,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        poll_uploads: |s, tx| attachments::poll_uploads(s, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        poll_uploads: super::attach_split::poll_uploads,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        cancel_upload: |s, id| attachments::cancel_upload(s, id),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        cancel_upload: super::attach_split::cancel_upload,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        pick_attachment: attachments::pick_attachment::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        pick_attachment: super::attach_split::pick_attachment,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        toast_card: attachments::toast::card::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        toast_card: super::attach_split::toast_card,

        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        dropzone_hover: |s, over, tx| dropzone::hover(s, over, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dropzone_hover: super::attach_split::dropzone_hover,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        dropzone_drop: |s, paths, tx| dropzone::drop(s, paths, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dropzone_drop: super::attach_split::dropzone_drop,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        dropzone_poll: |s, tx| dropzone::poll(s, tx),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dropzone_poll: super::attach_split::dropzone_poll,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        dropzone_overlay: |s, p, size| dropzone::overlay(s, p, size),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dropzone_overlay: super::attach_split::dropzone_overlay,

        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        slash_set_waker: |s, w| s.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.set_waker(w),
        slash_list: |s| slash::slash_list(s),
        slash_items: |s| slash::slash_items(s),
        slash_matches: |s, query| slash::slash_matches(s, query),
        slash_item_ids: |s| slash::slash_item_ids(s),
        pick_command: |s, id, menu, tx| slash::pick_command(s, id, menu, tx),
        run_slash: |s, text, tx| slash::run_slash(s, text, tx),
        poll_commands: |s, tx| slash::poll_commands(s, tx),
        slash_command: |s, text| slash::slash_command(s, text),
        commands_view: slash::commands_view::<App>,

        suggest: suggest_impl,
        suggestion_ids: |s| suggestions::suggestion_ids(s),
        refresh_suggestions: |s, tx| suggestions::refresh_suggestions(s, tx),
        suggest_input: |s, tx| suggestions::suggest_input(s, tx),
        suggest_key: |s, ev, tx| suggestions::suggest_key(s, ev, tx),
        history_key: suggestions::history_key::<App>,
        open_commands: |s, tx| suggestions::open_commands(s, tx),
        open_context: |s, tx| suggestions::open_context(s, tx),
        suggest_mode: |s| suggestions::suggest_mode(s),
        suggest_drop: |s| suggestions::suggest_drop(s),
        suggest_edited: |s| suggestions::suggest_edited(s),
        suggest_query: |s, tx| suggestions::suggest_query(s, tx),
        suggest_pointed: |s, id, tx| suggestions::suggest_pointed(s, id, tx),
        suggest_pick: |s, id, tx| suggestions::suggest_pick(s, id, tx),
        poll_suggestions: |s, tx| suggestions::poll_suggestions(s, tx),
        history_rows: |s, query| suggestions::history_rows(s, query),
        history_view: suggestions::history::view::<App>,
        directory_view: suggestions::directory::view::<App>,
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn suggest_unloaded_impl(s: &mut App, event: suggestions::machine::Event<'_>, tx: &mut Tx) -> bool {
    super::actions::suggest_unloaded(s, event, tx)
}

/// Delegating vtable returned when `composer_attachments` is ready while `composer_input` is still
/// unloaded, so attachment/dropzone views and active-upload cancellation work without downloading
/// `composer_input` and slash/suggestion entrypoints keep their unloaded lazy behavior.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn attach_only_module() -> ComposerInputModule {
    ComposerInputModule {
        attach_path: super::attach_split::attach_path,
        attach_handles: super::attach_split::attach_handles,
        attach_web_files: super::attach_split::attach_web_files,
        handle_picked_file_handles: super::attach_split::handle_picked_file_handles,
        upload_clipboard: super::attach_split::upload_clipboard,
        stage_incompatible_audio: super::attach_split::stage_incompatible_audio,
        poll_uploads: super::attach_split::poll_uploads,
        cancel_upload: super::attach_split::cancel_upload,
        pick_attachment: super::attach_split::pick_attachment,
        toast_card: super::attach_split::toast_card,

        dropzone_hover: super::attach_split::dropzone_hover,
        dropzone_drop: super::attach_split::dropzone_drop,
        dropzone_poll: super::attach_split::dropzone_poll,
        dropzone_overlay: super::attach_split::dropzone_overlay,

        slash_set_waker: |_, _| {},
        slash_list: |_| Vec::new(),
        slash_items: |_| Vec::new(),
        slash_matches: |_, _| Vec::new(),
        slash_item_ids: |_| Vec::new(),
        pick_command: |_, _, _, _| {},
        run_slash: |_, _, _| false,
        poll_commands: |_, _| false,
        slash_command: |_, _| None,
        commands_view: |_, _, _| None,

        suggest: suggest_unloaded_impl,
        suggestion_ids: |_| Vec::new(),
        refresh_suggestions: super::actions::refresh_suggestions,
        suggest_input: super::actions::suggest_input,
        suggest_key: super::actions::suggest_key,
        history_key: super::actions::history_key,
        open_commands: super::actions::open_commands,
        open_context: super::actions::open_context,
        suggest_mode: |_| {},
        suggest_drop: super::actions::suggest_drop_unloaded,
        suggest_edited: super::actions::suggest_edited_unloaded,
        suggest_query: |_, _| {},
        suggest_pointed: |_, _, _| {},
        suggest_pick: |_, _, _| {},
        poll_suggestions: |_, _| false,
        history_rows: |_, _| Vec::new(),
        history_view: |_, _, _| None,
        directory_view: |_, _, _| None,
    }
}
