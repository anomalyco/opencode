//! The host signals that follow app state rather than an event: `Sessions.Changed`,
//! `Sessions.RoutedChanged`, `Models.Changed`, `Theme.Changed`, `I18n.Changed`,
//! `App.LocaleChanged`, `Server.Connected`, `Servers.Changed`, each store's, contract's and
//! editor's `Changed`, an editor's `FocusChanged`, and `Browser.Changed`. Each poll compares what a signal follows with what it last saw and fires on a
//! change; a plugin that made none of them costs one map lookup.

mod dispatch;

pub use dispatch::{baseline, fire_watched, sync_editor_watches};

#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
#[cfg(feature = "perf-monitor")]
use std::sync::Arc;

use opencode_kit::model::SharedStr;
use rune_psychoscript::Data;
use rustc_hash::{FxHashMap, FxHashSet};

use super::session::Stamp;
use super::store::{contract_generation, store_version};
use super::{map, session_version};
use crate::App;

fn hash(v: impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[inline]
fn fx_hash64(s: &str) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    s.hash(&mut h);
    h.finish()
}

/// Maximum per-server sweep entries retained in LRU order (matches `Catalog::MAX_SERVERS`).
const MAX_SWEEP_SERVERS: usize = 8;

/// Maximum retained structural bytes across all cached per-server sweeps before evicting the
/// least-recently-used server entry (always retaining the active MRU server).
const MAX_SWEEP_BYTES: usize = 8 * 1024 * 1024;

/// Index of `Stamp::of(&app.context_windows)` inside [`SessionInputs::shared`].
const SHARED_CONTEXT_WINDOWS: usize = 4;

/// Order-sensitive SplitMix64 row digest so single-row incremental updates maintain `list_hash`
/// in O(1) via XOR delta with bit-for-bit parity against full rebuilds.
#[inline]
fn mix_row_hash(idx: usize, v: u64) -> u64 {
    let mut x = v ^ (idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn list_hash_seed(len: usize) -> u64 {
    (len as u64).wrapping_mul(0x517c_c1b7_2722_0a95)
}

#[cfg(feature = "perf-monitor")]
fn arc_str_bytes(s: &Arc<str>, seen_bytes: &mut HashSet<usize>) -> usize {
    if !s.is_empty() && seen_bytes.insert(Arc::as_ptr(s).cast::<()>().addr()) {
        s.len()
    } else {
        0
    }
}

struct ServerSweepEntry {
    server: opencode_kit::servers::ServerKey,
    inputs: SessionInputs,
    /// `(fx_hash64(session_id), row_version)` aligned 1:1 with `app.sessions`.
    rows: Vec<(u64, u64)>,
    /// Sessions on `server` that currently hold an entry in `app.context_windows`.
    open_windows: FxHashSet<SharedStr>,
    unique_ids: bool,
    list_hash: u64,
}

impl ServerSweepEntry {
    fn new(inputs: &SessionInputs) -> Self {
        Self {
            server: inputs.server.clone(),
            inputs: inputs.clone(),
            rows: Vec::new(),
            open_windows: FxHashSet::default(),
            unique_ids: false,
            list_hash: 0,
        }
    }

    fn reset(&mut self, inputs: &SessionInputs) {
        self.server = inputs.server.clone();
        self.inputs = inputs.clone();
        self.rows.clear();
        self.open_windows.clear();
        self.unique_ids = false;
        self.list_hash = 0;
    }

    fn approx_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.rows.capacity().saturating_mul(size_of::<(u64, u64)>()))
            .saturating_add(
                self.open_windows
                    .capacity()
                    .saturating_mul(size_of::<SharedStr>().saturating_add(1)),
            )
    }
}

/// Cached per-window bulk `Sessions.Changed` / `Dep::Sessions` version sweep (bounded LRU
/// across up to 8 servers and `MAX_SWEEP_BYTES` so cross-server tab switches and parked-server
/// polls stay warm without unbounded growth).
#[derive(Default)]
pub(crate) struct CachedSessionSweep {
    /// Most recently used server entry at the tail (`back`).
    entries: VecDeque<ServerSweepEntry>,
}

impl CachedSessionSweep {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        ROUTED_PAYLOAD_CACHE.with_borrow_mut(|slot| *slot = None);
        ROUTE_CACHE.with_borrow_mut(|slot| *slot = None);
        KEY_BUF.with_borrow_mut(|buf| { buf.clear(); buf.shrink_to_fit(); });
    }

    fn enforce_byte_cap(&mut self) {
        let mut total: usize = self.entries.iter().map(ServerSweepEntry::approx_bytes).sum();
        while self.entries.len() > 1 && total > MAX_SWEEP_BYTES {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            total = total.saturating_sub(evicted.approx_bytes());
        }
    }

    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self.entries.capacity().saturating_mul(size_of::<ServerSweepEntry>());
        for entry in &self.entries {
            total = total
                .saturating_add(arc_str_bytes(&entry.server.0, seen_bytes))
                .saturating_add(arc_str_bytes(&entry.inputs.server.0, seen_bytes))
                .saturating_add(entry.rows.capacity().saturating_mul(size_of::<(u64, u64)>()))
                .saturating_add(
                    entry
                        .open_windows
                        .capacity()
                        .saturating_mul(size_of::<SharedStr>().saturating_add(1)),
                );
            for id in &entry.open_windows {
                total = total.saturating_add(id.heap_bytes(seen_bytes));
            }
        }
        total
    }
}

