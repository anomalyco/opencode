//! Desktop host adapter for `opencode-feature-session-menu` (`features/session-menu`).
//!
//! `MENUS` and `DELETED_TABS` stay registered eagerly in `StateSlots` so unmodified callers keep
//! reading and invalidating them directly. Context menus, inline/dialog rename, delete
//! confirmation, AI title generation, export, `<App as SessionMenuHost>` vtable construction, and
//! the optimistic delete-tabs stash/restore/bulk-delete pipeline sit behind
//! `#[rune::split("session_menu")]` in [`split`].

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod delete_tabs;
mod split;

pub(crate) use delete_tabs::{DeletedEntry, DeletedTab, tabs_with_pending_deletes};
use delete_tabs::DELETED_TABS;
pub use opencode_feature_session_menu::{
    Line, Menus, RENAME_OVERLAY_ID, SessionMenuHost, Spot, Target, menu,
};
use opencode_feature_session_menu::{
    DELETE_OVERLAY_ID, HostAction, HostDeliverer, MenuPick, Offered, SaveFileDone, SessionMarks,
    TabSummary,
};
use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::Write;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::popup::{self, Menu, PopupAnchor};
use rune::{El, FileDialogOptions, PointerPress, Tx};
use serde_json::Value;
use session_view::palette::Pal;

use crate::App;
use crate::keymap::Bind;

pub use split::facades::{copy, export, generate_title, preferences, rename_dialog, unread, view};

/// Ensures manual unread marks and per-session preferences are hydrated from the boot packet or
/// full storage without constructing `<App as SessionMenuHost>`.
pub fn hydrate(s: &mut App) -> bool {
    unread::poll(s) | preferences::poll(s)
}

/// Opens `t`'s menu at `at`, marking its row until it closes.
pub fn open(s: &mut App, t: Target, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    split::open(s, t, at.into(), tx);
}

/// [`open`], its Rename opening the Rename dialog where Desktop's does.
pub fn open_dialog(s: &mut App, t: Target, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    split::open_dialog(s, t, at.into(), tx);
}

/// A right-click on `e` opens `t`'s menu (specialized to [`App`]).
pub fn on(e: El, t: Target) -> El {
    e.on_secondary_press(move |s: &mut App, press: PointerPress, tx: &mut Tx| {
        split::open(s, t.clone(), press.into(), tx);
    })
}

/// [`on`] for a Home row: Open and Open in background lead its menu.
pub fn on_home(e: El, t: Target) -> El {
    e.on_secondary_press(move |s: &mut App, press: PointerPress, tx: &mut Tx| {
        split::open_home(s, t.clone(), press.into(), tx);
    })
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub fn lines(s: &App, t: &Target) -> Vec<Line> {
    split::lines(s, t)
}

pub fn open_lines(s: &mut App, t: &Target) -> Vec<Line> {
    split::open_lines(s, t)
}

pub fn read_toggle_line(s: &App, t: &Target) -> Option<Line> {
    split::read_toggle_line(s, t)
}

pub fn plugin_items(s: &App, session_id: &str) -> Vec<popup::Item> {
    split::plugin_items(s, session_id)
}

pub fn plugin_lines(s: &App, session_id: &str) -> Vec<Line> {
    split::plugin_lines(s, session_id)
}

pub fn run(s: &mut App, t: &Target, id: &str, tx: &mut Tx) {
    split::run(s, t, id, tx);
}

pub(crate) static MENUS: Slot<Menus> = Slot::new();

pub(super) fn session_lookup<'a>(s: &'a App, id: &str) -> Option<&'a SessionInfo> {
    App::session(s, id)
        .or_else(|| s.inbox_archived().iter().find(|a| a.id == id))
        .or_else(|| s.kernel.slots.get(&crate::home_search::HOME_SEARCH).project_sessions.session(id))
}

pub(super) fn strip_tabs(s: &App) -> Vec<TabSummary> {
    if s.narrow() {
        return s.tab_summaries();
    }
    s.tabs
        .iter()
        .filter(|t| !crate::tabs::pins::holds(s, t))
        .map(crate::tabs::Tab::summary)
        .collect()
}

