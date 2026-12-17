//! Desktop host adapter for `opencode-feature-session-menu` (`features/session-menu`).

mod delete_tabs;

pub use opencode_feature_session_menu::*;
pub(crate) use delete_tabs::{DeletedEntry, DeletedTab, tabs_with_pending_deletes};
use delete_tabs::DELETED_TABS;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::Write;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use opencode_ui::popup::{Menu, PopupAnchor};
use rune::{El, FileDialogOptions, Tx};
use serde_json::Value;
use session_view::palette::Pal;

use crate::keymap::Bind;
use crate::tabs::snooze::For;
use crate::App;

/// A right-click on `e` opens `t`'s menu (specialized to [`App`]).
pub fn on(e: El, t: Target) -> El {
    opencode_feature_session_menu::on::<App>(e, t)
}

/// [`on`] for a Home row: Open and Open in background lead its menu.
pub fn on_home(e: El, t: Target) -> El {
    opencode_feature_session_menu::on_home::<App>(e, t)
}

pub(crate) static MENUS: Slot<Menus> = Slot::new();

impl SessionMenuHost for App {
    crate::kernel::impl_app_slot_methods!(MENUS => get: menus, mut: menus_mut -> Menus);
    crate::kernel::delegate_app_host_methods!(
        sessions, sessions_mut_opt, transcript, project_navigation,
        stage_active, active_server, live_server_ref, write_server,
        format_wire_error_said, toast_fail, toast_say, toast_succeed,
        storage_read_write_json,
    );
    crate::kernel::forward_app_methods! {
        fn save_tabs(&mut self);
        fn record_inbox_shown(&mut self);
    }