/// Inputs of `session_version`. A change outside the transcript can affect several rows
/// (in particular a running child's ancestors or its family's cost). Cell identity matters
/// as well as version: checking out a server swaps its cells into the window.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionInputs {
    server: opencode_kit::servers::ServerKey,
    shared: [Stamp; 10],
    sandboxes_ver: u64,
    session_signal: (u64, u64),
    transcript: Stamp,
}

impl SessionInputs {
    fn read(app: &App) -> Self {
        let slots = &app.kernel.slots;
        let transcript = Stamp::of(&app.transcripts);
        let (sessions_id, sessions_ver) = crate::session_viewed::sessions_version_excluding_viewed(app);
        Self {
            // Polling a parked server checks out and restores these cells within one turn.
            server: crate::servers::runtime::active(app).clone(),
            shared: [
                Stamp(sessions_id, sessions_ver),
                { let (id, ver) = crate::session_cost::projects_structural_version(app); Stamp(id, ver) },
                Stamp::of(&app.running),
                Stamp::of(&app.inboxes),
                Stamp::of(&app.context_windows),
                Stamp::of(&app.requests),
                Stamp::of(&app.pending),
                Stamp::of(&app.settings),
                Stamp(slots.cell_id(&crate::permission::PERMISSION_SENT), slots.version(&crate::permission::PERMISSION_SENT)),
                Stamp(slots.cell_id(&crate::new_worktree::NEW_WORKTREE), slots.version(&crate::new_worktree::NEW_WORKTREE)),
            ],
            sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
            session_signal: app.transcript_edits.session_signal_version(transcript.0, transcript.1),
            transcript,
        }
    }

    /// Effective equality for `Sessions.Changed` / `Dep::Sessions`: ignores raw `transcript`
    /// version advances while `session_signal` is unchanged (pure intra-step streaming deltas).
    fn same_effective(&self, other: &Self) -> bool {
        self.server == other.server
            && self.shared == other.shared
            && self.sandboxes_ver == other.sandboxes_ver
            && self.session_signal == other.session_signal
    }