pub(super) fn session_copy_info(s: &App, server: &ServerKey, id: &str) -> Option<(String, String)> {
    if *server == *crate::servers::runtime::active(s) {
        return session_lookup(s, id).map(|i| (i.title.to_string(), i.project.as_str().to_owned()));
    }
    if !s.checkout.known(server, id) {
        return None;
    }
    let title = s
        .tabs
        .iter()
        .find(|t| !t.is_draft() && t.server == *server && t.id == id)
        .map(|t| t.title.clone())
        .unwrap_or_default();
    let project = s.checkout.project(server, id).map(|p| p.id.clone()).unwrap_or_default();
    Some((title, project))
}

pub(super) fn pin_menu_extra(s: &App, server: &ServerKey, id: &str) -> Vec<Line> {
    crate::tabs::pins::menu_lines(s, server, id)
}

pub(super) fn tab_menu_extra(s: &App, uid: &str) -> Vec<Line> {
    // Experimental › Snooze tabs adds its submenu after the others.
    let snooze = crate::tabs::snooze::menu_lines(s, uid);
    let mut out = crate::view::sidebar::sections::tab_menu_lines(s, uid);
    if let Some(t) = s.tab(uid)
        && !t.is_draft()
    {
        let mut lead = crate::tabs::pins::menu_lines(s, &t.server, &t.id);
        lead.extend(out);
        out = lead;
    }
    out.extend(snooze);
    out
}

impl SessionMenuHost for App {
    crate::kernel::impl_app_slot_methods!(MENUS => get: menus, mut: menus_mut -> Menus);
    crate::kernel::delegate_app_host_methods!(
        sessions, sessions_mut_opt,
        stage_active, active_server, live_server_ref, write_server,
        format_wire_error_said, toast_fail, toast_say, toast_succeed,
        storage_read_write_json,
    );
    crate::kernel::forward_app_methods! {
        fn save_tabs(&mut self);
    }

    fn session(&self, id: &str) -> Option<&SessionInfo> {
        session_lookup(self, id)
    }

    fn root_of<'a>(&'a self, id: &'a str) -> &'a str {
        App::root_of(self, id)
    }

    fn browser_audio(&self, server: &ServerKey, id: &str) -> Option<bool> {
        self.session_browser_audio(server, id)
    }

    fn set_browser_muted(&mut self, server: &ServerKey, id: &str, muted: bool) {
        self.set_session_browser_muted(server, id, muted);
    }

    fn session_marks(&self, root_id: &str) -> SessionMarks {
        let m = self.marks(root_id);
        SessionMarks { attention: m.attention, busy: m.busy, unread: m.unread }
    }

    fn tabs(&self) -> Vec<TabSummary> {
        self.tab_summaries()
    }

    /// Tabs' strip leaves out the tabs its pinned area holds (`tab-strip.tsx:715-719`). A narrow
    /// window's drawer shows every tab (`titlebar.tsx:840-855`).
    fn strip_tabs(&self) -> Vec<TabSummary> {
        strip_tabs(self)
    }

    fn layout_has_sidebar(&self) -> bool {
        self.tab_layout().has_sidebar()
    }

    fn side_focused(&self) -> bool {
        self.kernel.slots.get(&crate::panels::SIDE).focus.is_focused()
    }

    fn storage_boot_readable(&self) -> bool {
        crate::storage::is_ready() || crate::storage::boot_packet().is_some()
    }

    fn checkout_known(&self, server: &ServerKey, id: &str) -> bool {
        self.checkout.known(server, id)
    }

    fn checkout_read_menu(&self, server: &ServerKey, id: &str) -> Option<bool> {
        self.checkout.read_menu(server, id)
    }

    fn session_copy_info(&self, server: &ServerKey, id: &str) -> Option<(String, String)> {
        session_copy_info(self, server, id)
    }

    fn with_server(&mut self, server: &ServerKey, f: &mut dyn FnMut(&mut dyn SessionMenuHost)) -> bool {
        crate::servers::runtime::with_server(self, server, |s| f(s)).is_some()
    }

    fn write_server_quiet(&mut self, write: Write) -> Offered {
        use crate::session::inbox::send::Unsent;
        match App::write_quiet(self, write) {
            Ok(true) => Offered::Sent,
            Ok(false) | Err(Unsent::NoWriter) => Offered::NoWriter,
            Err(Unsent::ReadOnly) => Offered::ReadOnly,
        }
    }

