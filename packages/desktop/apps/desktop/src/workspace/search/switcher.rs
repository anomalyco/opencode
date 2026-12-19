//! Desktop host adapter for `opencode-feature-switcher` (`features/switcher`).

pub use opencode_feature_switcher::*;

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::Server;
use opencode_kit::model::{Project, SessionInfo, SharedStr};
use opencode_kit::servers::ServerKey;
use rune::{El, KeyEvent, Tracked, Tx, Waker};
use session_view::palette::Pal;

use crate::keymap::Bind;
use crate::pickers::PickerHost as _;
use crate::{App, Route};

pub(crate) static SWITCHER: Slot<Switcher> = Slot::new();
static PALETTE_COMMANDS_CACHE: Slot<PaletteCommandsCache> = Slot::new();
static REMOTE_SEEDS_CACHE: Slot<RemoteSeedsCache> = Slot::new();

/// Exact O(1) stamp covering every host state input read by [`App::palette_commands`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PaletteCommandStamp {
    route: u64,
    sessions: (u64, u64),
    projects: (u64, u64),
    tabs: u64,
    source: (u64, u64),
    settings: u64,
    layout: u64,
    running: u64,
    stops: u64,
    queue_starts: u64,
    inboxes: u64,
    transcripts: u64,
    background: u64,
    reduced_motion: (u64, u64),
    pickers_catalog: (u64, u64),
    pickers_prefs_hash: u64,
    checkout: u64,
    slots: [u64; 10],
    plugins_hash: u64,
    keymap: u64,
    locale: &'static str,
    flags: u8,
}

#[derive(Default)]
struct PaletteCommandsCache {
    entry: RefCell<Option<(PaletteCommandStamp, Arc<[PaletteCommand]>)>>,
}

struct CachedRemoteSeed {
    home_stamp: u64,
    base: String,
    known: Arc<[SessionInfo]>,
    indexed: Arc<HashMap<SharedStr, (i64, i64)>>,
    projects: Arc<[Project]>,
    used_stamp: Option<u64>,
    used: Arc<[Project]>,
    other: Arc<[Project]>,
}

#[derive(Default)]
struct RemoteSeedsCache {
    entries: RefCell<HashMap<ServerKey, CachedRemoteSeed>>,
}

#[inline]
fn slot_ver<T: 'static>(app: &App, slot: &'static Slot<T>) -> u64 {
    app.kernel.slots.try_tracked(slot).map_or(0, Tracked::version)
}