    /// True when every shared input except `app.context_windows` matches `other`.
    fn same_shared_except_context_windows(&self, other: &Self) -> bool {
        self.shared[..SHARED_CONTEXT_WINDOWS] == other.shared[..SHARED_CONTEXT_WINDOWS]
            && self.shared[SHARED_CONTEXT_WINDOWS + 1..] == other.shared[SHARED_CONTEXT_WINDOWS + 1..]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RoutedVersionKey {
    route: Stamp,
    lineage: (u64, u64),
}

struct CachedRoutedPayload {
    route: Stamp,
    inputs: SessionInputs,
    payload: Data,
}

thread_local! {
    /// Per-poll UI-thread memo for `Sessions.RoutedChanged` version across all running VMs.
    static ROUTED_VERSION_CACHE: std::cell::Cell<Option<(RoutedVersionKey, u64)>> =
        const { std::cell::Cell::new(None) };
    /// Per-poll UI-thread memo for `Sessions.RoutedChanged` payload so `session_data(app, id)`
    /// is built once per route change rather than once per subscribed plugin VM.
    static ROUTED_PAYLOAD_CACHE: std::cell::RefCell<Option<CachedRoutedPayload>> = const { std::cell::RefCell::new(None) };
    static ROUTE_CACHE: std::cell::RefCell<Option<CachedRoute>> = const { std::cell::RefCell::new(None) };
    static KEY_BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

#[derive(PartialEq, Eq)]
enum RouteDetail {
    Settings(Option<Stamp>),
    Automations,
    Home(Option<Stamp>, Stamp, Stamp, Stamp, u64),
    Draft(bool, Stamp, Stamp, u64),
    Session(bool, (u64, u64), Stamp, u64),
}
#[derive(PartialEq, Eq)]
struct RouteStamp { route: Stamp, server: opencode_kit::servers::ServerKey, detail: RouteDetail }
struct CachedRoute { stamp: RouteStamp, hash: Option<u64>, payload: Option<Data> }

fn route_stamp(app: &App) -> RouteStamp {
    let slots = &app.kernel.slots;
    let detail = if app.settings_open() {
        RouteDetail::Settings(slots.try_tracked(&crate::settings::SETTINGS_PAGES).map(Stamp::of))
    } else {
        match &*app.route {
            crate::Route::Automations => RouteDetail::Automations,
            crate::Route::Home => RouteDetail::Home(slots.try_tracked(&crate::projects::HOME_STATE).map(Stamp::of), Stamp::of(&app.projects), Stamp::of(&app.project_state.used), Stamp(slots.cell_id(&crate::new_worktree::NEW_WORKTREE), slots.version(&crate::new_worktree::NEW_WORKTREE)), opencode_kit::model::project_sandboxes_version()),
            crate::Route::Draft(_) => RouteDetail::Draft(app.live(), Stamp::of(&app.tabs), Stamp::of(&app.default_dir), crate::servers::runtime::version()),
            crate::Route::Session { .. } => RouteDetail::Session(app.live(), crate::session_cost::sessions_lineage_version(app), Stamp::of(&app.tabs), crate::servers::runtime::version()),
        }
    };
    RouteStamp { route: Stamp::of(&app.route), server: crate::servers::runtime::active(app).clone(), detail }
}

fn route_changed_version(app: &App) -> u64 {
    let stamp = route_stamp(app);
    if let Some(hit) = ROUTE_CACHE.with_borrow(|s| s.as_ref().filter(|c| c.stamp == stamp).and_then(|c| c.hash)) { return hit; }
    let ver = super::app::route_hash(app);
    ROUTE_CACHE.with_borrow_mut(|slot| match slot { Some(c) if c.stamp == stamp => c.hash = Some(ver), _ => *slot = Some(CachedRoute { stamp, hash: Some(ver), payload: None }) });
    ver
}

fn route_changed_payload(app: &App) -> Data {
    let stamp = route_stamp(app);
    if let Some(hit) = ROUTE_CACHE.with_borrow(|s| s.as_ref().filter(|c| c.stamp == stamp).and_then(|c| c.payload.clone())) { return hit; }
    let r = super::app::current_route_info(app);
    let payload = map([("kind", Data::String(r.kind)), ("server", r.server.map_or(Data::Nil, Data::String)), ("sessionId", r.session_id.map_or(Data::Nil, Data::String)), ("directory", r.directory.map_or(Data::Nil, Data::String)), ("settingsPage", r.settings_page.map_or(Data::Nil, Data::String))]);
    ROUTE_CACHE.with_borrow_mut(|slot| match slot { Some(c) if c.stamp == stamp => c.payload = Some(payload.clone()), _ => *slot = Some(CachedRoute { stamp, hash: None, payload: Some(payload.clone()) }) });
    payload
}

/// Formats `"{prefix}{a}{sep}{b}"` into a thread-local buffer to avoid per-lookup `String` allocs.
pub(super) fn with_scoped_key<R>(prefix: &str, a: &str, sep: char, b: &str, f: impl FnOnce(&str) -> R) -> R {
    KEY_BUF.with(|cell| match cell.try_borrow_mut() {
        Ok(mut buf) => { buf.clear(); buf.push_str(prefix); buf.push_str(a); buf.push(sep); buf.push_str(b); let out = f(buf.as_str()); if buf.capacity() > 512 { buf.clear(); buf.shrink_to(256); } out }
        Err(_) => f(&format!("{prefix}{a}{sep}{b}")),
    })
}

fn with_record_key<R>(app: &App, plugin: &str, f: impl FnOnce(&str) -> R) -> R {
    match app.plugins.list.iter().find(|p| p.manifest.id == plugin).and_then(|p| p.half.server.as_deref()).filter(|s| !s.is_empty()) {
        Some(srv) => f(opencode_plugin_runtime::sources::secret_owner(plugin, Some(srv)).as_ref()), None => f(plugin),
    }
}

fn routed_changed_version(app: &App) -> u64 {
    let key = RoutedVersionKey {
        route: Stamp::of(&app.route),
        lineage: crate::session_cost::sessions_lineage_version(app),
    };
    if let Some((prev, ver)) = ROUTED_VERSION_CACHE.get()
        && prev == key
    {
        return ver;
    }
    let id = app.active_session_id();
    let ver = hash((id, id.and_then(|id| app.session(id).map(|s| s.directory.as_str()))));
    ROUTED_VERSION_CACHE.set(Some((key, ver)));
    ver
}

fn routed_changed_payload(app: &App) -> Data {
    let Some(id) = app.active_session_id() else {
        return Data::Nil;
    };
    let route = Stamp::of(&app.route);
    let inputs = SessionInputs::read(app);
    if let Some(hit) = ROUTED_PAYLOAD_CACHE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|c| c.route == route && c.inputs == inputs)
            .map(|c| c.payload.clone())
    }) {
        return hit;
    }
    let payload = session_data(app, id);
    ROUTED_PAYLOAD_CACHE.with_borrow_mut(|slot| {
        *slot = Some(CachedRoutedPayload { route, inputs, payload: payload.clone() });
    });
    payload
}

