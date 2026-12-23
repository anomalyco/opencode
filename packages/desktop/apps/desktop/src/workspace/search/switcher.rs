//! Desktop host adapter for `opencode-feature-switcher` (`features/switcher`).
//!
//! The `SwitcherHost` adapter, palette UI, polling, and `SessionSearch` index builder sit behind
//! `#[rune::split("switcher")]` in [`super::split`]. `SWITCHER` and `PROJECT_SWITCHER` remain
//! registered in `StateSlots` for existing direct `StateSlots::get` readers across `apps/desktop`,
//! while `PALETTE_COMMANDS_CACHE` and `REMOTE_SEEDS_CACHE` are inserted lazily when the chunk loads.

mod remote_seeds;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_switcher::{RemoteSeed, dialog, servers};
pub use opencode_feature_switcher::{
    ARCHIVED_SEARCH_ID, OVERLAY_ID, PROJECT_OVERLAY_ID, SwitcherMode, SwitcherPhase, encode,
    parse_session_id, search_index, snippet_line_parts,
};

use std::cell::RefCell;
#[cfg(not(all(not(target_arch = "wasm32"), feature = "stories")))]
use opencode_feature_switcher::RemoteSeed;
use opencode_feature_switcher::{
    FullTextRow, PaletteCommand, PaletteSetting, ProjectSwitcherHost, Scope, SessionMarks,
    SessionSearch, SharedRemoteSeed, Switcher, SwitcherHost, SwitcherPalette, merge_restore_origin,
};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::{El, KeyEvent, Tracked, Tx, Waker};
use session_view::palette::Pal;

use crate::keymap::Bind;
use crate::pickers::PickerHost as _;
use super::split::{self, SWITCHER_SPLIT, Target};
use crate::{App, Route};

pub(crate) static SWITCHER: Slot<Switcher> = Slot::new();

pub(super) fn init_caches(s: &mut App) {
    if s.kernel.slots.try_untracked(&PALETTE_COMMANDS_CACHE).is_none() {
        s.kernel.slots.insert(&PALETTE_COMMANDS_CACHE, PaletteCommandsCache::default());
    }
    if s.kernel.slots.try_untracked(&remote_seeds::REMOTE_SEEDS_CACHE).is_none() {
        s.kernel.slots.insert(&remote_seeds::REMOTE_SEEDS_CACHE, remote_seeds::RemoteSeedsCache::default());
    }
}
static PALETTE_COMMANDS_CACHE: Slot<PaletteCommandsCache> = Slot::new();

/// Exact O(1) stamp covering built-in and static/dormant plugin inputs of [`App::palette_commands`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PaletteCommandStamp {
    route: u64, tabs: u64, settings: u64, layout: u64, running: u64, stops: u64,
    queue_starts: u64, inboxes: u64, background: u64, pickers_prefs_hash: u64,
    checkout: u64, plugins_hash: u64, keymap: u64,
    sessions: (u64, u64), projects: (u64, u64), source: (u64, u64),
    active_transcript: (u64, u64), reduced_motion: (u64, u64), pickers_catalog: (u64, u64),
    slots: [u64; 10],
    locale: &'static str,
    flags: u8,
}

const MAX_PALETTE_SETTINGS_QUERIES: usize = 16;

/// Exact O(1) stamp covering non-entity, non-shortcut inputs read by `settings::search::palette_settings`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PaletteSettingsStamp {
    settings: u64, updater: u64, source: (u64, u64), slots: (u64, u64),
    plugins: (u64, u64, u64), servers: (u64, u64, u64), locale: &'static str, flags: u8,
}

#[derive(Default)]
struct PaletteSettingsCache {
    stamp: Option<PaletteSettingsStamp>,
    queries: Vec<(String, Vec<PaletteSetting>)>,
}

impl PaletteSettingsCache {
    fn lookup(&self, stamp: &PaletteSettingsStamp, query: &str) -> Option<Vec<PaletteSetting>> {
        if self.stamp.as_ref() != Some(stamp) { return None; }
        self.queries.iter().find(|(q, _)| q.as_str() == query).map(|(_, rows)| rows.clone())
    }