    fn mark_viewed(&mut self, root: &str) {
        crate::session_viewed::mark(self, root);
    }

    fn open_popup(&mut self, menu: Menu, anchor: PopupAnchor, tx: &mut Tx, on_pick: MenuPick) {
        crate::popup::open(self, menu, anchor, tx, move |s: &mut App, picked, tx| on_pick(s, picked, tx));
    }

    fn popup_surface(&self, p: &Pal, menu: &Menu, active: Option<usize>) -> El {
        crate::popup::surface(p, menu, active)
    }

    fn toast_wire_error(&mut self, error: WireError) {
        crate::status_toast::from_wire(self, error);
    }

    fn toast_wire_error_titled(&mut self, title: &str, error: WireError) {
        crate::status_toast::failed_wire(self, title, &error);
    }

    fn offer_delete_undo(&mut self, title: &str, server: ServerKey, session: String, hidden: Vec<SessionInfo>) {
        let tabs = std::mem::take(&mut self.kernel.slots.get_mut(&DELETED_TABS).staged);
        crate::undo::offer(self, title, crate::undo::Undoable::Deleted { server, session, hidden, tabs });
    }

    fn storage_ready(&self) -> bool {
        crate::storage::is_ready()
    }

    fn touch_peers(&mut self) {
        crate::windows::peer::touch(self);
    }

    fn is_narrow(&self) -> bool {
        self.narrow()
    }

    fn on_rename_focus_taken(&mut self) {
        self.composer.focused = false;
        self.search.focused = false;
    }

    fn refresh_session(&mut self, id: &str) {
        self.fetch_info(id);
    }

    fn session_row_menu_items(&self, session_id: &str) -> Vec<(String, String, bool, Option<rune::IconSource>)> {
        crate::plugin_host::commands::session_row_menu_items(self, session_id)
    }

    fn run_session_row_menu_item(&mut self, item_key: &str, session_id: &str, tx: &mut Tx) -> bool {
        crate::plugin_host::run_menu_item(self, item_key, session_id, tx);
        true
    }

    fn open_session(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) {
        crate::servers::runtime::with_server(self, server, |s| {
            s.clear_home_search(false, tx);
            s.open(id, tx);
        });
    }

    fn open_session_in_background(&mut self, server: &ServerKey, id: &str) {
        crate::servers::runtime::with_server(self, server, |s| s.open_in_background(id));
    }

    fn pin_menu_extra(&self, server: &ServerKey, id: &str) -> Vec<Line> {
        pin_menu_extra(self, server, id)
    }

    fn run_pin_menu_extra(&mut self, server: &ServerKey, id: &str, menu_id: &str, tx: &mut Tx) -> bool {
        crate::tabs::pins::run_menu(self, server, id, menu_id, tx)
    }

    fn tab_menu_extra(&self, uid: &str) -> Vec<Line> {
        tab_menu_extra(self, uid)
    }

    fn run_tab_menu_extra(&mut self, uid: &str, menu_id: &str, tx: &mut Tx) -> bool {
        if crate::tabs::snooze::run_menu(self, uid, menu_id, tx) {
            return true;
        }
        if let Some(t) = self.tab(uid)
            && !t.is_draft()
            && crate::tabs::pins::run_menu(self, &t.server.clone(), &t.id.clone(), menu_id, tx)
        {
            return true;
        }
        crate::view::sidebar::sections::run_tab_menu(self, uid, menu_id, tx)
    }

    fn close_tab(&mut self, uid: &str, tx: &mut Tx) {
        App::close_tab_animated(self, uid, tx);
    }

    fn shown_tab(&self) -> Option<String> {
        App::current_tab(self)
    }

    fn show_tab(&mut self, uid: &str, tx: &mut Tx) {
        App::select_tab(self, uid, tx);
    }

    fn unarchive_session(&mut self, server: &ServerKey, id: &str) {
        crate::servers::runtime::with_server(self, server, |s| App::unarchive_session(s, id));
    }

    fn on_sessions_hidden(&mut self, server: &ServerKey, ids: &[String], tx: &mut Tx) {
        self.on_sessions_hidden_impl(server, ids, tx);
    }