fn palette_command_stamp(app: &App) -> PaletteCommandStamp {
    let mut pk_h = DefaultHasher::new();
    let sel = app.selection();
    (sel.model.provider.as_str(), sel.model.id.as_str(), sel.agent.as_str()).hash(&mut pk_h);
    let pk = &*app.composer_ext.pickers;
    pk.prefs.favorites.hash(&mut pk_h);
    if let Some(saved) = pk.presets_store.saved() {
        saved.len().hash(&mut pk_h);
        for pr in saved {
            (pr.provider_id.as_str(), pr.model_id.as_str(), pr.variant.as_deref(), pr.speed.as_deref())
                .hash(&mut pk_h);
        }
    }
    let mut pl_h = DefaultHasher::new();
    (
        Tracked::version(&app.plugins),
        crate::plugin_host::epoch(),
        crate::plugin_host::contrib::epoch(),
        crate::plugin_host::services::store::generation(),
        crate::plugin_host::console::version(),
        crate::updater::revision_untracked(app),
        crate::servers::version(),
        crate::servers::runtime::version(),
        crate::servers::health::version(),
        Tracked::version(&app.workspace_panes.browser),
        Tracked::version(&app.diag.debug),
    )
        .hash(&mut pl_h);
    for (i, p) in Tracked::untracked(&app.plugins).running() {
        if !p.half.contribs.borrow().commands.is_empty() {
            (i, p.half.surface_version(p.adopted_script())).hash(&mut pl_h);
        }
    }
    let open_root_exporting = app
        .open_root_session()
        .is_some_and(|id| app.exporting(crate::servers::runtime::active(app), &id));
    let flags = u8::from(Tracked::untracked(&app.window).is_settings())
        | (u8::from(app.narrow()) << 1)
        | (u8::from(open_root_exporting) << 2)
        | (u8::from(crate::plugin_host::services::diag::memory_log_active()) << 3);
    PaletteCommandStamp {
        route: Tracked::version(&app.route),
        sessions: app.sessions_version(),
        projects: app.projects_version(),
        tabs: Tracked::version(&app.tabs),
        source: (Tracked::id(&app.source), Tracked::version(&app.source)),
        settings: Tracked::version(&app.settings),
        layout: Tracked::version(&app.layout),
        running: Tracked::version(&app.running),
        stops: Tracked::version(&app.stops),
        queue_starts: Tracked::version(&app.queue.starts),
        inboxes: Tracked::version(&app.inboxes),
        transcripts: Tracked::version(&app.transcripts),
        background: Tracked::version(&app.appearance_state.background),
        reduced_motion: (
            Tracked::version(&app.appearance_state.reduced_motion),
            Tracked::version(&app.appearance_state.motion),
        ),
        pickers_catalog: (
            Tracked::id(&app.composer_ext.pickers.catalog),
            Tracked::version(&app.composer_ext.pickers.catalog),
        ),
        pickers_prefs_hash: pk_h.finish(),
        checkout: app.checkout.version(),
        slots: [
            slot_ver(app, &crate::add_menu::ADD_MENU),
            slot_ver(app, &crate::new_worktree::NEW_WORKTREE),
            slot_ver(app, &crate::panels::SIDE),
            slot_ver(app, &crate::settings::SETTINGS_SCREEN),
            slot_ver(app, &crate::session::meta::flags::FLAGS),
            slot_ver(app, &crate::egg::EGG),
            slot_ver(app, &crate::files::FILES),
            slot_ver(app, &crate::rewind::REWIND),
            slot_ver(app, &crate::terminal::TERMINAL),
            slot_ver(app, &crate::review::REVIEW),
        ],
        plugins_hash: pl_h.finish(),
        keymap: crate::keymap::overrides::version(),
        locale: opencode_i18n::locale().id(),
        flags,
    }
}

fn build_palette_commands(app: &App) -> Arc<[PaletteCommand]> {
    Arc::from(
        App::palette_commands(app)
            .into_iter()
            .map(|c| PaletteCommand {
                id: c.id,
                title: c.title.into(),
                description: c.description.into(),
                hint: c.keys,
                chord: c.keys.is_none().then(|| c.effective_chord()).flatten(),
                featured: c.featured,
            })
            .collect::<Vec<_>>(),
    )
}

fn parked_live_server(s: &mut App, key: &ServerKey) -> Option<Server> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::servers::runtime::live_server_for_key(s, key)
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::servers::runtime::with_server_no_snap(s, key, |s| match &*s.source {
            crate::Source::Live { server, .. } => Some(server.clone()),
            crate::Source::Fixture => None,
        })
        .flatten()
    }
}

fn empty_projects_arc() -> Arc<[Project]> {
    Arc::from([])
}

fn read_parked_used_projects(s: &mut App, key: &ServerKey) -> (Arc<[Project]>, Arc<[Project]>) {
    crate::servers::runtime::with_server_no_snap(s, key, |s| {
        let used: Arc<[Project]> = Arc::from(s.used_projects().into_iter().cloned().collect::<Vec<_>>());
        let other: Arc<[Project]> = Arc::from(s.other_projects().into_iter().cloned().collect::<Vec<_>>());
        (used, other)
    })
    .unwrap_or_else(|| (empty_projects_arc(), empty_projects_arc()))
}

/// Whether any session-search surface in this window is open or active (untracked read for quiet
/// periodic memory maintenance; mirrors `search_index::is_wanted`).
pub(crate) fn is_search_open(s: &App) -> bool {
    let palette = s
        .kernel
        .slots
        .try_untracked(&SWITCHER)
        .is_some_and(|sw| sw.is_open() && sw.mode != SwitcherMode::Commands);
    let home = matches!(Tracked::untracked(&s.route), Route::Home) && {
        let search = Tracked::untracked(&s.search);
        search.focused || !search.text.is_empty()
    };
    palette || home
}

