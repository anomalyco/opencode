//! Lazy WebAssembly code-splitting boundary (`#[rune::split("session_menu")]`) for
//! `opencode-feature-session-menu` and the interactive/optimistic delete-tabs pipeline.
//!
//! Lightweight state slots (`MENUS`, `DELETED_TABS`), `unread` / `preferences` hydration (calling
//! host-free `unread::*_with` / `preferences::*_with` helpers directly), synchronous `archive` /
//! `unarchive` write replies,
//! remote-delete tab pruning (`prune_deleted_session_tabs`), and synchronous menu-line helpers
//! stay in `app_bg.wasm`. Context menu opening, inline/dialog rename, delete confirmation, AI title
//! generation, export, key handling, `<App as SessionMenuHost>` dispatch, and the optimistic
//! delete-tabs stash/restore/bulk-delete pipeline sit behind `#[rune::split("session_menu")]`. On
//! native desktop and unsplit web builds, [`eager_module`] returns the `Copy` vtable synchronously
//! in zero frames via `OnceLock`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

pub(super) mod facades;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod modal;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod unloaded;

use std::borrow::Cow;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_feature_session_menu::{Line, Target, copy, generate_title, rename_dialog, view};
use opencode_kernel::Slot;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::popup;
use rune::split::{SplitSlot, slot};
use rune::{Cx, El, KeyEvent, PopupAnchor, TextStyle, Tx, Waker};
use serde_json::Value;

use super::MENUS;
use super::delete_tabs::{self, DeletedEntry, DeletedTab};
use crate::App;
use crate::palette::Pal;
use crate::surfaces::split::LoadPhase;
use crate::tabs::Tab;

/// Per-window split slot and deferred open state (`0` new `App` fields).
pub(super) static SESSION_MENU_SPLIT: Slot<SessionMenuSplit> = Slot::new_untracked_mut();