    fn on_sessions_unhidden(&mut self, server: &ServerKey, session: &str, restored: &[SessionInfo], restore_focus: bool, tx: &mut Tx) {
        self.on_sessions_unhidden_impl(server, session, restored, restore_focus, tx);
    }

    fn on_session_renamed(&mut self, server: &ServerKey, id: &str, title: &str) {
        self.rename_home_project_session(server, id, title);
        self.session_search.invalidate();
    }

    fn on_sessions_removed(&mut self, server: &ServerKey, gone: &[String], tx: &mut Tx) {
        self.on_sessions_removed_impl(server, gone, tx);
    }

    fn on_archive_replied(&mut self, session: String, ok: bool, tx: &mut Tx) {
        self.archive_move_replied(&session, true, ok, tx);
    }

    fn on_unarchive_replied(&mut self, session: String, ok: bool, why: &str, tx: &mut Tx) {
        self.archive_move_replied(&session, false, ok, tx);
        self.switcher_restore_replied(session, ok, why, tx);
    }

    fn deliverer(&self) -> Option<HostDeliverer> {
        let deliver = App::deliverer(self);
        Some(Box::new(move |action: HostAction| {
            deliver(Box::new(move |s: &mut App, tx: &mut Tx| action(s, tx)));
        }))
    }

    fn save_file(&mut self, options: FileDialogOptions, tx: &mut Tx, on_done: SaveFileDone) {
        #[cfg(not(target_arch = "wasm32"))]
        tx.save_file(options, move |s: &mut App, answer, tx| {
            on_done(s, answer.map_err(|e| e.0), tx);
        });
        #[cfg(target_arch = "wasm32")]
        drop((options, tx, on_done));
    }
}

impl App {
    pub fn begin_rename(&mut self, t: &Target) {
        split::begin_rename(self, t, None);
    }

    pub fn finish_rename(&mut self, save: bool) {
        split::finish_rename(self, save);
    }

    pub fn open_rename_dialog(&mut self, t: &Target) {
        split::open_rename_dialog(self, t, None);
    }

    pub(crate) fn session_write_replied(&mut self, data: &Value, error: Option<WireError>, tx: &mut Tx) {
        split::session_write_replied(self, data, error, tx);
    }

    pub fn ask_delete(&mut self, id: &str) {
        let server = crate::servers::runtime::active(self).clone();
        split::ask_delete_on(self, &server, id, None);
    }

    pub fn ask_delete_on(&mut self, server: &ServerKey, id: &str) {
        split::ask_delete_on(self, server, id, None);
    }

    pub fn cancel_delete(&mut self, tx: &mut Tx) {
        split::cancel_delete(self, tx);
    }

    pub(crate) fn exporting(&self, server: &ServerKey, id: &str) -> bool {
        self.kernel.slots.get(&MENUS).exporting(server, id)
    }

    pub(crate) fn export_session_on(&mut self, server: &ServerKey, id: &str) {
        split::export_session_on(self, server, id, None);
    }
}

/// Moves the open session to `words` (the TUI's `/cd`): the server expands `~` and resolves
/// a relative path against the session's directory. A failure says so in a toast with the
/// server's words, as Desktop's `changeDirectory` does (`use-session-commands.tsx:337-353`).
fn change_directory(s: &mut App, words: &str, _tx: &mut Tx) {
    let Some(session) = s.open_root_session() else { return };
    let directory = words.trim().to_owned();
    if directory.is_empty() {
        crate::status_toast::fail(s, opencode_i18n::t!("command.session.cd.required"), "");
        return;
    }
    s.job_async(move |srv| async move {
        let moved = srv.move_session(&session, &directory).await;
        Box::new(move |s: &mut App, _tx: &mut Tx| {
            if let Err(error) = moved {
                crate::status_toast::failed_wire(s, opencode_i18n::t!("command.session.cd.failed"), &error);
            }
        }) as crate::jobs::Apply
    });
}

/// Kernel feature registration for session context menus, rename, delete, unread, and preferences.
pub struct SessionMenuFeature;