fn open_restored_here(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    let active = crate::servers::runtime::active(s);
    let uid = (*active == *server && (s.session(id).is_some() || s.inbox_archived().iter().any(|a| a.id == id)))
        .then(|| crate::tabs::session_uid(active, id));
    s.open_inbox_session(uid.as_deref().unwrap_or(id), tx);
}

impl SwitcherPalette for App {
    fn with_retained_palette<R>(&self, cx: &rune::Cx<Self>, f: impl FnOnce(&Pal) -> R) -> R {
        let p = crate::view::WindowPalette::sync_retained(self, cx);
        f(&p)
    }
}

impl SwitcherHost for App {
    crate::kernel::impl_app_slot_methods!(SWITCHER => get: switcher, mut: switcher_mut -> Switcher);
    crate::kernel::impl_app_field_methods!(session_search => get: session_search, mut: session_search_mut -> SessionSearch);
    crate::kernel::delegate_app_host_methods!(
        sessions, session, session_active_ms, push_session,
        project, project_for_session, is_home, settings_open, is_stage,
        narrow_width, live_server_cloned, active_server, switch_server,
        prefetch_session, handle_shortcut,
    );
    crate::kernel::forward_app_methods! {
        fn view_runs(&self) -> u64;
        fn unarchive_session_locally(&mut self, id: &str);
        fn run_command(&mut self, id: &'static str, tx: &mut Tx);
        fn ensure_workspace_files(&mut self, session_id: &str);
        fn open_workspace_file(&mut self, path: &str, preview: bool, line: Option<u32>, tx: &mut Tx);
        fn open_inbox_session(&mut self, id: &str, tx: &mut Tx);
    }

    fn listed_projects(&self) -> (Vec<&Project>, Vec<&Project>) {
        (App::used_projects(self), App::other_projects(self))
    }

    fn sessions_version(&self) -> (u64, u64) {
        (
            Tracked::id(&self.sessions),
            Tracked::version(&self.sessions)
                .wrapping_add(Tracked::version(&self.recent_page)),
        )
    }

    fn projects_version(&self) -> (u64, u64) {
        (Tracked::id(&self.projects), Tracked::version(&self.projects))
    }

    fn is_session_open(&self, id: &str) -> bool {
        *self.route == Route::here(id.to_owned())
    }

    fn is_tab_open(&self, server: Option<&ServerKey>, id: &str) -> bool {
        match server {
            Some(key) => self.tabs.iter().any(|t| t.is(key, id)),
            None => self.tabs.iter().any(|t| t.id == id),
        }
    }

    fn home_search_active(&self) -> bool {
        matches!(*self.route, Route::Home) && (self.search.focused || !self.search.text.is_empty())
    }

    fn peer_waker(&self) -> Option<Waker> {
        crate::windows::peer::waker(self)
    }

    fn foreground_server(&self) -> ServerKey {
        if self.live() { crate::servers::runtime::desired(self) } else { crate::servers::runtime::active(self).clone() }
    }
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool { crate::servers::runtime::same_peer_key(a, b) }
    fn server_label(&self, key: &ServerKey) -> String {
        crate::servers::registry::label_of(self, key)
    }

    fn server_health_failed(&self, key: &ServerKey) -> bool {
        opencode_servers::health::is_failed(crate::servers::health::get(key).as_ref())
    }

    fn remote_server_seeds(&mut self, archived: bool) -> Vec<RemoteSeed> {
        self.shared_remote_server_seeds(archived, true)
            .into_iter()
            .map(|s| RemoteSeed {
                server: s.server,
                tag: s.tag,
                conn: s.conn,
                known: s.known.to_vec(),
                indexed: (*s.indexed).clone(),
                projects: s.projects.to_vec(),
                used: s.used.to_vec(),
                other: s.other.to_vec(),
            })
            .collect()
    }

    fn shared_remote_server_seeds(&mut self, _archived: bool, include_used_projects: bool) -> Vec<SharedRemoteSeed> {
        let visible = crate::servers::registry::visible(self);
        let active = crate::servers::runtime::active(self).clone();
        let usable: Vec<ServerKey> = visible.iter().map(|e| e.key()).collect();
        let count = usable.len();
        if let Some(cache) = self.kernel.slots.try_untracked(&REMOTE_SEEDS_CACHE) {
            cache.entries.borrow_mut().retain(|k, _| usable.contains(k));
        }
        let checkout_home_stamp = include_used_projects.then(|| self.checkout.home_data_stamp());
        let mut out = Vec::new();
        for key in usable.into_iter().filter(|k| *k != active) {
            let Some(conn) = parked_live_server(self, &key) else {
                continue;
            };
            let Some(home_stamp) = self.checkout.with_parked_nav(&key, |link, _, _, _, _| link.home_data_stamp()) else {
                continue;
            };
            let tag = (count >= 2 && !crate::servers::runtime::is_local_sidecar(&key))
                .then(|| crate::servers::registry::label_of(self, &key));
            let cached_hit = self.kernel.slots.try_untracked(&REMOTE_SEEDS_CACHE).and_then(|cache| {
                let map = cache.entries.borrow();
                let entry = map.get(&key)?;
                if entry.home_stamp != home_stamp || entry.base != conn.base {
                    return None;
                }
                let used_other = if !include_used_projects {
                    Some((empty_projects_arc(), empty_projects_arc()))
                } else if entry.used_stamp == checkout_home_stamp {
                    Some((Arc::clone(&entry.used), Arc::clone(&entry.other)))
                } else {
                    None
                };
                Some((Arc::clone(&entry.known), Arc::clone(&entry.indexed), Arc::clone(&entry.projects), used_other))
            });
            let (known, indexed, projects, used, other) = if let Some((known, indexed, projects, used_other)) = cached_hit {
                match used_other {
                    Some((used, other)) => (known, indexed, projects, used, other),
                    None => {
                        let (used, other) = read_parked_used_projects(self, &key);
                        if let Some(cache) = self.kernel.slots.try_untracked(&REMOTE_SEEDS_CACHE)
                            && let Some(entry) = cache.entries.borrow_mut().get_mut(&key)
                        {
                            entry.used_stamp = checkout_home_stamp;
                            entry.used = Arc::clone(&used);
                            entry.other = Arc::clone(&other);
                        }
                        (known, indexed, projects, used, other)
                    }
                }
            } else {
                let Some((known, indexed, projects)) = self
                    .checkout
                    .with_parked_nav(&key, |link, _, _, _, _| {
                        link.with_nav_data(|projects, sessions, recent_page, _, _, _, _, _| {
                            let known: Arc<[SessionInfo]> = Arc::from(
                                sessions.iter().filter(|i| i.parent.is_none()).cloned().collect::<Vec<_>>(),
                            );
                            let indexed: Arc<HashMap<SharedStr, (i64, i64)>> = Arc::new(
                                known
                                    .iter()
                                    .map(|i| (i.id.clone(), (recent_page.active_ms(i), i.idle.unwrap_or(0))))
                                    .collect(),
                            );
                            let projects: Arc<[Project]> = Arc::from(projects.to_vec());
                            (known, indexed, projects)
                        })
                    })
                    .flatten()
                else {
                    continue;
                };
                let (used, other) = if include_used_projects {
                    read_parked_used_projects(self, &key)
                } else {
                    (empty_projects_arc(), empty_projects_arc())
                };
                if let Some(cache) = self.kernel.slots.try_untracked(&REMOTE_SEEDS_CACHE) {
                    cache.entries.borrow_mut().insert(
                        key.clone(),
                        CachedRemoteSeed {
                            home_stamp,
                            base: conn.base.clone(),
                            known: Arc::clone(&known),
                            indexed: Arc::clone(&indexed),
                            projects: Arc::clone(&projects),
                            used_stamp: checkout_home_stamp,
                            used: Arc::clone(&used),
                            other: Arc::clone(&other),
                        },
                    );
                }
                (known, indexed, projects, used, other)
            };
            out.push(SharedRemoteSeed { server: key, tag, conn, known, indexed, projects, used, other });
        }
        out
    }

    fn unarchive_session(&mut self, id: String) -> bool {
        self.write(opencode_kit::client::Write::Unarchive(id))
    }

    fn unarchive_session_on(&mut self, server: &ServerKey, id: String) -> bool {
        crate::servers::runtime::with_server(self, server, |s| s.write(opencode_kit::client::Write::Unarchive(id))).unwrap_or(false)
    }

    fn unarchive_row(&mut self, server: &ServerKey, id: &str) -> bool {
        // A session the window never listed (from `server`'s snapshot, or `loaded` only when
        // `server` is the foreground peer) is listed first so its move can roll back.
        let active_server = self.foreground_server();
        let seed = self.switcher().known_session(&active_server, server, id, crate::servers::runtime::same_peer_key).cloned();
        crate::servers::runtime::with_server(self, server, |s| {
            if s.session(id).is_none()
                && !s.inbox_archived().iter().any(|a| a.id == id)
                && let Some(info) = seed
            {
                s.sessions.push(info);
            }
            s.session_search.invalidate();
            s.unarchive_session_sent(id)
        })
        .unwrap_or(false)
    }

    fn palette_commands(&self) -> Vec<PaletteCommand> {
        self.palette_commands_arc().to_vec()
    }

    fn palette_commands_arc(&self) -> Arc<[PaletteCommand]> {
        let stamp = palette_command_stamp(self);
        if let Some(cache) = self.kernel.slots.try_untracked(&PALETTE_COMMANDS_CACHE) {
            if let Some(hit) = cache
                .entry
                .borrow()
                .as_ref()
                .filter(|(prev, _)| *prev == stamp)
                .map(|(_, cmds)| Arc::clone(cmds))
            {
                return hit;
            }
            let built = build_palette_commands(self);
            *cache.entry.borrow_mut() = Some((stamp, Arc::clone(&built)));
            return built;
        }
        build_palette_commands(self)
    }

    fn palette_data_rev(&self) -> Option<u64> {
        let ft_rev = self
            .kernel
            .slots
            .try_untracked(&crate::fulltext::FULLTEXT)
            .map_or(0, |ft| ft.displayed_rev(crate::fulltext::Surface::Palette));
        let mut h = DefaultHasher::new();
        (
            palette_command_stamp(self),
            Tracked::version(&self.project_state.used),
            Tracked::version(&self.project_state.closed),
            ft_rev,
            slot_ver(self, &crate::settings::SETTINGS_PAGES),
            Tracked::version(&self.fixture_run.fixture),
        )
            .hash(&mut h);
        Some(h.finish())
    }

    fn palette_settings(&self, query: &str) -> Vec<PaletteSetting> {
        crate::settings::search::palette_settings(self, query)
            .into_iter()
            .map(|e| PaletteSetting { id: e.id, title: e.title, where_: e.where_ })
            .collect()
    }

    fn reveal_setting(&mut self, id: &str, tx: &mut Tx) {
        if let Some(e) = crate::settings::search::find_by_id(self, id) {
            crate::settings::reveal_setting(self, e, tx);
        }
    }

    fn side_tab_keys(&self, session_id: &str) -> Option<(Option<&str>, &[String])> {
        let tabs = &self.kernel.slots.get(&crate::panels::SIDE).sessions.get(self.panel_root(session_id))?.tab_state.tabs;
        Some((tabs.active.as_deref(), &tabs.all))
    }

    fn local_workspace_files(&self, session_id: &str, query: &str, limit: usize) -> Vec<String> {
        crate::files::split::ready_module(self).map_or_else(Vec::new, |m| (m.local_workspace_files)(self, session_id, query, limit))
    }

    fn fixture_find(&self) -> Option<(Vec<String>, Option<f64>)> {
        let extra = self.fixture_run.fixture["find_files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str().map(str::to_owned))
            .collect();
        Some((extra, self.fixture_run.fixture["find_ms"].as_f64()))
    }

    fn palette_fulltext_rows(&self) -> Vec<FullTextRow> {
        self.fulltext_rows(crate::fulltext::Surface::Palette)
            .iter()
            .map(|r| FullTextRow {
                session: r.session.clone(),
                kind: r.kind,
                message: r.message.clone(),
                snippet: r.snippet.clone(),
                more: r.more,
                fallback: r.fallback.clone(),
            })
            .collect()
    }

    fn palette_indexing_history(&self) -> bool {
        self.indexing_history(crate::fulltext::Surface::Palette)
    }

    fn before_switcher_open(&mut self, return_focus: Option<String>) -> (bool, Option<String>) {
        // Wake only dormant plugins whose `enabled`/`hidden` callbacks are not evaluated natively.
        crate::plugin_host::dormant::wake_kind(self, "commands", &["enabled", "hidden"]);
        let restore = merge_restore_origin(self.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).restore_origin(), self.composer.focused, return_focus);
        self.close_picker(false);
        self.close_project_switcher(false);
        if self.project_state.home_menu_open {
            self.project_state.home_menu_open = false;
        }
        if self.kernel.slots.untracked(&crate::session_menu::MENUS).edit.focused {
            self.kernel.slots.get_mut(&crate::session_menu::MENUS).edit.focused = false;
        }
        if Tracked::untracked(&self.composer).focused {
            self.composer.focused = false;
        }
        if Tracked::untracked(&self.search).focused {
            self.search.focused = false;
        }
        if self.kernel.slots.untracked(&crate::find::FIND).input.focused {
            self.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
        }
        restore
    }

    fn after_switcher_close(&mut self, restore_composer: bool) {
        self.composer.focused = restore_composer && self.has_composer();
    }

    fn open_session(&mut self, id: &str, find: Option<(&str, &str)>, tx: &mut Tx) {
        self.open(id, tx);
        // The palette is gone: show the chosen shell, not the previous transcript,
        // while the existing page request finishes. Keep its retry/back state.
        if let Some(open) = &mut *self.opening {
            open.step(crate::session_pages::OpenEvent::Expired);
        }
        if let Some((query, message)) = find {
            self.open_find_at(query, message, tx);
        }
    }

    fn open_project(&mut self, server: &ServerKey, directory: &str, tx: &mut Tx) {
        crate::servers::runtime::switch(self, server);
        if let Some(id) = self.project_at(directory).map(|p| p.id.clone()) {
            self.touch_project(&id);
            self.sort_projects();
        }
        crate::projects::ProjectsHost::open_draft_in(self, server, directory, tx);
        ProjectSwitcherHost::auto_focus_composer(self, tx);
    }

    fn open_restored_session(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) {
        if *server == crate::servers::runtime::desired(self) && *server == *crate::servers::runtime::active(self) {
            return open_restored_here(self, server, id, tx);
        }
        let (server, id) = (server.clone(), id.to_owned());
        self.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            crate::servers::runtime::switch(s, &server);
            open_restored_here(s, &server, &id, tx);
        }));
    }

    fn is_session_hidden(&self, server: &ServerKey, id: &str) -> bool {
        crate::session_menu::preferences::hidden(server, id)
    }

    fn unhide_session(&mut self, server: &ServerKey, id: &str) {
        crate::session_menu::preferences::update(self, crate::session_menu::preferences::Kind::Hidden, server, id, false);
    }

    fn session_marks(&self, id: &str) -> SessionMarks {
        let m = self.marks(id);
        SessionMarks { attention: m.attention, busy: m.busy, unread: m.unread }
    }

    fn remote_session_marks(&self, server: &ServerKey, id: &str, remote: Option<&SessionInfo>) -> SessionMarks {
        let _ = self.kernel.slots.get(&crate::subagents::WORKING_JOBS);
        let busy = self.checkout.snap_busy(server, id)
            || self.checkout.snap(server, id) == Some(crate::TabStatus::Busy)
            || self.working_jobs_on(server).any(|job| {
                job.session_id == id || crate::session_state::tab_root_of(self, server, &job.session_id) == id
            });
        SessionMarks { attention: false, busy, unread: remote.is_some_and(SessionInfo::unread) }
    }

    fn session_marks_batch(&self, ids: &[&str]) -> Vec<SessionMarks> {
        if ids.is_empty() {
            return Vec::new();
        }
        let snap = self.marks_snapshot();
        ids.iter()
            .map(|id| {
                let m = snap.marks_for_root(id);
                SessionMarks { attention: m.attention, busy: m.busy, unread: m.unread }
            })
            .collect()
    }

    fn session_avatar(&self, p: &Pal, project: Option<&Project>, name: &str, open: bool, unread: bool) -> El {
        crate::icons::session_avatar(self, p, project, name, open, unread)
    }

    fn avatar_memo_version(&self) -> u64 {
        let mut h = DefaultHasher::new();
        (Tracked::version(&self.appearance_state.icons), Tracked::version(&self.projects)).hash(&mut h);
        h.finish()
    }
}