fn editor_index(name: &str, suffix: &str) -> Option<usize> {
    name.strip_prefix("editor.")
        .and_then(|s| s.strip_suffix(suffix))
        .and_then(|s| s.parse::<usize>().ok())
}

/// Version stamp of what signal `name` of plugin `plugin` follows, without building the payload
/// (so unchanged frames allocate nothing). `Sessions.Changed`, which tracks each session apart,
/// isn't one.
fn observe_version(app: &App, plugin: &str, name: &str) -> Option<u64> {
    match name {
        // The routed session, whether its data has loaded, and its directory (so `session.moved`
        // notifies plugins without subscribing to bulk `Sessions.Changed` sweeps).
        "Sessions.RoutedChanged" => Some(routed_changed_version(app)),
        "Models.Changed" => Some(super::session::models_version(app)),
        "Composer.PickerChanged" => Some(hash(app.composer_ext.pickers.open().map(crate::pickers::Kind::key))),
        "Composer.TextChanged" => {
            let text = rune::Tracked::untracked(&app.composer).text.as_str();
            Some(hash((text.len(), text)))
        }
        "Composer.FocusChanged" => {
            let focused = app.has_composer() && !app.settings_open() && rune::Tracked::untracked(&app.composer).focused;
            Some(u64::from(focused))
        }
        "Timeline.Changed" => Some(super::timeline::turns_version(app)),
        "Timeline.ActiveMessageChanged" => Some(hash(super::timeline::active_message(app))),
        "Comments.Changed" => {
            let sid = app.active_session_id().unwrap_or_default();
            Some(hash((sid, super::comments::version(app, sid))))
        }
        "Tabs.Changed" => Some(super::tabs::tabs_version(app)),
        "Diff.Changed" => {
            let sid = app.active_session_id().unwrap_or_default();
            let v = (
                sid,
                super::super::native::diff::totals_version(app, sid),
                super::super::native::diff::meta_version(app, sid),
                super::super::native::diff::version(app, sid).0,
            );
            Some(hash(v))
        }
        "Theme.Changed" => {
            let p = crate::palette::pal(app.plugins.dark.get());
            Some(hash((p.theme, p.generation, p.dark)))
        }
        "I18n.Changed" | "App.LocaleChanged" => Some(hash(opencode_i18n::locale().id())),
        "App.ReducedMotionChanged" => Some(u64::from(*app.appearance_state.reduced_motion)),
        "App.VisibilityChanged" => Some(u64::from(super::app_meta::window_visible(app))),
        "App.RouteChanged" => Some(route_changed_version(app)),
        // The event connection of the server the window works against (the routed tab's): it
        // fires as that connection drops or comes back, and with the new one's state as the
        // window moves to another server.
        "Server.Connected" => {
            let connected = app.live() && !crate::reconnect::down(app);
            Some(hash((app.server_key(), connected)))
        }
        "Servers.Changed" => Some(super::servers_version(app)),
        "ctx.FocusChanged" => Some(u64::from(!app.plugins.window_blurred.get())),
        #[cfg(not(target_arch = "wasm32"))]
        "Updater.StateChanged" => Some(crate::updater::revision(app)),
        #[cfg(not(target_arch = "wasm32"))]
        "Browser.AddressSelectionChanged" if plugin == crate::surfaces::browser::PLUGIN => {
            Some(hash(super::super::editors::selection_in(app, plugin, 0)))
        }
        n => {
            if let Some(index) = editor_index(n, ".FocusChanged") {
                Some(hash(super::super::editors::focused_in(app, plugin, index)))
            } else if let Some(index) = editor_index(n, ".Changed") {
                Some(super::super::editors::text_hash_in(app, plugin, index))
            } else if let Some(store) = n.strip_prefix("Store.").and_then(|s| s.strip_suffix(".Changed")) {
                Some(with_record_key(app, plugin, |k| store_version(k, store)))
            } else if let Some(store) = n.strip_prefix("MemoryStore.").and_then(|s| s.strip_suffix(".Changed")) {
                Some(with_record_key(app, plugin, |k| super::store::memory_version(k, store)))
            } else if let Some(id) = n.strip_prefix("Diff.custom.").and_then(|s| s.strip_suffix(".Changed")).and_then(|s| s.parse::<u64>().ok()) {
                Some(super::super::native::custom_diff::version(app, id))
            } else if let Some(session) = n.strip_prefix("Diff.").and_then(|s| s.strip_suffix(".Changed")) {
                Some(hash(super::super::native::diff::version(app, session)))
            } else if let Some(reg) = n.strip_prefix("Contracts.Registry.").and_then(|s| s.strip_suffix(".Changed")) {
                Some(super::store::registry_generation(reg))
            } else {
                n.strip_prefix("Contracts.").and_then(|s| s.strip_suffix(".Changed")).map(|id| contract_generation(app, id))
            }
        }
    }
}