    fn insert(&mut self, stamp: PaletteSettingsStamp, query: &str, rows: Vec<PaletteSetting>) {
        if self.stamp != Some(stamp) {
            self.stamp = Some(stamp);
            self.queries.clear();
        } else if let Some((_, slot)) = self.queries.iter_mut().find(|(q, _)| q.as_str() == query) {
            *slot = rows;
            return;
        } else if self.queries.len() >= MAX_PALETTE_SETTINGS_QUERIES {
            self.queries.remove(0);
        }
        self.queries.push((query.to_owned(), rows));
    }

    fn clear(&mut self) { self.stamp = None; self.queries.clear(); self.queries.shrink_to_fit(); }
}

struct CachedCommands {
    stamp: PaletteCommandStamp, plugin_deps: u64, plugin_sig: u64,
    builtins: Vec<(i64, PaletteCommand)>, merged: Arc<[PaletteCommand]>,
}

#[derive(Default)]
struct PaletteCommandsCache {
    entry: RefCell<Option<CachedCommands>>,
    settings: RefCell<PaletteSettingsCache>,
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
        Tracked::version(&app.plugins), crate::plugin_host::epoch(), crate::plugin_host::contrib::epoch(),
        crate::plugin_host::services::store::generation(), crate::plugin_host::console::version(),
        crate::updater::revision_untracked(app), crate::servers::version(), crate::servers::runtime::version(),
        crate::servers::health::version(), Tracked::version(&app.workspace_panes.browser), Tracked::version(&app.diag.debug),
    ).hash(&mut pl_h);
    for (i, p) in Tracked::untracked(&app.plugins).running() {
        if !p.half.contribs.borrow().commands.is_empty() {
            (i, p.half.surface_version(p.adopted_script())).hash(&mut pl_h);
        }
    }
    let active_id = app.active_session_id();
    let active_transcript = active_id
        .map_or((0, 0), |id| (Tracked::id(&app.transcripts), app.own_transcript_summary_version(id)));
    // `session.retry.scheduled` is invariant in `own_transcript_summary_version`, yet `background::blocking` checks `Assistant::retry()`.
    let active_retrying = active_id.is_some_and(|id| {
        app.session_executing(id) && Tracked::untracked(&app.transcripts).get(id)
            .is_some_and(|t| session_view::run_state::open_retry(t, app.session(id).and_then(SessionInfo::revert)).is_some())
    });
    let open_root_exporting = app
        .open_root_session()
        .is_some_and(|id| app.exporting(crate::servers::runtime::active(app), &id));
    let flags = u8::from(Tracked::untracked(&app.window).is_settings())
        | (u8::from(app.narrow()) << 1)
        | (u8::from(open_root_exporting) << 2)
        | (u8::from(crate::plugin_host::services::diag::memory_log_active()) << 3)
        | (u8::from(active_retrying) << 4);
    PaletteCommandStamp {
        route: Tracked::version(&app.route), tabs: Tracked::version(&app.tabs),
        settings: Tracked::version(&app.settings), layout: Tracked::version(&app.layout),
        running: Tracked::version(&app.running), stops: Tracked::version(&app.stops),
        queue_starts: Tracked::version(&app.queue.starts), inboxes: Tracked::version(&app.inboxes),
        background: Tracked::version(&app.appearance_state.background),
        pickers_prefs_hash: pk_h.finish(), checkout: app.checkout.version(),
        plugins_hash: pl_h.finish(), keymap: crate::keymap::overrides::version(),
        sessions: crate::session_viewed::sessions_version_excluding_viewed(app),
        projects: app.projects_version(), source: (Tracked::id(&app.source), Tracked::version(&app.source)),
        active_transcript,
        reduced_motion: (Tracked::version(&app.appearance_state.reduced_motion), Tracked::version(&app.appearance_state.motion)),
        pickers_catalog: (Tracked::id(&app.composer_ext.pickers.catalog), Tracked::version(&app.composer_ext.pickers.catalog)),
        slots: [
            slot_ver(app, &crate::add_menu::ADD_MENU), slot_ver(app, &crate::new_worktree::NEW_WORKTREE),
            slot_ver(app, &crate::panels::SIDE), slot_ver(app, &crate::settings::SETTINGS_SCREEN),
            slot_ver(app, &crate::session::meta::flags::FLAGS), slot_ver(app, &crate::egg::EGG),
            slot_ver(app, &crate::files::FILES), slot_ver(app, &crate::rewind::REWIND),
            slot_ver(app, &crate::terminal::TERMINAL), slot_ver(app, &crate::review::REVIEW),
        ],
        locale: opencode_i18n::locale().id(), flags,
    }
}

