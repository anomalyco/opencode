//! Plain-function-pointer vtable returned across the `#[rune::split("composer_input")]` boundary.
//!
//! Coercing `&App` / `&mut App` to `&dyn AttachmentsHost`, `&dyn DropzoneHost`, `&dyn SlashHost`,
//! and `&dyn SuggestionsHost` only happens inside [`build_module`], keeping the
//! `opencode-feature-composer-input` runtime (attachments/uploads/handles, dropzone rendering,
//! slash command catalog/ranking/streaming decoder/popover, and suggestion/history machine/views)
//! and all four trait vtables out of `main.wasm` on split `wasm32` builds.

#![deny(unsafe_code)]

use std::path::{Path, PathBuf};

use opencode_feature_composer_input::{attachments, dropzone, slash, suggestions};
#[cfg(target_arch = "wasm32")]
use rune::FileHandle;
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
        attach_path: |s, path| attachments::attach_path(s, path),
        #[cfg(target_arch = "wasm32")]
        attach_handles: |s, handles| attachments::attach_handles(s, handles),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        handle_picked_file_handles: |s, result, tx| attachments::handle_picked_file_handles(s, result, tx),
        upload_clipboard: |s, name, mime, bytes| attachments::upload_clipboard(s, name, mime, bytes),
        stage_incompatible_audio: |s| attachments::stage_incompatible_audio(s),
        poll_uploads: |s, tx| attachments::poll_uploads(s, tx),
        cancel_upload: |s, id| attachments::cancel_upload(s, id),
        pick_attachment: attachments::pick_attachment::<App>,
        toast_card: attachments::toast::card::<App>,

        dropzone_hover: |s, over, tx| dropzone::hover(s, over, tx),
        dropzone_drop: |s, paths, tx| dropzone::drop(s, paths, tx),
        dropzone_poll: |s, tx| dropzone::poll(s, tx),
        dropzone_overlay: |s, p, size| dropzone::overlay(s, p, size),

        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        slash_set_waker: |s, w| s.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.set_waker(w),
        slash_list: |s| slash::slash_list(s),
        slash_items: |s| slash::slash_items(s),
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