/// Payload fired when [`observe_version`] moved for signal `name` of plugin `plugin`.
fn observe_payload(app: &App, plugin: &str, name: &str) -> Data {
    match name {
        "Sessions.RoutedChanged" => routed_changed_payload(app),
        "Composer.PickerChanged" => app
            .composer_ext
            .pickers
            .open()
            .map(crate::pickers::Kind::key)
            .map_or(Data::Nil, |k| Data::String(k.to_owned())),
        "Composer.TextChanged" => Data::String(rune::Tracked::untracked(&app.composer).text.clone()),
        "Composer.FocusChanged" => Data::Bool(
            app.has_composer() && !app.settings_open() && rune::Tracked::untracked(&app.composer).focused,
        ),
        "Timeline.ActiveMessageChanged" => super::timeline::active_message(app).map_or(Data::Nil, Data::String),
        "Theme.Changed" => {
            let p = crate::palette::pal(app.plugins.dark.get());
            map([("scheme", Data::String(if p.dark { "dark" } else { "light" }.into()))])
        }
        "I18n.Changed" | "App.LocaleChanged" => Data::String(opencode_i18n::locale().id().to_owned()),
        "App.ReducedMotionChanged" => Data::Bool(*app.appearance_state.reduced_motion),
        "App.VisibilityChanged" => Data::Bool(super::app_meta::window_visible(app)),
        "App.RouteChanged" => route_changed_payload(app),
        "Server.Connected" => Data::Bool(app.live() && !crate::reconnect::down(app)),
        "ctx.FocusChanged" => Data::Bool(!app.plugins.window_blurred.get()),
        #[cfg(not(target_arch = "wasm32"))]
        "Updater.StateChanged" => crate::updater::state_data(app),
        #[cfg(not(target_arch = "wasm32"))]
        "Browser.AddressSelectionChanged" if plugin == crate::surfaces::browser::PLUGIN => {
            let (start, end, len, composing, focused) = super::super::editors::selection_in(app, plugin, 0);
            map([
                ("start", Data::Number(start as f64)),
                ("end", Data::Number(end as f64)),
                ("len", Data::Number(len as f64)),
                ("composing", Data::Bool(composing)),
                ("focused", Data::Bool(focused)),
            ])
        }
        n => {
            if let Some(index) = editor_index(n, ".FocusChanged") {
                Data::Bool(super::super::editors::focused_in(app, plugin, index))
            } else if let Some(index) = editor_index(n, ".Changed") {
                Data::String(super::super::editors::text_in(app, plugin, index))
            } else if let Some(store) = n.strip_prefix("MemoryStore.").and_then(|s| s.strip_suffix(".Changed")) {
                let payload = with_record_key(app, plugin, |k| super::store::memory_value(k, store)).unwrap_or(Data::Nil);
                Data::List(vec![payload])
            } else if let Some(reg) = n.strip_prefix("Contracts.Registry.").and_then(|s| s.strip_suffix(".Changed")) {
                Data::String(reg.to_owned())
            } else {
                Data::Nil
            }
        }
    }
}

/// Running sessions and their ancestors (up to 32 levels), precomputed once per bulk
/// `Sessions.Changed` sweep so each catalog session checks a set instead of walking parents.
pub(super) fn running_ancestors(app: &App) -> FxHashSet<&str> {
    let mut out = FxHashSet::default();
    for r in app.running.iter() {
        for cur in std::iter::successors(Some(r.as_str()), |cur| app.session(cur)?.parent.as_deref()).take(32) {
            out.insert(cur);
        }
    }
    out
}

pub(super) fn sessions_dep_hash(app: &App) -> u64 {
    let inputs = SessionInputs::read(app);
    let mut cache = rune::Tracked::untracked(&app.plugins).session_sweep.borrow_mut();
    ensure_sweep(&mut cache, app, &inputs).list_hash
}

struct SweepRows<'a>(
    std::iter::Zip<
        std::slice::Iter<'a, opencode_kit::model::SessionInfo>,
        std::slice::Iter<'a, (u64, u64)>,
    >,
);

impl<'a> Iterator for SweepRows<'a> {
    type Item = (&'a opencode_kit::model::SharedStr, &'a u64);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(s, (_, v))| (&s.id, v))
    }
}