impl Feature<App> for SessionMenuFeature {
    fn id(&self) -> &'static str {
        "feature.session_menu"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&split::SESSION_MENU_SPLIT);
        builder.register_slot(&MENUS);
        builder.register_slot(&DELETED_TABS);
        builder.add_command(
            CommandEntry::<App>::from_key(
                "rename",
                opencode_i18n::key!("command.session.rename"),
                crate::commands::order::RENAME,
                |s, tx| {
                    let Some(id) = s.open_root_session() else { return };
                    tx.instant();
                    let target = Target::on(crate::servers::runtime::active(s), &id, Spot::Header);
                    if s.narrow() {
                        split::open_rename_dialog(s, &target, Some(tx));
                    } else {
                        split::begin_rename(s, &target, Some(tx));
                    }
                },
            )
            // As in the TUI, `/rename <title>` renames and a bare `/rename` asks the server to
            // generate a new title (`message-timeline.tsx:300-310`).
            .describe(opencode_i18n::key!("command.session.rename.description"))
            .slash("rename")
            .slash_words(|s, words, tx| {
                let Some(id) = s.open_root_session() else { return };
                split::set_title(s, &id, words, Some(tx));
            })
            .bind_id(Bind::Rename.id())
            .when(|s| {
                let menus = s.kernel.slots.get(&MENUS);
                s.open_root_session().is_some_and(|id| {
                    menus.renaming().is_none()
                        && !menus.rename_dialog_open()
                        && !menus.generating(crate::servers::runtime::active(s), &id)
                })
            }),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.title.generate",
                opencode_i18n::key!("command.session.title.generate"),
                crate::commands::order::TITLE_GENERATE,
                |s, tx| {
                    let Some(id) = s.open_root_session() else { return };
                    split::set_title(s, &id, "", Some(tx));
                },
            )
            .describe(opencode_i18n::key!("command.session.title.generate.description"))
            .section("session")
            // Not while the title is edited or one is on its way (`message-timeline.tsx:317`).
            .when(|s| {
                let menus = s.kernel.slots.get(&MENUS);
                s.open_root_session().is_some_and(|id| {
                    menus.renaming().is_none() && !menus.generating(crate::servers::runtime::active(s), &id)
                })
            }),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.export",
                opencode_i18n::key!("command.session.export"),
                crate::commands::order::EXPORT,
                |s, tx| {
                    let Some(id) = s.open_root_session() else { return };
                    split::export_session_on(s, &crate::servers::runtime::current(), &id, Some(tx));
                },
            )
            .describe(opencode_i18n::key!("command.session.export.description"))
            .slash("export")
            .section("session")
            .when(|s| s.open_root_session().is_some_and(|id| !s.exporting(crate::servers::runtime::active(s), &id))),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.exportMarkdown",
                opencode_i18n::key!("rune.command.session.exportMarkdown"),
                crate::commands::order::EXPORT_MARKDOWN,
                |s, tx| {
                    let Some(id) = s.open_root_session() else { return };
                    split::export_session_as(
                        s,
                        &crate::servers::runtime::current(),
                        &id,
                        split::ExportFormat::Markdown,
                        Some(tx),
                    );
                },
            )
            .describe(opencode_i18n::key!("rune.command.session.exportMarkdown.description"))
            .section("session")
            .when(|s| s.open_root_session().is_some_and(|id| !s.exporting(crate::servers::runtime::active(s), &id))),
        );
        // `/cd <path>` mirrors the TUI's: the server resolves `~` and relative paths against the
        // session's directory, moving it to any folder, another project's too
        // (`use-session-commands.tsx:337-353`). Hidden from the palette, which can't supply its
        // argument; the composer's `/cd` lists directories for it.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.cd",
                opencode_i18n::key!("command.session.cd"),
                crate::commands::order::SESSION_CD,
                |s, tx| change_directory(s, "", tx),
            )
            .describe(opencode_i18n::key!("command.session.cd.description"))
            .slash("cd")
            .slash_words(change_directory)
            .slash_complete(opencode_kernel::SlashComplete::Directory)
            .hidden()
            .when(|s| s.open_root_session().is_some()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.copyID",
                opencode_i18n::key!("command.session.copyID"),
                crate::commands::order::COPY_SESSION,
                |s, tx| {
                    let id = s.active_session_id().map(str::to_owned);
                    s.copy_id(id, tx);
                },
            )
            .section("session")
            .when(|s| s.active_session_id().is_some()),
        );
        // Hide until reply, where Desktop archives (`use-session-commands.tsx` `session.archive`,
        // opencode#65428): the open root session leaves the sidebar until it replies, on this
        // machine only. An archived one is brought back (opencode#66327).
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.archive",
                opencode_i18n::key!("rune.navigation.hide.verb.reply"),
                crate::commands::order::SESSION_ARCHIVE,
                |s, tx| match s.open_root_archived() {
                    Some((id, false)) => {
                        let server = crate::servers::runtime::active(s).clone();
                        crate::shell::navigation::apply_hide(s, &server, &id, 0, "hide:reply", tx);
                    }
                    Some((id, true)) => App::unarchive_session(s, &id),
                    None => {}
                },
            )
            .bind_id(Bind::ArchiveSession.id())
            .when(|s| s.open_root_archived().is_some()),
        );
        // Unarchive session (`session.unarchive`, opencode#66327): the open root session, archived.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.unarchive",
                opencode_i18n::key!("command.session.unarchive"),
                crate::commands::order::SESSION_UNARCHIVE,
                |s, _| {
                    if let Some((id, true)) = s.open_root_archived() {
                        App::unarchive_session(s, &id);
                    }
                },
            )
            .when(|s| matches!(s.open_root_archived(), Some((_, true)))),
        );
        // Delete session (`message-timeline.tsx:268-277`): the open root session's confirmation.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.delete",
                opencode_i18n::key!("command.session.delete"),
                crate::commands::order::SESSION_DELETE,
                |s, tx| {
                    let Some(id) = s.open_root_session() else { return };
                    tx.instant();
                    let server = crate::servers::runtime::active(s).clone();
                    split::ask_delete_on(s, &server, &id, Some(tx));
                },
            )
            .when(App::in_root_session),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(DELETE_OVERLAY_ID)
                .with_is_open(split::delete_is_open)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| split::render_delete(s, cx))
                .with_key(split::key)
                // Runs after `history.jump` (and `history.fork` visually above it) because
                // `session_menu::key` also handles global `Bind::Rename` (`Ctrl+R`).
                .after_key(crate::message_nav::JUMP_OVERLAY_ID)
                .with_dismiss(App::cancel_delete),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(RENAME_OVERLAY_ID)
                .with_is_open(split::rename_is_open)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| split::render_rename(s, cx))
                .above(DELETE_OVERLAY_ID)
                .with_dismiss(split::close_rename_dialog),
        );
        builder.add_setup("session_menu.waker", split::setup_waker);
        // Hydrate manual unread and per-session preferences from the in-memory boot packet (or
        // already-ready storage in a new window) before Frame 1 so the first context menu includes
        // Mark as unread/read and accurate Mute/Hide state immediately.
        builder.add_setup("session_menu.hydrate", |s, _| {
            let _changed = hydrate(s);
        });
        builder.schedule(
            crate::tick::stage::INGEST_HYDRATE,
            "session_menu.unread",
            |s, _, _| unread::poll(s),
        );
        // Precaution: both hydrate through `Tracked<Menus>` and `storage`.
        builder
            .schedule(
                crate::tick::stage::INGEST_HYDRATE,
                "session_menu.preferences",
                |s, _, _| preferences::poll(s),
            )
            .after("session_menu.unread");
        // Precaution: `mentions.poll` (`refresh_suggestions` -> `mention_items`) reads `sessions`,
        // which `session_menu.poll_rename` (and downstream `poll_delete`) mutates on timeout.
        builder
            .schedule(
                crate::tick::stage::DERIVE_COMPOSER,
                "session_menu.poll_rename",
                split::poll_rename,
            )
            .after("mentions.poll");
        // Known/precaution: shares `menus` and `sessions` with `session_menu.poll_rename`.
        builder
            .schedule(
                crate::tick::stage::DERIVE_COMPOSER,
                "session_menu.poll_delete",
                split::poll_delete,
            )
            .after("session_menu.poll_rename");
    }
}

/// Whether a delete request for `(server, id)` has been committed and is still in flight.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_deleting(s: &App, server: &ServerKey, id: &str) -> bool {
    s.kernel
        .slots
        .untracked(&DELETED_TABS)
        .in_flight
        .iter()
        .any(|(srv, sid, _)| sid == id && crate::servers::runtime::same_peer_key(srv, server))
}