fn palette_settings_stamp(app: &App) -> PaletteSettingsStamp {
    let flags = u8::from(app.narrow()) | (u8::from(app.live() && crate::servers::local_server_disabled()) << 1);
    PaletteSettingsStamp {
        settings: Tracked::version(&app.settings), updater: crate::updater::revision_untracked(app),
        source: (Tracked::id(&app.source), Tracked::version(&app.source)),
        slots: (slot_ver(app, &crate::settings::SETTINGS_PAGES), slot_ver(app, &crate::session::meta::flags::FLAGS)),
        plugins: (Tracked::version(&app.plugins), crate::plugin_host::epoch(), crate::plugin_host::contrib::epoch()),
        servers: (crate::servers::version(), crate::servers::runtime::version(), crate::servers::health::version()),
        locale: opencode_i18n::locale().id(), flags,
    }
}

/// Stamps every running plugin command's recorded `cx::answer` dependencies (e.g. `Dep::TimelineTurns`).
fn plugin_command_deps(app: &App) -> u64 {
    let plugins = Tracked::untracked(&app.plugins);
    let answers = plugins.command_answers.borrow();
    let (mut h, mut key) = (DefaultHasher::new(), String::new());
    for (i, p) in plugins.running() {
        let Some(script) = p.adopted_script() else { continue };
        let (cmds, entered) = (p.half.contribs.borrow(), script.is_entered());
        for c in &cmds.commands {
            for name in ["enabled", "hidden"] {
                if c.f(name).is_none() { continue; }
                if entered { (i, c.key, name, 2u8).hash(&mut h); continue; }
                key.clear(); key.push_str("command:"); key.push_str(c.key); key.push(':'); key.push_str(name);
                match answers.get(&key) {
                    Some(a) => (i, c.key, name, 1u8, crate::plugin_host::cx::stamp(app, a.reads())).hash(&mut h),
                    None => (i, c.key, name, 0u8).hash(&mut h),
                }
            }
        }
    }
    h.finish()
}

fn build_builtin_commands(app: &App) -> Vec<(i64, PaletteCommand)> {
    let mut out: Vec<(i64, usize, PaletteCommand)> = app.kernel.commands.iter_with_keybinds()
        .filter(|(c, _)| !c.hidden && c.is_enabled(app)).enumerate().map(|(seq, (c, kb))| {
            let hint = c.bind_id.and_then(Bind::by_id);
            let chord = hint.is_none().then(|| crate::keymap::overrides::command(c.id).map_or_else(
                || kb.and_then(|k| k.chords().first().copied()), |k| k.chords().first().copied(),
            )).flatten();
            (i64::from(c.order), seq, PaletteCommand {
                id: c.id, title: c.title_for(app).into(),
                description: c.description_text().unwrap_or("").into(), hint, chord, featured: false,
            })
        }).collect();
    out.sort_unstable_by_key(|(order, seq, _)| (*order, *seq));
    out.into_iter().map(|(order, _, cmd)| (order, cmd)).collect()
}

fn build_plugin_commands(app: &App) -> (u64, Vec<(i64, PaletteCommand)>) {
    let (mut h, mut out) = (DefaultHasher::new(), Vec::new());
    for (order, c) in crate::plugin_host::commands(app, true) {
        if c.hidden { continue; }
        let ord = order.unwrap_or(i64::MAX);
        let chord = c.keys.is_none().then(|| c.effective_chord()).flatten();
        (ord, c.id, c.title, c.description, c.keys, chord, c.featured).hash(&mut h);
        out.push((ord, PaletteCommand {
            id: c.id, title: c.title.into(), description: c.description.into(), hint: c.keys, chord, featured: c.featured,
        }));
    }
    (h.finish(), out)
}