fn with_session_sweep<R>(app: &App, inputs: &SessionInputs, f: impl FnOnce(SweepRows<'_>) -> R) -> R {
    let sessions = rune::Tracked::untracked(&app.sessions);
    let mut cache = rune::Tracked::untracked(&app.plugins).session_sweep.borrow_mut();
    let sweep = ensure_sweep(&mut cache, app, inputs);
    f(SweepRows(sessions.iter().zip(sweep.rows.iter())))
}

fn ensure_sweep<'s>(
    cache: &'s mut CachedSessionSweep,
    app: &App,
    inputs: &SessionInputs,
) -> &'s ServerSweepEntry {
    if let Some(pos) = cache.entries.iter().position(|e| e.server == inputs.server) {
        if pos + 1 != cache.entries.len()
            && let Some(entry) = cache.entries.remove(pos)
        {
            cache.entries.push_back(entry);
        }
        let last = cache.entries.len() - 1;
        let entry = &mut cache.entries[last];
        if entry.inputs.same_effective(inputs) {
            entry.inputs.transcript = inputs.transcript;
        } else if !try_incremental_sweep(entry, app, inputs) {
            rebuild_sweep_entry(entry, app, inputs);
        }
        cache.enforce_byte_cap();
        let last = cache.entries.len() - 1;
        return &cache.entries[last];
    }
    let mut entry = if cache.entries.len() >= MAX_SWEEP_SERVERS
        && let Some(mut evicted) = cache.entries.pop_front()
    {
        evicted.reset(inputs);
        evicted
    } else {
        ServerSweepEntry::new(inputs)
    };
    rebuild_sweep_entry(&mut entry, app, inputs);
    cache.entries.push_back(entry);
    cache.enforce_byte_cap();
    let last = cache.entries.len() - 1;
    &cache.entries[last]
}

fn refresh_sweep_row<'a>(
    entry: &mut ServerSweepEntry,
    app: &App,
    sessions_untracked: &'a [opencode_kit::model::SessionInfo],
    session_ids: &mut Option<FxHashSet<&'a str>>,
    id: &str,
    mark_open: bool,
) -> bool {
    let id_hash = fx_hash64(id);
    match app.session_index(id) {
        Some(idx)
            if entry.rows.get(idx).is_some_and(|&(h, _)| h == id_hash)
                && sessions_untracked.get(idx).is_some_and(|s| s.id == id) =>
        {
            if mark_open && !entry.open_windows.contains(id) {
                entry.open_windows.insert(sessions_untracked[idx].id.clone());
            }
            let next_v = super::session::session_version_for(
                app,
                &sessions_untracked[idx],
                app.subtree_running(id),
            );
            let old_v = entry.rows[idx].1;
            if old_v != next_v {
                entry.list_hash ^= mix_row_hash(idx, old_v) ^ mix_row_hash(idx, next_v);
                entry.rows[idx].1 = next_v;
            }
            true
        }
        Some(_) => false,
        None if sessions_untracked.is_empty() => true,
        None if sessions_untracked.len() <= 8 => !sessions_untracked.iter().any(|s| s.id == id),
        None => !session_ids
            .get_or_insert_with(|| {
                let mut set = FxHashSet::with_capacity_and_hasher(
                    sessions_untracked.len(),
                    Default::default(),
                );
                for s in sessions_untracked {
                    set.insert(s.id.as_str());
                }
                set
            })
            .contains(id),
    }
}

/// Incrementally refreshes only edited transcripts and the `prev.open_windows ∪ cur_open_windows`
/// delta in O(|changed| + |open_windows|), updating `list_hash` in O(1) via XOR delta and avoiding
/// full 15k-session rescans on `window_opened(id)`, `poll_context_window`, or cross-server returns.
fn try_incremental_sweep(entry: &mut ServerSweepEntry, app: &App, inputs: &SessionInputs) -> bool {
    let sessions_untracked = rune::Tracked::untracked(&app.sessions);
    let prev = &entry.inputs;
    if prev.server != inputs.server
        || !prev.same_shared_except_context_windows(inputs)
        || prev.sandboxes_ver != inputs.sandboxes_ver
        || prev.transcript.0 != inputs.transcript.0
        || !entry.unique_ids
        || entry.rows.len() != sessions_untracked.len()
    {
        return false;
    }
    let transcript_changed = prev.session_signal != inputs.session_signal;
    let ctx_changed =
        prev.shared[SHARED_CONTEXT_WINDOWS] != inputs.shared[SHARED_CONTEXT_WINDOWS];
    let edited_ids = if transcript_changed {
        let Some(ids) = app.transcript_edits.edited_sessions(
            inputs.transcript.0,
            prev.transcript.1,
            inputs.transcript.1,
        ) else {
            return false;
        };
        ids
    } else {
        Vec::new()
    };
    let mut session_ids: Option<FxHashSet<&str>> = None;
    for id in edited_ids {
        if !refresh_sweep_row(entry, app, sessions_untracked, &mut session_ids, id, false) {
            return false;
        }
    }
    if ctx_changed {
        let srv = inputs.server.as_str();
        let cw = rune::Tracked::untracked(&app.context_windows);
        for id in cw.server_ids(srv) {
            if !refresh_sweep_row(entry, app, sessions_untracked, &mut session_ids, id, true) {
                return false;
            }
        }
        let mut removed_open: Vec<SharedStr> = Vec::new();
        for rid in &entry.open_windows {
            if !cw.contains(srv, rid) {
                removed_open.push(rid.clone());
            }
        }
        for rid in &removed_open {
            entry.open_windows.remove(rid);
            if !refresh_sweep_row(entry, app, sessions_untracked, &mut session_ids, rid, false) {
                return false;
            }
        }
        if entry.open_windows.capacity() > entry.open_windows.len().saturating_mul(2).max(16) {
            entry.open_windows.shrink_to(entry.open_windows.len());
        }
    }
    entry.inputs = inputs.clone();
    true
}