    fn session(&self, id: &str) -> Option<&SessionInfo> {
        App::session(self, id)
            .or_else(|| self.inbox_archived().iter().find(|a| a.id == id))
            .or_else(|| self.kernel.slots.get(&crate::home_search::HOME_SEARCH).project_sessions.session(id))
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

    /// Consolidated's strip leaves out the tabs its pinned area holds (`tab-strip.tsx:715-719`),
    /// and under Settings › Group tabs shows each group's tabs in the groups' order, a collapsed
    /// group's hidden tabs not among them (`auto-tab-groups.ts:72`). A narrow window's drawer
    /// shows every tab (`titlebar.tsx:840-855`).
    fn strip_tabs(&self) -> Vec<TabSummary> {
        if self.narrow() {
            return self.tab_summaries();
        }
        match crate::tabs::auto_groups::groups(self) {
            Some(groups) => groups.iter().flat_map(|g| g.tabs.iter()).map(|&i| self.tabs[i].summary()).collect(),
            None => self.tabs.iter().filter(|t| !crate::tabs::pins::holds(self, t)).map(crate::tabs::Tab::summary).collect(),
        }
    }

    fn layout_has_sidebar(&self) -> bool {
        self.tab_layout().has_sidebar()
    }

    fn navigation_prototype(&self) -> bool {
        self.settings.navigation_prototype()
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
        if *server == self.active_server() {
            return self.session(id).map(|i| (i.title.to_string(), i.project.as_str().to_owned()));
        }
        if !self.checkout.known(server, id) {
            return None;
        }
        let title = self
            .tabs
            .iter()
            .find(|t| !t.is_draft() && t.server == *server && t.id == id)
            .map(|t| t.title.clone())
            .unwrap_or_default();
        let project = self.checkout.project(server, id).map(|p| p.id.clone()).unwrap_or_default();
        Some((title, project))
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

    fn server_label(&self, server: &ServerKey) -> String {
        crate::servers::runtime::label(server)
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

    fn on_rename_focus_taken(&mut self) {
        self.composer.focused = false;
        self.search.focused = false;
    }

    fn refresh_session(&mut self, id: &str) {
        self.fetch_info(id);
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

    fn pin_menu_extra(&self, server: &ServerKey, id: &str) -> Vec<crate::session_menu::Line> {
        crate::tabs::pins::menu_lines(self, server, id)
    }

    fn run_pin_menu_extra(&mut self, server: &ServerKey, id: &str, menu_id: &str, tx: &mut Tx) -> bool {
        crate::tabs::pins::run_menu(self, server, id, menu_id, tx)
    }

    fn tab_menu_extra(&self, uid: &str) -> Vec<crate::session_menu::Line> {
        // Experimental › Snooze tabs adds its submenu after the others.
        let snooze = crate::tabs::snooze::menu_lines(self, uid);
        if self.settings.new_navigation_enabled() {
            let mut out = crate::shell::navigation::groups::tab_menu_lines(self, uid);
            if let Some(t) = self.tab(uid)
                && !t.is_draft()
            {
                let mut lead = crate::tabs::pins::menu_lines(self, &t.server, &t.id);
                lead.extend(out);
                out = lead;
            }
            out.extend(snooze);
            return out;
        }
        let mut out = crate::tabs::groups::tab_menu(self, uid);
        out.extend(snooze);
        out
    }

    fn run_tab_menu_extra(&mut self, uid: &str, menu_id: &str, tx: &mut Tx) -> bool {
        if crate::tabs::snooze::run_menu(self, uid, menu_id, tx) {
            return true;
        }
        if self.settings.new_navigation_enabled() {
            if let Some(t) = self.tab(uid)
                && !t.is_draft()
                && crate::tabs::pins::run_menu(self, &t.server.clone(), &t.id.clone(), menu_id, tx)
            {
                return true;
            }
            return crate::shell::navigation::groups::run_tab_menu(self, uid, menu_id, tx);
        }
        crate::tabs::groups::run_tab_menu(self, uid, menu_id, tx)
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

    fn is_session_pinned(&self, server: &ServerKey, id: &str) -> bool {
        let key = crate::view::sidebar::state::key(server.as_str(), id);
        self.project_state.recent.pins.contains(&key)
    }

    fn toggle_session_pin(&mut self, server: &ServerKey, id: &str) {
        let key = crate::view::sidebar::state::key(server.as_str(), id);
        let recent = &mut self.project_state.recent;
        if recent.pins.contains(&key) {
            recent.unpin(&key);
        } else {
            recent.pin(key);
        }
    }

    fn archive_session(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) {
        crate::servers::runtime::with_server(self, server, |s| App::archive_session(s, id, tx));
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

    fn on_snooze_replied(&mut self, session: &str, until: Option<i64>, ok: bool) {
        self.snooze_replied(session, until, ok);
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
        let _ = (options, tx, on_done);
    }
}

impl App {
    pub fn begin_rename(&mut self, t: &Target) {
        begin_rename(self, t);
    }

    pub fn finish_rename(&mut self, save: bool) {
        finish_rename(self, save);
    }

    pub fn open_rename_dialog(&mut self, t: &Target) {
        open_rename_dialog(self, t);
    }

    pub(crate) fn session_write_replied(&mut self, data: &Value, error: Option<WireError>, tx: &mut Tx) {
        session_write_replied(self, data, error, tx);
    }

    pub fn ask_delete(&mut self, id: &str) {
        self.record_inbox_shown();
        ask_delete(self, id);
    }

    pub fn ask_delete_on(&mut self, server: &ServerKey, id: &str) {
        self.record_inbox_shown();
        ask_delete_on(self, server, id);
    }

    pub fn cancel_delete(&mut self, tx: &mut Tx) {
        cancel_delete(self, tx);
    }

    pub(crate) fn exporting(&self, server: &ServerKey, id: &str) -> bool {
        exporting(self, server, id)
    }

    pub(crate) fn export_session_on(&mut self, server: &ServerKey, id: &str) {
        export_session_on(self, server, id);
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
    s.job(move |srv| {
        let moved = srv.move_session(&session, &directory);
        Box::new(move |s: &mut App, _tx: &mut Tx| {
            if let Err(error) = moved {
                crate::status_toast::failed_wire(s, opencode_i18n::t!("command.session.cd.failed"), &error);
            }
        }) as crate::jobs::Apply
    });
}

fn snoozable(s: &App) -> Option<&SessionInfo> {
    let root = s.root_of(s.active_session_id()?);
    let info = s.session(root)?;
    (info.parent.is_none() && !info.is_archived()
        && crate::session::inbox::snooze::enabled(s, crate::servers::runtime::active(s))).then_some(info)
}

fn snooze_open(s: &mut App, preset: For, tx: &mut Tx) {
    if let Some(id) = snoozable(s).map(|i| i.id.clone()) {
        s.snooze_session(&id, preset.until(*s.now_ms), tx);
    }
}

/// Kernel feature registration for session context menus, rename, delete, unread, and preferences.
pub struct SessionMenuFeature;

impl Feature<App> for SessionMenuFeature {
    fn id(&self) -> &'static str {
        "feature.session_menu"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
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
                    s.begin_rename(&Target::active(s, &id, Spot::Header));
                },
            )
            // As in the TUI, `/rename <title>` renames and a bare `/rename` asks the server to
            // generate a new title (`message-timeline.tsx:300-310`).
            .describe(opencode_i18n::key!("command.session.rename.description"))
            .slash("rename")
            .slash_words(|s, words, _| {
                let Some(id) = s.open_root_session() else { return };
                generate_title::set_title(s, &id, words);
            })
            .bind_id(Bind::Rename.id())
            .when(|s| {
                let menus = s.kernel.slots.get(&MENUS);
                s.open_root_session().is_some_and(|id| menus.renaming().is_none() && !menus.generating(crate::servers::runtime::active(s), &id))
            }),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.title.generate",
                opencode_i18n::key!("command.session.title.generate"),
                crate::commands::order::TITLE_GENERATE,
                |s, _| {
                    let Some(id) = s.open_root_session() else { return };
                    generate_title::set_title(s, &id, "");
                },
            )
            .describe(opencode_i18n::key!("command.session.title.generate.description"))
            .section("session")
            // Not while the title is edited or one is on its way (`message-timeline.tsx:317`).
            .when(|s| {
                let menus = s.kernel.slots.get(&MENUS);
                s.open_root_session().is_some_and(|id| menus.renaming().is_none() && !menus.generating(crate::servers::runtime::active(s), &id))
            }),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.export",
                opencode_i18n::key!("command.session.export"),
                crate::commands::order::EXPORT,
                |s, _| {
                    let Some(id) = s.open_root_session() else { return };
                    s.export_session_on(&crate::servers::runtime::current(), &id);
                },
            )
            .describe(opencode_i18n::key!("command.session.export.description"))
            .slash("export")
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
                |_, _| {},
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
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.snooze.hour",
                opencode_i18n::key!("rune.command.session.snooze.hour"),
                crate::commands::order::SESSION_SNOOZE_HOUR,
                |s, tx| snooze_open(s, For::Hour, tx),
            )
            .section("session")
            .when(|s| snoozable(s).is_some()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.snooze.threeHours",
                opencode_i18n::key!("rune.command.session.snooze.threeHours"),
                crate::commands::order::SESSION_SNOOZE_THREE_HOURS,
                |s, tx| snooze_open(s, For::ThreeHours, tx),
            )
            .section("session")
            .when(|s| snoozable(s).is_some()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.snooze.tomorrow",
                opencode_i18n::key!("rune.command.session.snooze.tomorrow"),
                crate::commands::order::SESSION_SNOOZE_TOMORROW,
                |s, tx| snooze_open(s, For::TomorrowMorning, tx),
            )
            .section("session")
            .when(|s| snoozable(s).is_some()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.snooze.nextWeek",
                opencode_i18n::key!("rune.command.session.snooze.nextWeek"),
                crate::commands::order::SESSION_SNOOZE_NEXT_WEEK,
                |s, tx| snooze_open(s, For::NextWeek, tx),
            )
            .section("session")
            .when(|s| snoozable(s).is_some()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.unsnooze",
                opencode_i18n::key!("rune.command.session.unsnooze"),
                crate::commands::order::SESSION_UNSNOZE,
                |s, _| {
                    if let Some(id) = snoozable(s).map(|i| i.id.clone()) {
                        s.unsnooze_session(&id);
                    }
                },
            )
            .section("session")
            .when(|s| snoozable(s).is_some_and(|i| i.is_snoozed(*s.now_ms))),
        );
        // Archive session (`use-session-commands.tsx` `session.archive`, opencode#65428): the open root
        // session; its tab closes, as archiving it from the sidebar does. It toggles, so the one
        // shortcut archives a session and brings an archived one back (opencode#66327).
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.archive",
                opencode_i18n::key!("command.session.archive"),
                crate::commands::order::SESSION_ARCHIVE,
                |s, tx| match s.open_root_archived() {
                    Some((id, false)) => App::archive_session(s, &id, tx),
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
                    s.ask_delete(&id);
                },
            )
            .when(App::in_root_session),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(DELETE_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view::confirm(s, p, cx)
                })
                .with_key(|s, ev, tx| key(s, ev, tx))
                // Runs after `history.jump` (and `history.fork` visually above it) because
                // `session_menu::key` also handles global `Bind::Rename` (`Ctrl+R`).
                .after_key(crate::message_nav::JUMP_OVERLAY_ID)
                .with_dismiss(|s, tx| cancel_delete(s, tx)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(RENAME_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    rename_dialog::view(s, p, cx)
                })
                .above(DELETE_OVERLAY_ID)
                .with_dismiss(|s, tx| close_rename_dialog(s, tx)),
        );
        // Hydrate manual unread and per-session preferences from the in-memory boot packet (or
        // already-ready storage in a new window) before Frame 1 so the first context menu includes
        // Mark as unread/read and accurate Mute/Hide state immediately.
        builder.add_setup("session_menu.hydrate", |s, _| {
            hydrate(s);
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
                |s, now, tx| poll_rename(s, now, tx),
            )
            .after("mentions.poll");
        // Known/precaution: shares `menus` and `sessions` with `session_menu.poll_rename`.
        builder
            .schedule(
                crate::tick::stage::DERIVE_COMPOSER,
                "session_menu.poll_delete",
                |s, now, tx| poll_delete(s, now, tx),
            )
            .after("session_menu.poll_rename");
    }
}