fn merge_palette_commands(builtins: &[(i64, PaletteCommand)], plugins: Vec<(i64, PaletteCommand)>) -> Arc<[PaletteCommand]> {
    if plugins.is_empty() { return builtins.iter().map(|(_, c)| c.clone()).collect(); }
    let mut all: Vec<(i64, bool, usize, PaletteCommand)> = Vec::with_capacity(builtins.len() + plugins.len());
    all.extend(builtins.iter().enumerate().map(|(s, (o, c))| (*o, false, s, c.clone())));
    all.extend(plugins.into_iter().enumerate().map(|(s, (o, c))| (o, true, s, c)));
    all.sort_unstable_by_key(|(o, p, s, _)| (*o, *p, *s));
    all.into_iter().map(|(_, _, _, c)| c).collect()
}

fn resolve_palette_commands(app: &App) -> (PaletteCommandStamp, u64, Arc<[PaletteCommand]>) {
    let (stamp, plugin_deps) = (palette_command_stamp(app), plugin_command_deps(app));
    let Some(cache) = app.kernel.slots.try_untracked(&PALETTE_COMMANDS_CACHE) else {
        let (builtins, (sig, plugins)) = (build_builtin_commands(app), build_plugin_commands(app));
        return (stamp, sig, merge_palette_commands(&builtins, plugins));
    };
    let hit = cache.entry.borrow().as_ref().and_then(|e| {
        (e.stamp == stamp && e.plugin_deps == plugin_deps).then(|| (e.plugin_sig, Arc::clone(&e.merged)))
    });
    if let Some((sig, merged)) = hit { return (stamp, sig, merged); }
    let (sig, plugins) = build_plugin_commands(app);
    let next_deps = plugin_command_deps(app);
    let same = cache.entry.borrow_mut().as_mut().filter(|e| e.stamp == stamp && e.plugin_sig == sig).map(|e| {
        e.plugin_deps = next_deps;
        Arc::clone(&e.merged)
    });
    if let Some(merged) = same { return (stamp, sig, merged); }
    let prev = cache.entry.borrow_mut().take_if(|e| e.stamp == stamp).map(|e| e.builtins);
    let builtins = prev.unwrap_or_else(|| build_builtin_commands(app));
    let merged = merge_palette_commands(&builtins, plugins);
    *cache.entry.borrow_mut() = Some(CachedCommands { stamp, plugin_deps: next_deps, plugin_sig: sig, builtins, merged: Arc::clone(&merged) });
    (stamp, sig, merged)
}