type DirCache<'a> = FxHashMap<(&'a str, &'a str), Option<&'a str>>;
enum FamilyCosts<'a> { Small(FxHashMap<&'a str, f64>), Parents(FxHashSet<&'a str>), Direct }
/// Precomputed per-batch lookup tables shared by `rebuild_sweep_entry` and `Sessions.List`/`Open`.
pub(super) struct SessionIndex<'a> {
    running: FxHashSet<&'a str>, proj_by_id: FxHashMap<&'a str, &'a opencode_kit::model::Project>,
    dir_cache: DirCache<'a>, req_flags: FxHashMap<&'a str, u8>, costs: FamilyCosts<'a>,
}

impl<'a> SessionIndex<'a> {
    pub(super) fn new(app: &'a App) -> Self {
        let mut proj_by_id: FxHashMap<&'a str, &'a opencode_kit::model::Project> = FxHashMap::with_capacity_and_hasher(app.projects.len(), Default::default());
        for p in app.projects.iter() { proj_by_id.entry(p.id.as_str()).or_insert(p); }
        let mut req_flags: FxHashMap<&'a str, u8> = FxHashMap::default();
        if !app.requests.is_empty() {
            let sent = app.kernel.slots.get(&crate::permission::PERMISSION_SENT).for_server(app.checkout.active_untracked());
            for (sid, req_id) in app.requests.iter() {
                let (is_form, required) = match app.pending.iter().find(|p| p.id() == req_id) {
                    Some(opencode_kit::model::Pending::Form { .. }) => (true, false),
                    Some(opencode_kit::model::Pending::Permission { required, .. }) => (false, *required),
                    None => (!req_id.starts_with("per"), false),
                };
                if !is_form && (sent.busy(req_id) || (app.auto_accepts(sid) && !required)) { continue; }
                let (sub_bit, root_bit) = if is_form { (0b0010u8, 0b1000u8) } else { (0b0001u8, 0b0100u8) };
                for anc in std::iter::successors(Some(sid.as_str()), |cur| app.session_untracked(cur)?.parent.as_deref()).take(32) { *req_flags.entry(anc).or_insert(0) |= sub_bit; }
                *req_flags.entry(app.root_of(sid.as_str())).or_insert(0) |= root_bit;
            }
        }
        Self { running: running_ancestors(app), proj_by_id, dir_cache: FxHashMap::default(), req_flags, costs: build_family_costs(&app.sessions) }
    }

    pub(super) fn canonical(&self, app: &'a App, info: &'a opencode_kit::model::SessionInfo) -> &'a opencode_kit::model::SessionInfo {
        if matches!(self.costs, FamilyCosts::Direct) { app.session(info.id.as_str()).unwrap_or(info) } else { info }
    }

    pub(super) fn fields(&mut self, app: &'a App, info: &'a opencode_kit::model::SessionInfo, t: Option<&'a opencode_kit::model::Transcript>) -> super::session::SessionFields<'a> {
        let id = info.id.as_str();
        let (busy, (failed, err_status)) = (self.running.contains(id), super::session::last_assistant_failure(t));
        let f = self.req_flags.get(id).copied().unwrap_or(0);
        let (has_perm, has_form) = if info.parent.is_none() && f & 0b1100 != 0 { (f & 0b0100 != 0, f & 0b1000 != 0) } else { (f & 0b0001 != 0, f & 0b0010 != 0) };
        let status = if has_perm { "waiting-permission" } else if has_form { "waiting-question" } else if busy { "busy" } else if failed || info.outcome_str() == Some("failed") { "error" } else { "idle" };
        let proj_id = super::session::resolve_project_id_fast(app, info, &self.proj_by_id, &mut self.dir_cache);
        let cost = match &self.costs { FamilyCosts::Direct => app.session_cost_untracked(id), FamilyCosts::Small(t) if info.parent.is_none() => t.get(id).copied().unwrap_or(info.cost), FamilyCosts::Parents(p) if info.parent.is_none() && p.contains(id) => app.session_cost_untracked(id), FamilyCosts::Small(_) | FamilyCosts::Parents(_) => info.cost };
        super::session::SessionFields { t, busy, status, err_status, proj_id, cost }
    }
}