impl App {
    pub fn open_switcher(&mut self) { open(self); }

    pub fn open_session_search(&mut self, tx: &mut Tx) { open_session_search(self, tx); }

    pub fn open_command_search(&mut self, tx: &mut Tx) { open_command_search(self, tx); }

    /// ⌘O: Quick Open, except in the draft's project picker, whose Add project row keeps it
    /// (the window's shortcuts run before the picker's keys).
    pub fn open_quick_open(&mut self, tx: &mut Tx) {
        if self.pickers().open() == Some(crate::pickers::Kind::Project) {
            return self.picker_choose_project(crate::pickers::ADD_PROJECT_KEY, tx);
        }
        open_quick_open(self, tx);
    }

    pub fn open_file_search(&mut self, tx: &mut Tx) { open_file_search(self, tx); }
    pub fn open_archived_search(&mut self, tx: &mut Tx) { open_archived_search(self, tx); }
    pub fn close_switcher(&mut self, restore: bool) { close(self, restore); }
    pub fn switcher_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool { key(self, ev, tx) }
    pub(crate) fn switcher_restore_replied(&mut self, id: String, ok: bool, why: &str, tx: &mut Tx) { restore_replied(self, id, ok, why, tx); }
    pub fn poll_switcher(&mut self, tx: &mut Tx, local_answers: bool) -> bool { poll(self, tx, local_answers) }
    pub(crate) fn poll_session_search(&mut self, now: f64, tx: &mut Tx) -> bool { poll_session_search(self, now, tx) }
    pub(crate) fn rest_session_search(&mut self) { rest_session_search(self); }
    pub(crate) fn find_sessions(&self, scope: Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> { find_sessions(self, scope, q, limit) }
    pub(crate) fn search_session(&self, id: &str) -> Option<&SessionInfo> { search_session(self, id) }
    pub(crate) fn session_search_building(&self) -> bool { session_search_building(self) }
    pub(crate) fn merged_roots<'a>(&'a self, extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> { merged_roots_for(self, extra) }
    pub(crate) fn project_label(&self, s: &SessionInfo) -> String { project_label(self, s) }
}

/// Kernel feature registration for the command/file/session palette and project switcher.
pub struct SwitcherFeature;

impl Feature<App> for SwitcherFeature {
    fn id(&self) -> &'static str {
        "feature.switcher"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.add_command(
            CommandEntry::<App>::from_key(
                "select-project",
                opencode_i18n::key!("session.new.project.search"),
                crate::commands::order::SELECT_PROJECT,
                |s, tx| s.toggle_project_switcher(tx),
            )
            .bind_id(Bind::SelectProject.id()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "sessions",
                opencode_i18n::key!("command.session.search"),
                crate::commands::order::SESSIONS,
                |s, tx| s.open_session_search(tx),
            )
            .bind_id(Bind::SessionSearch.id()),
        );
        // Beyond Desktop, which shows archived sessions only typed into a session search or in
        // the Inbox's Archived section: the archived ones alone, newest first, each restored as
        // it's picked (`SwitcherMode::Archived`).
        builder.add_command(CommandEntry::<App>::from_key(
            crate::switcher::ARCHIVED_SEARCH_ID,
            opencode_i18n::key!("rune.command.session.archived"),
            crate::commands::order::SESSIONS_ARCHIVED,
            |s, tx| s.open_archived_search(tx),
        ));
        // `quick.open` (`titlebar.tsx`): the session search with recent projects ahead.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "quick.open",
                opencode_i18n::key!("command.quickOpen"),
                crate::commands::order::QUICK_OPEN,
                |s, tx| s.open_quick_open(tx),
            )
            .bind_id(Bind::QuickOpen.id()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                crate::commands::SEARCH,
                opencode_i18n::key!("command.commands.search"),
                crate::commands::order::COMMANDS,
                |s, tx| s.open_command_search(tx),
            )
            .bind_id(Bind::CommandSearch.id()),
        );
        // Desktop's `file.open` (`use-session-commands.tsx:551-558`): Ctrl+P's search, as `/open`.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "file.open",
                opencode_i18n::key!("command.file.open"),
                crate::commands::order::FILE_OPEN,
                |s, tx| s.open_file_search(tx),
            )
            .describe(opencode_i18n::key!("palette.search.placeholder"))
            .bind_id(Bind::FileOpen.id())
            .slash("open")
            .when(App::in_root_session),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::SWITCHER, |s, cx| {
                    if s.kernel.slots.get(&SWITCHER).is_open() {
                        let p = &crate::palette::pal(s.dark(cx));
                        view(s, p, cx).into()
                    } else {
                        Vec::new()
                    }
                })
                .with_key(|s, ev, tx| s.switcher_key(ev, tx))
                .with_dismiss(|s, tx| {
                    tx.instant();
                    close_with_tx(s, true, tx);
                }),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(PROJECT_OVERLAY_ID)
                .with_render(crate::overlays::layer::SWITCHER, |s, cx| {
                    if s.kernel.slots.get(&crate::project_switcher::PROJECT_SWITCHER).is_open() {
                        let p = &crate::palette::pal(s.dark(cx));
                        project::view(s, p, cx).into()
                    } else {
                        Vec::new()
                    }
                })
                .above(OVERLAY_ID)
                .with_key(|s, ev, tx| s.project_switcher_key(ev, tx))
                // Visually above `switcher`, runs after `switcher` so global palette/search chords
                // (`Cmd+K`, `Cmd+P`, `Cmd+Shift+F`) still switch out of the project switcher.
                .after_key(OVERLAY_ID)
                .with_dismiss(|s, tx| {
                    tx.instant();
                    project::close_with_tx(s, true, tx);
                }),
        );
        builder.add_setup("switcher.waker", |s, w| {
            s.kernel.slots.get_mut(&SWITCHER).set_waker(w.clone());
            s.session_search.set_waker(w);
        });
        builder.add_rest("switcher.rest_search", |s, _| s.rest_session_search());
        builder.register_slot(&SWITCHER);
        builder.register_slot(&PALETTE_COMMANDS_CACHE);
        builder.register_slot(&REMOTE_SEEDS_CACHE);
        builder.register_slot(&crate::project_switcher::PROJECT_SWITCHER);
        // Precaution: reads listed server projects/worktrees; `projects.home` can open a project dir.
        builder
            .schedule(crate::tick::stage::INGEST_SERVERS, "project_switcher.poll", |s, _, _| {
                crate::project_switcher::poll(s)
            })
            .after("projects.home");
        // Ingest local answers before settling the list: its rows, highlight and empty state must
        // all see the same sources. Previously a full-text landing changed the rows after this poll.
        // Known: `poll_fulltext` reads `home_search` updated by `workspace_tools.home_search`.
        builder
            .schedule(crate::tick::stage::DERIVE_SEARCH, "switcher.poll", |s, now, tx| {
                let local_answers = s.poll_session_search(now, tx) | s.poll_fulltext();
                s.poll_switcher(tx, local_answers)
            })
            .after("workspace_tools.home_search");
    }
}