/// Whether any session-search surface in this window is open or active (untracked read for quiet
/// periodic memory maintenance; mirrors `search_index::is_wanted`).
pub(crate) fn is_search_open(s: &App) -> bool {
    let palette = s
        .kernel
        .slots
        .try_untracked(&SWITCHER)
        .is_some_and(|sw| sw.is_open() && sw.mode != SwitcherMode::Commands && !sw.is_command_mode(s.settings.unified_search()));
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
        let (id, ver) = crate::session_viewed::sessions_version_excluding_viewed(self);
        (id, ver.wrapping_add(Tracked::version(&self.recent_page)))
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

    fn unified_search(&self) -> bool {
        self.settings.unified_search()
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

    fn shared_remote_server_seeds(&mut self, archived: bool, include_used_projects: bool) -> Vec<SharedRemoteSeed> {
        remote_seeds::collect(self, archived, include_used_projects, None)
    }

    fn recent_remote_server_seeds(&mut self, archived: bool, include_used_projects: bool, limit: usize) -> Vec<SharedRemoteSeed> {
        remote_seeds::collect(self, archived, include_used_projects, Some(limit))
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

    fn palette_commands(&self) -> Vec<PaletteCommand> { self.palette_commands_arc().to_vec() }

    fn palette_commands_arc(&self) -> Arc<[PaletteCommand]> { resolve_palette_commands(self).2 }

    fn palette_data_rev(&self) -> Option<u64> {
        let ft_rev = self.kernel.slots.try_untracked(&crate::fulltext::FULLTEXT)
            .map_or(0, |ft| ft.displayed_rev(crate::fulltext::Surface::Palette));
        let (cmd_stamp, plugin_sig, _) = resolve_palette_commands(self);
        let mut h = DefaultHasher::new();
        (
            cmd_stamp, plugin_sig, Tracked::version(&self.project_state.used), Tracked::version(&self.project_state.closed),
            ft_rev, slot_ver(self, &crate::settings::SETTINGS_PAGES), Tracked::version(&self.fixture_run.fixture),
        ).hash(&mut h);
        Some(h.finish())
    }

    fn palette_settings(&self, query: &str) -> Vec<PaletteSetting> {
        let trimmed = query.trim();
        if trimmed.is_empty() { return Vec::new(); }
        let stamp = palette_settings_stamp(self);
        let build = || {
            crate::settings::search::palette_settings(self, trimmed)
                .into_iter()
                .map(|e| PaletteSetting { id: e.id, title: e.title, where_: e.where_ })
                .collect::<Vec<_>>()
        };
        let Some(cache) = self.kernel.slots.try_untracked(&PALETTE_COMMANDS_CACHE) else { return build() };
        let hit = cache.settings.borrow().lookup(&stamp, trimmed);
        if let Some(hit) = hit { return hit; }
        let built = build();
        cache.settings.borrow_mut().insert(stamp, trimmed, built.clone());
        built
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
        // Queue dormant plugins whose `enabled`/`hidden` callbacks are not evaluated natively so
        // opening the palette never starts a plugin VM synchronously inside `input.on_key`.
        crate::plugin_host::dormant::want_kind(self, "commands", &["enabled", "hidden"]);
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
        if let Some(cache) = self.kernel.slots.try_untracked(&PALETTE_COMMANDS_CACHE) { cache.settings.borrow_mut().clear(); }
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
        use crate::session_menu::preferences as prefs;
        let _ = self.kernel.slots.get(&crate::session_menu::MENUS);
        prefs::has_hidden()
            && (prefs::hidden(server, id)
                || prefs::hidden_until(server, id)
                    .is_some_and(|until| until > self.now_minute_ms())
                || prefs::hidden_at(server, id).is_some())
    }

    fn unhide_session(&mut self, server: &ServerKey, id: &str) {
        crate::shell::navigation::hide::unhide(self, server, id);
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
    pub fn open_switcher(&mut self) { split::open_now(self, Target::Switcher); }

    pub fn open_session_search(&mut self, tx: &mut Tx) { split::open_mode(self, SwitcherMode::Sessions, tx); }

    /// What the sidebar's and titlebar's search entry says: "Search" when it opens the unified
    /// Search dialog (Experimental › Unified search), "Search sessions" otherwise.
    pub fn search_label(&self) -> &'static str {
        if self.settings.unified_search() { opencode_i18n::t!("common.search.placeholder") } else { opencode_i18n::t!("command.session.search") }
    }

    pub fn open_command_search(&mut self, tx: &mut Tx) { split::open_mode(self, SwitcherMode::Commands, tx); }

    /// ⌘O: Quick Open, except in the draft's project picker, whose Add project row keeps it
    /// (the window's shortcuts run before the picker's keys).
    pub fn open_quick_open(&mut self, tx: &mut Tx) {
        if self.pickers().open() == Some(crate::pickers::Kind::Project) {
            return self.picker_choose_project(crate::pickers::ADD_PROJECT_KEY, tx);
        }
        split::open_mode(self, SwitcherMode::QuickOpen, tx);
    }

    pub fn open_file_search(&mut self, tx: &mut Tx) {
        if self.settings.unified_search() {
            if self.active_session_id().is_some() {
                self.close_switcher(false);
                self.run_command("file.browse", tx);
            }
            return;
        }
        split::open_mode(self, SwitcherMode::All, tx);
    }
    pub fn open_archived_search(&mut self, tx: &mut Tx) { split::open_mode(self, SwitcherMode::Archived, tx); }
    pub fn close_switcher(&mut self, restore: bool) { split::close(self, restore, Target::Switcher); }
    pub fn switcher_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool { split::key(self, ev, tx, Target::Switcher) }
    pub(crate) fn switcher_restore_replied(&mut self, id: String, ok: bool, why: &str, tx: &mut Tx) { split::switcher_restore_replied(self, id, ok, why, tx); }
    pub fn poll_switcher(&mut self, tx: &mut Tx, local_answers: bool) -> bool { split::poll_switcher(self, tx, local_answers) }
    pub(crate) fn poll_session_search(&mut self, now: f64, tx: &mut Tx) -> bool { split::poll_session_search(self, now, tx) }
    pub(crate) fn rest_session_search(&mut self) { split::rest_session_search(self); }
    pub(crate) fn find_sessions(&self, scope: Scope, q: &str, limit: usize) -> Vec<(i32, i64, Box<str>)> { split::find_sessions(self, scope, q, limit) }
    pub(crate) fn search_session(&self, id: &str) -> Option<&SessionInfo> { App::session(self, id).filter(|s| s.parent.is_none()) }
    pub(crate) fn session_search_building(&self) -> bool { split::session_search_building(self) }

    /// Inlined from `opencode_feature_switcher::entries::merged_roots_by` so Home's Frame-0 root
    /// list stays synchronous without referencing `<App as SwitcherHost>`'s vtable in `main.wasm`.
    pub(crate) fn merged_roots<'a>(&'a self, extra: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
        let sessions = &*self.sessions;
        let cap = sessions.iter().filter(|s| s.parent.is_none()).count().saturating_add(extra.len());
        let mut by_id: HashMap<&'a str, &'a SessionInfo> = HashMap::with_capacity(cap);
        for s in sessions.iter().filter(|s| s.parent.is_none()).chain(extra) {
            if by_id.get(s.id.as_str()).is_none_or(|old| s.updated > old.updated) {
                by_id.insert(s.id.as_str(), s);
            }
        }
        let recent = &*self.recent_page;
        let mut all: Vec<(i64, &'a SessionInfo)> = by_id.into_values().map(|s| (recent.active_ms(s), s)).collect();
        all.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.encode_utf16().cmp(b.1.id.encode_utf16())));
        all.into_iter().map(|(_, s)| s).collect()
    }

    pub(crate) fn project_label(&self, s: &SessionInfo) -> String {
        App::project_for_session(self, s).map_or_else(|| opencode_kit::path::basename(&s.directory).to_owned(), |p| p.name.clone())
    }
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
                .with_is_open(|s| split::is_open(s, Target::Switcher))
                .with_render(crate::overlays::layer::SWITCHER, |s, cx| split::render(s, cx, Target::Switcher))
                .with_key(|s, ev, tx| s.switcher_key(ev, tx))
                .with_dismiss(|s, tx| split::dismiss(s, tx, Target::Switcher)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(PROJECT_OVERLAY_ID)
                .with_is_open(|s| split::is_open(s, Target::Project))
                .with_render(crate::overlays::layer::SWITCHER, |s, cx| split::render(s, cx, Target::Project))
                .above(OVERLAY_ID)
                .with_key(|s, ev, tx| s.project_switcher_key(ev, tx))
                // Visually above `switcher`, runs after `switcher` so global palette/search chords
                // (`Cmd+K`, `Cmd+P`, `Cmd+Shift+F`) still switch out of the project switcher.
                .after_key(OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss(s, tx, Target::Project)),
        );
        builder.add_setup("switcher.waker", |s, w| {
            split::setup_waker(s, w.clone());
            s.session_search.set_waker(w);
        });
        builder.add_rest("switcher.rest_search", |s, _| s.rest_session_search());
        builder.register_slot(&SWITCHER_SPLIT);
        builder.register_slot(&SWITCHER);
        builder.register_slot(&crate::project_switcher::PROJECT_SWITCHER);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            builder.register_slot(&PALETTE_COMMANDS_CACHE);
            builder.register_slot(&remote_seeds::REMOTE_SEEDS_CACHE);
        }
        // Precaution: reads listed server projects/worktrees; `projects.home` can open a project dir.
        builder
            .schedule(crate::tick::stage::INGEST_SERVERS, "project_switcher.poll", |s, _, _| {
                split::poll_project_switcher(s)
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