fn build_family_costs(sessions: &[opencode_kit::model::SessionInfo]) -> FamilyCosts<'_> {
    let mut row_by_id: FxHashMap<&str, usize> = FxHashMap::with_capacity_and_hasher(sessions.len(), Default::default());
    for (i, s) in sessions.iter().enumerate() { if row_by_id.insert(s.id.as_str(), i).is_some() { return FamilyCosts::Direct; } }
    if sessions.len() >= crate::session_catalog::THRESHOLD { return FamilyCosts::Parents(sessions.iter().filter_map(|s| s.parent.as_deref()).collect()); }
    if !sessions.iter().any(|s| s.parent.is_some()) { return FamilyCosts::Parents(FxHashSet::default()); }
    let mut levels: FxHashMap<usize, Vec<f64>> = FxHashMap::default();
    for s in sessions.iter().filter(|s| s.parent.is_some()) {
        let mut parent = s.parent.as_deref();
        for depth in 0..32 {
            let Some(&i) = parent.and_then(|p| row_by_id.get(p)) else { break };
            parent = sessions[i].parent.as_deref();
            if parent.is_none() { let d = levels.entry(i).or_default(); if d.len() <= depth { d.resize(depth + 1, -0.0_f64); } d[depth] += s.cost; break; }
        }
    }
    FamilyCosts::Small(levels.into_iter().map(|(i, d)| (sessions[i].id.as_str(), d.iter().fold(sessions[i].cost, |sum, &v| sum + v))).collect())
}

fn rebuild_sweep_entry<'a>(entry: &mut ServerSweepEntry, app: &'a App, inputs: &SessionInputs) {
    let mut index = SessionIndex::new(app);
    let transcripts = rune::Tracked::untracked(&app.transcripts);
    let cw = rune::Tracked::untracked(&app.context_windows);
    let srv = inputs.server.as_str();
    let mut compute = |s: &'a opencode_kit::model::SessionInfo| {
        let fields = index.fields(app, s, transcripts.get(s.id.as_str()));
        super::session::session_version_with(app, s, &fields)
    };
    let has_windows = cw.server_ids(srv).next().is_some();
    let mut list_hash = list_hash_seed(app.sessions.len());
    entry.open_windows.clear();
    if entry.rows.len() == app.sessions.len()
        && entry
            .rows
            .iter()
            .zip(app.sessions.iter())
            .all(|(&(h, _), s)| h == fx_hash64(s.id.as_str()))
    {
        for (idx, ((_, v), s)) in entry.rows.iter_mut().zip(app.sessions.iter()).enumerate() {
            if has_windows && cw.contains(srv, s.id.as_str()) {
                entry.open_windows.insert(s.id.clone());
            }
            let next_v = compute(s);
            list_hash ^= mix_row_hash(idx, next_v);
            *v = next_v;
        }
    } else {
        entry.rows.clear();
        if entry.rows.capacity() > app.sessions.len().saturating_mul(2).saturating_add(64) {
            entry.rows.shrink_to(app.sessions.len());
        }
        entry.rows.reserve_exact(app.sessions.len());
        let mut seen_ids = FxHashSet::with_capacity_and_hasher(app.sessions.len(), Default::default());
        let mut unique = true;
        for (idx, s) in app.sessions.iter().enumerate() {
            unique &= seen_ids.insert(s.id.as_str());
            if has_windows && cw.contains(srv, s.id.as_str()) {
                entry.open_windows.insert(s.id.clone());
            }
            let v = compute(s);
            list_hash ^= mix_row_hash(idx, v);
            entry.rows.push((fx_hash64(s.id.as_str()), v));
        }
        entry.unique_ids = unique;
    }
    if entry.open_windows.capacity() > entry.open_windows.len().saturating_mul(2).max(16) {
        entry.open_windows.shrink_to(entry.open_windows.len());
    }
    entry.inputs = inputs.clone();
    entry.list_hash = list_hash;
}

/// A session as `Data`, the record `Sessions:Get` returns.
pub fn session_data(app: &App, id: &str) -> Data {
    let Some(info) = app.session(id) else { return Data::Nil };
    let busy = app.subtree_running(info.id.as_str());
    let t = rune::Tracked::untracked(&app.transcripts).get(info.id.as_str());
    let status = super::session::session_status_for(app, info, busy, super::session::has_assistant_failure(t));
    map([
        ("id", Data::String(info.id.to_string())),
        ("directory", Data::String(info.directory.clone())),
        ("title", Data::String(info.title.to_string())),
        ("busy", Data::Bool(busy)),
        ("status", Data::String(status.to_owned())),
        ("version", Data::Integer((session_version(app, id) >> 11) as i64)),
        ("cost", Data::Number(app.session_cost(id))),
    ])
}