/// Export format carried across deferred split dispatch without pulling the export module into
/// the unloaded main chunk.
#[derive(Clone, Copy)]
pub(super) enum ExportFormat {
    Json,
    Markdown,
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("session_menu")]`.
#[derive(Clone, Copy)]
pub(super) struct SessionMenuModule {
    open: fn(&mut App, Target, PopupAnchor, &mut Tx),
    open_dialog: fn(&mut App, Target, PopupAnchor, &mut Tx),
    open_home: fn(&mut App, Target, PopupAnchor, &mut Tx),
    open_lines: fn(&mut App, &Target) -> Vec<Line>,
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    lines: fn(&App, &Target) -> Vec<Line>,
    read_toggle_line: fn(&App, &Target) -> Option<Line>,
    plugin_items: fn(&App, &str) -> Vec<popup::Item>,
    plugin_lines: fn(&App, &str) -> Vec<Line>,
    copy_submenu: fn(&App, &ServerKey, &str) -> Option<Line>,
    run: fn(&mut App, &Target, &str, &mut Tx),
    key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    session_write_replied: fn(&mut App, &Value, Option<WireError>, &mut Tx),
    begin_rename: fn(&mut App, &Target),
    finish_rename: fn(&mut App, bool),
    open_rename_dialog: fn(&mut App, &Target),
    close_rename_dialog: fn(&mut App, &mut Tx),
    ask_delete_on: fn(&mut App, &ServerKey, &str),
    cancel_delete: fn(&mut App, &mut Tx),
    export_session: fn(&mut App, &ServerKey, &str, ExportFormat),
    regenerate_title: fn(&mut App, &ServerKey, &str),
    set_title: fn(&mut App, &str, &str),
    poll_rename: fn(&mut App, f64, &mut Tx) -> bool,
    poll_delete: fn(&mut App, f64, &mut Tx) -> bool,
    view_field: fn(&App, &Pal, &Target, TextStyle) -> Option<El>,
    view_confirm: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    view_rename_dialog: fn(&App, &Pal, &Cx<App>) -> Vec<El>,
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    view_preview: fn(&App, &Pal, &str, &[Line], Option<&str>) -> El,
    send_delete: fn(&mut App, ServerKey, String, Vec<SessionInfo>, Vec<DeletedTab>, &mut Tx),
    send_deletes_bulk: fn(&mut App, Vec<DeletedEntry>, &mut Tx),
    undelete: fn(&mut App, &ServerKey, &str, Vec<SessionInfo>, Vec<DeletedTab>, &mut Tx),
    delete_sessions_bulk: fn(&mut App, Vec<(ServerKey, String)>, &mut Tx),
    tabs_with_pending_deletes: for<'a> fn(&'a App) -> Cow<'a, [Tab]>,
    prune_sent_deletes: fn(&mut App, &ServerKey, &[String]) -> bool,
}

/// Per-window loader slot and lazy coordination state stored in [`SESSION_MENU_SPLIT`].
pub(super) struct SessionMenuSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<SessionMenuModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for SessionMenuSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_session_menu_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            lazy: lazy::State::default(),
            phase: LoadPhase::Idle,
        }
    }
}

mod loader {
    use super::{SessionMenuModule, build_module};

    #[rune::split("session_menu")]
    pub(super) async fn load_session_menu_module() -> SessionMenuModule {
        build_module()
    }
}

fn tabs_with_pending_deletes_impl(s: &App) -> Cow<'_, [Tab]> {
    delete_tabs::tabs_with_pending_deletes_impl(s)
}

fn build_module() -> SessionMenuModule {
    #[cfg(target_arch = "wasm32")]
    opencode_kit::client::install_session_menu_write_hook();
    SessionMenuModule {
        open: |s, t, at, tx| opencode_feature_session_menu::open(s, t, at, tx),
        open_dialog: |s, t, at, tx| opencode_feature_session_menu::open_dialog(s, t, at, tx),
        open_home: |s, t, at, tx| opencode_feature_session_menu::open_home(s, t, at, tx),
        open_lines: |s, t| opencode_feature_session_menu::open_lines(s, t),
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        lines: |s, t| opencode_feature_session_menu::lines(s, t),
        read_toggle_line: |s, t| opencode_feature_session_menu::read_toggle_line(s, t),
        plugin_items: |s, id| opencode_feature_session_menu::plugin_items(s, id),
        plugin_lines: |s, id| opencode_feature_session_menu::plugin_lines(s, id),
        copy_submenu: |s, server, id| copy::submenu(s, server, id),
        run: |s, t, id, tx| opencode_feature_session_menu::run(s, t, id, tx),
        key: |s, ev, tx| opencode_feature_session_menu::key(s, ev, tx),
        session_write_replied: |s, data, error, tx| opencode_feature_session_menu::session_write_replied(s, data, error, tx),
        begin_rename: |s, t| opencode_feature_session_menu::begin_rename(s, t),
        finish_rename: |s, save| opencode_feature_session_menu::finish_rename(s, save),
        open_rename_dialog: |s, t| opencode_feature_session_menu::open_rename_dialog(s, t),
        close_rename_dialog: |s, tx| opencode_feature_session_menu::close_rename_dialog(s, tx),
        ask_delete_on: |s, server, id| opencode_feature_session_menu::ask_delete_on(s, server, id),
        cancel_delete: |s, tx| opencode_feature_session_menu::cancel_delete(s, tx),
        export_session: |s, server, id, format| {
            opencode_feature_session_menu::export::export_session_as(
                s,
                server,
                id,
                match format {
                    ExportFormat::Json => opencode_feature_session_menu::export::ExportFormat::Json,
                    ExportFormat::Markdown => opencode_feature_session_menu::export::ExportFormat::Markdown,
                },
            )
        },
        regenerate_title: |s, server, id| generate_title::regenerate(s, server, id),
        set_title: |s, id, words| generate_title::set_title(s, id, words),
        poll_rename: |s, now, tx| opencode_feature_session_menu::poll_rename(s, now, tx),
        poll_delete: |s, now, tx| opencode_feature_session_menu::poll_delete(s, now, tx),
        view_field: view::field::<App>,
        view_confirm: view::confirm::<App>,
        view_rename_dialog: rename_dialog::view::<App>,
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        view_preview: |s, p, key, lines, hot| view::preview(s, p, key, lines, hot),
        send_delete: App::send_delete_impl,
        send_deletes_bulk: App::send_deletes_bulk_impl,
        undelete: App::undelete_impl,
        delete_sessions_bulk: App::delete_sessions_bulk_impl,
        tabs_with_pending_deletes: tabs_with_pending_deletes_impl,
        prune_sent_deletes: |s, server, gone| {
            if s.kernel.slots.try_untracked(&MENUS).is_some_and(|m| m.has_sent_delete(server, gone)) {
                s.kernel.slots.get_mut(&MENUS).prune_sent_deletes(server, gone);
                return true;
            }
            false
        },
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> SessionMenuModule {
    static MOD: OnceLock<SessionMenuModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn ready_module(s: &App) -> Option<SessionMenuModule> {
    let st = s.kernel.slots.try_untracked(&SESSION_MENU_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed `App::deliverer` wake so
/// chunk completion and retry/timeout deadlines run even while `session_menu.poll_rename` is gated
/// by `SKIP_QUIET`).
pub(super) fn setup_waker(s: &mut App, w: Waker) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        rune::split::set_stale_build_waker(w);
        lazy::setup_waker(s);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        #[cfg(target_arch = "wasm32")]
        opencode_kit::client::install_session_menu_write_hook();
        rune::split::set_stale_build_waker(w.clone());
        let st = s.kernel.slots.get_or_default_mut_untracked(&SESSION_MENU_SPLIT);
        st.slot.set_waker(w);
        st.phase = LoadPhase::Initialized;
    }
}

pub(super) fn open(s: &mut App, t: Target, at: PopupAnchor, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().open)(s, t, at, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.open)(s, t, at, tx); }
    else { lazy::request_menu(s, t, at, pending::MenuMode::Standard, tx); }
}

pub(super) fn open_dialog(s: &mut App, t: Target, at: PopupAnchor, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().open_dialog)(s, t, at, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.open_dialog)(s, t, at, tx); }
    else { lazy::request_menu(s, t, at, pending::MenuMode::Dialog, tx); }
}

pub(super) fn open_home(s: &mut App, t: Target, at: PopupAnchor, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().open_home)(s, t, at, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.open_home)(s, t, at, tx); }
    else { lazy::request_menu(s, t, at, pending::MenuMode::Home, tx); }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(super) fn lines(s: &App, t: &Target) -> Vec<Line> {
    (eager_module().lines)(s, t)
}

pub(super) fn open_lines(s: &mut App, t: &Target) -> Vec<Line> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().open_lines)(s, t) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.open_lines)(s, t) } else { unloaded::open_lines(s, t) }
}

pub(super) fn read_toggle_line(s: &App, t: &Target) -> Option<Line> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().read_toggle_line)(s, t) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.read_toggle_line)(s, t) } else { unloaded::read_toggle_line(s, t) }
}

pub(super) fn plugin_items(s: &App, session_id: &str) -> Vec<popup::Item> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().plugin_items)(s, session_id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.plugin_items)(s, session_id) } else { unloaded::plugin_items(s, session_id) }
}

pub(super) fn plugin_lines(s: &App, session_id: &str) -> Vec<Line> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().plugin_lines)(s, session_id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.plugin_lines)(s, session_id) } else { unloaded::plugin_lines(s, session_id) }
}

pub(super) fn copy_submenu(s: &App, server: &ServerKey, id: &str) -> Option<Line> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().copy_submenu)(s, server, id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.copy_submenu)(s, server, id) } else { unloaded::copy_submenu(s, server, id) }
}

pub(super) fn run(s: &mut App, t: &Target, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().run)(s, t, id, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.run)(s, t, id, tx);
    } else if !unloaded::try_run_immediate(s, t, id, tx) {
        match id {
            "delete" => lazy::request_delete_modal(s, &t.server, &t.id, Some(tx)),
            "rename" => lazy::request_begin_rename(s, t.clone(), Some(tx)),
            "regenerate-title" => lazy::request_regenerate_title(s, &t.server, &t.id, Some(tx)),
            "export:json" => lazy::request_export(s, &t.server, &t.id, ExportFormat::Json, Some(tx)),
            "export:markdown" => lazy::request_export(s, &t.server, &t.id, ExportFormat::Markdown, Some(tx)),
            _ => lazy::request_run(s, t.clone(), id, tx),
        }
    }
}

pub(super) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().key)(s, ev, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        let handled = (m.key)(s, ev, tx);
        if handled { lazy::schedule_if_eligible(s); }
        handled
    } else {
        lazy::overlay_key(s, ev, tx)
    }
}

pub(super) fn session_write_replied(s: &mut App, data: &Value, error: Option<WireError>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().session_write_replied)(s, data, error, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.session_write_replied)(s, data, error, tx); }
    else { unloaded::session_write_replied(s, data, error, tx); }
}

pub(super) fn begin_rename(s: &mut App, t: &Target, tx: Option<&mut Tx>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _unused = tx; (eager_module().begin_rename)(s, t); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.begin_rename)(s, t); }
    else if !s.kernel.slots.untracked(&MENUS).generating(&t.server, &t.id) {
        lazy::request_begin_rename(s, t.clone(), tx);
    }
}

pub(super) fn finish_rename(s: &mut App, save: bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().finish_rename)(s, save); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.finish_rename)(s, save); }
    else { let _unused = save; lazy::cancel_pending_begin_rename(s); }
}

pub(super) fn open_rename_dialog(s: &mut App, t: &Target, tx: Option<&mut Tx>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _unused = tx; (eager_module().open_rename_dialog)(s, t); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.open_rename_dialog)(s, t); }
    else if !s.kernel.slots.untracked(&MENUS).generating(&t.server, &t.id) {
        lazy::request_rename_dialog(s, t.clone(), tx);
    }
}

pub(super) fn close_rename_dialog(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().close_rename_dialog)(s, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.close_rename_dialog)(s, tx); lazy::schedule_if_eligible(s); }
    else { lazy::dismiss_modal(s, pending::ModalKind::Rename, tx); }
}

pub(super) fn ask_delete_on(s: &mut App, server: &ServerKey, id: &str, tx: Option<&mut Tx>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _unused = tx; (eager_module().ask_delete_on)(s, server, id); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.ask_delete_on)(s, server, id); }
    else { lazy::request_delete_modal(s, server, id, tx); }
}

pub(super) fn cancel_delete(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().cancel_delete)(s, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.cancel_delete)(s, tx); lazy::schedule_if_eligible(s); }
    else { lazy::dismiss_modal(s, pending::ModalKind::Delete, tx); }
}

pub(super) fn export_session_on(s: &mut App, server: &ServerKey, id: &str, tx: Option<&mut Tx>) {
    export_session_as(s, server, id, ExportFormat::Json, tx);
}

pub(super) fn export_session_as(
    s: &mut App,
    server: &ServerKey,
    id: &str,
    format: ExportFormat,
    tx: Option<&mut Tx>,
) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _unused = tx; (eager_module().export_session)(s, server, id, format); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.export_session)(s, server, id, format); }
    else { lazy::request_export(s, server, id, format, tx); }
}

pub(super) fn regenerate_title(s: &mut App, server: &ServerKey, id: &str) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().regenerate_title)(s, server, id); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.regenerate_title)(s, server, id); }
    else { lazy::request_regenerate_title(s, server, id, None); }
}

pub(super) fn set_title(s: &mut App, id: &str, words: &str, tx: Option<&mut Tx>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _unused = tx; (eager_module().set_title)(s, id, words); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.set_title)(s, id, words); }
    else { lazy::request_set_title(s, id, words, tx); }
}

/// Polls the lazy `session_menu` loader slot before checking rename/title deadlines, reusing the
/// existing `"session_menu.poll_rename"` schedule entry (`SKIP_QUIET`) so `FAST_EXIT_KNOWN_UNFLAGGED`
/// remains untouched.
pub(super) fn poll_rename(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().poll_rename)(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let mut changed = lazy::poll(s, tx);
        if let Some(m) = ready_module(s) { changed |= (m.poll_rename)(s, now, tx); }
        changed
    }
}

pub(super) fn poll_delete(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().poll_delete)(s, now, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { ready_module(s).is_some_and(|m| (m.poll_delete)(s, now, tx)) }
}

pub(super) fn view_field(s: &App, p: &Pal, target: &Target, style: TextStyle) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().view_field)(s, p, target, style) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if !s.kernel.slots.get(&MENUS).renames(target) { return None; }
        ready_module(s).and_then(|m| (m.view_field)(s, p, target, style))
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(super) fn view_preview(s: &App, p: &Pal, key: &str, lines: &[Line], hot: Option<&str>) -> El {
    (eager_module().view_preview)(s, p, key, lines, hot)
}

pub(super) fn delete_is_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&MENUS).asked().is_some() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { lazy::modal_is_open(s, pending::ModalKind::Delete) }
}

pub(super) fn rename_is_open(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { s.kernel.slots.get(&MENUS).rename_dialog_open() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { lazy::modal_is_open(s, pending::ModalKind::Rename) }
}

pub(super) fn render_delete(s: &App, cx: &Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let p = &crate::palette::pal(s.dark(cx));
        (eager_module().view_confirm)(s, p, cx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = lazy::ready_tracked(s) {
        let p = &crate::palette::pal(s.dark(cx));
        (m.view_confirm)(s, p, cx)
    } else {
        modal::render_pending_modal(s, cx, pending::ModalKind::Delete)
    }
}

pub(super) fn render_rename(s: &App, cx: &Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        let p = &crate::palette::pal(s.dark(cx));
        (eager_module().view_rename_dialog)(s, p, cx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = lazy::ready_tracked(s) {
        let p = &crate::palette::pal(s.dark(cx));
        (m.view_rename_dialog)(s, p, cx)
    } else {
        modal::render_pending_modal(s, cx, pending::ModalKind::Rename)
    }
}

pub(super) fn send_delete(s: &mut App, server: ServerKey, session: String, hidden: Vec<SessionInfo>, tabs: Vec<DeletedTab>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().send_delete)(s, server, session, hidden, tabs, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.send_delete)(s, server, session, hidden, tabs, tx); }
}

pub(super) fn send_deletes_bulk(s: &mut App, all: Vec<DeletedEntry>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().send_deletes_bulk)(s, all, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.send_deletes_bulk)(s, all, tx); }
}

pub(super) fn undelete(s: &mut App, server: &ServerKey, session: &str, hidden: Vec<SessionInfo>, tabs: Vec<DeletedTab>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().undelete)(s, server, session, hidden, tabs, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { (m.undelete)(s, server, session, hidden, tabs, tx); }
}

pub(super) fn delete_sessions_bulk(s: &mut App, targets: Vec<(ServerKey, String)>, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().delete_sessions_bulk)(s, targets, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) { lazy::drain_pending_bulk_into(s, m, targets, tx); }
    else { lazy::request_bulk_delete(s, targets, tx); }
}

pub(super) fn tabs_with_pending_deletes(s: &App) -> Cow<'_, [Tab]> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().tabs_with_pending_deletes)(s) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.tabs_with_pending_deletes)(s)
    } else {
        Cow::Borrowed(rune::Tracked::untracked(&s.tabs).as_slice())
    }
}

pub(super) fn prune_sent_deletes(s: &mut App, server: &ServerKey, gone: &[String]) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (eager_module().prune_sent_deletes)(s, server, gone) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { ready_module(s).is_some_and(|m| (m.prune_sent_deletes)(s, server, gone)) }
}
