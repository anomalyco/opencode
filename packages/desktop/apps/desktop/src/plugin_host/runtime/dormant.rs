//! Built-ins that start at their first use. A built-in this launch's first screen doesn't draw,
//! with a record of what it contributed when it last started, stays `Dormant` after the first
//! frame: its commands, keybinds, menu rows, panels' launchers, settings search rows and MCP tools
//! are listed from the record, and no VM runs for it. Its first use starts it in that same turn
//! and the use goes on against what it registers live ([`wake`]):
//!
//! - **At once:** one of its commands, keybinds, slash commands, menu or app-menu rows, code block
//!   actions or MCP tools runs; a link is opened (link handlers answer `match`); a session's
//!   screen it draws on is routed to ([`wake_for_route`]); the palette, the slash list or a menu
//!   whose rows it answers for opens ([`wake_kind`]).
//! - **Ahead of a use:** a session row is hovered or highlighted ([`near_session`]): the ones a
//!   session draws start one per turn, none while input waits.
//! - **When idle:** the window has had no input for [`crate::idle::AFTER`] and none waits; one per
//!   turn. Background duties (the updater's check and pill) and anything a surface on screen
//!   asked of a dormant plugin ([`want`]) start this way.
//!
//! Nothing is missed meanwhile: the server events it listened for ([`Record::events`]) are kept
//! while it's dormant ([`buffer_event`]) and handed to it, in order, as it starts; everything else
//! a plugin mirrors (sessions, the route, stores) it reads as it starts, as a plugin started after
//! the first frame always has.
//!
//! The records are one state row of the boot record (`RECORDS`), read with the rest of it before the
//! first frame: a built-in is dormant from the first frame. Each is keyed by the plugin's own files'
//! hash, a constant `build.rs` makes (`sources::files_hash`), and the interface language: a built-in
//! whose record doesn't match (an update that changed it, another language, a first launch) starts
//! after the first frame as before, and records itself.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::Duration;

pub use opencode_plugin_runtime::dormant::{Asleep, Record, Wait, Why};
use opencode_plugin_runtime::dormant::{Records, RecordsEffect, RecordsEvent, contribs_of, parse_records, record_kinds};
use rune::Tx;

pub(crate) use super::dormant_sweep::poll_active_sleep;
pub use super::dormant_sweep::{note_in_use, sleep_unused, wake_settings};
pub(crate) use super::event_wakes::{
    buffer_deferred_event, bump_goal_epoch, composer_pill_needs_wake, goal_epoch, goal_needs_wake, invalidate_goal_server,
    launchers_visible, note_badge_scope, on_server_event, prune_mismatched_badges, wake_for_pane,
};
use super::dormant_sweep::ActiveSleep;
use super::plugin::Contribs;
use crate::App;
use crate::plugin_host::{Life, LifeEvent, PluginHost, Tier, bump, drive, tasks};

/// Server events kept for one dormant plugin; the oldest go first past it.
const KEPT_EVENTS: usize = 256;
/// Defensive cap on interned `plugin.<id>.woke` perf-mark labels.
const MAX_WAKE_MARKS: usize = 128;

/// The window's dormant plugins and the records file as this window read it.
#[derive(Default)]
pub struct Dormant {
    pub asleep: BTreeMap<String, Asleep>,
    /// Every record read or made this launch; written back when one changed.
    pub(super) records: Records,
    /// Events kept for a plugin that started, handed to it at the next poll: `(server_id, ty, data)`.
    pub catch_up: BTreeMap<String, Vec<(String, String, std::sync::Arc<serde_json::Value>)>>,
    /// Wake requests queued by views of this window since the last poll.
    pub(super) asked: RefCell<Vec<(String, Wait)>>,
    /// Count of settings-open retries for bundled settings plugins killed by a startup watchdog.
    pub(super) watchdog_retries: BTreeMap<String, u8>,
    /// Periodic active-window dormancy cadence and per-plugin warmth table.
    pub(super) active: ActiveSleep,
    /// Off-thread precompile state for speculative wakes (cleared on wake/doze/forget).
    pub(super) precompile: super::precompile::Precompiler,
    /// Per-instance keyed wake state machine for deferred `Wait::Idle` / hold deadlines.
    pub(super) idle_wake: super::poll_state::DormantWake,
}

impl Dormant {
    pub(super) fn ensure_read(&mut self) {
        if self.records.is_unread() {
            let found = read_file();
            #[cfg(target_arch = "wasm32")]
            let found = super::psbc_web::seed_prebaked(found);
            self.records.step(RecordsEvent::Loaded(found));
        }
    }

    /// [`Dormant::record`] of records already read ([`Dormant::ensure_read`]).
    pub fn kept(&self, id: &str, hash: &str) -> Option<&Record> {
        let locale = opencode_i18n::locale().id();
        self.records.get(id).filter(|r| r.hash == hash && r.locale == locale)
    }

    /// The record of built-in `id` for `hash`, in the current language.
    pub fn record(&mut self, id: &str, hash: &str) -> Option<Record> {
        self.ensure_read();
        let locale = opencode_i18n::locale().id();
        self.records.get(id).filter(|r| r.hash == hash && r.locale == locale).cloned()
    }

    pub(crate) fn clear_badge_scope(&self, id: &str) {
        self.active.clear_badge_scope(id);
    }
}

/// Where the records are: a state row in a namespace the boot record carries whole.
pub(super) const RECORDS: (&str, &str) = (crate::storage::DEV, "plugins.contributions");

/// `record`'s `session.panel` rows.
fn panel_rows(record: &Record) -> impl Iterator<Item = &opencode_plugin_runtime::dormant::Entry> {
    record.window.get("menu_items").into_iter().flatten().filter(|e| e.spec.get("menu").and_then(|v| v.as_str()) == Some("session.panel"))
}

/// Whether the plugin of `record` has to run for a session's New tab view to list its entries as
/// it would: it has one there that answers a function (a row's `when`, a panel's `enabled`). A
/// plugin with no entry there needn't, nor one whose entries are all in its record: of fifteen
/// built-ins a side panel restored on New tab started before its first frame, four have such an
/// entry (strobe `rec_7ecdd3`, `rec_5a45c9`, `rec_2fd572`: 18.5 ms of plugin starts).
fn is_new_tab_slot(e: &opencode_plugin_runtime::dormant::Entry) -> bool {
    matches!(e.spec.get("at").and_then(|v| v.as_str()), Some("session.panel.new" | "session.panel.new.list"))
}

pub(super) fn launcher_needs(record: &Record) -> bool {
    let asks = |e: &opencode_plugin_runtime::dormant::Entry, name: &str| e.fns.iter().any(|f| f == name);
    let panel = record.window.get("panels").is_some_and(|es| es.iter().any(|e| !asks(e, "list") && asks(e, "enabled") && e.spec.get("launcher").and_then(|v| v.as_bool()) != Some(false)));
    let new_tab_slot = record.window.get("slots").is_some_and(|es| es.iter().any(is_new_tab_slot));
    panel || new_tab_slot || panel_rows(record).any(|e| asks(e, "when"))
}

/// Recorded `code_blocks` languages in `record`. Returns `Some(empty)` when the plugin registers
/// no code blocks, and `None` when any entry lacks a static non-empty string list (callers fall
/// back to treating the plugin as active).
pub(super) fn code_block_languages(record: &Record) -> Option<Vec<&str>> {
    let Some(blocks) = record.window.get("code_blocks").filter(|es| !es.is_empty()) else {
        return Some(Vec::new());
    };
    let mut out = Vec::new();
    for entry in blocks {
        let langs = entry.spec.get("languages").and_then(serde_json::Value::as_array).filter(|a| !a.is_empty())?;
        for lang in langs {
            let name = lang.as_str().filter(|s| !s.is_empty())?;
            out.push(name);
        }
    }
    Some(out)
}
/// The records as written last: none when there are none yet, they don't read, or are of another
/// version. Before the first frame this is the boot packet's, so it reads no file.
fn read_file() -> Option<BTreeMap<String, Record>> {
    let text = crate::storage::text(RECORDS.0, RECORDS.1)?;
    Some(parse_records(&text))
}

/// The file a build before the records were in the database kept beside it, and its leftover: they
/// go off the app's thread, as the first records are written. Once the database has them, this
/// never runs again.
fn forget_old_file() {
    let Some(cache) = crate::dirs::cache() else { return };
    tasks::run(move || {
        for name in ["plugin-contributions.json", "plugin-contributions.json.tmp"] {
            std::fs::remove_file(cache.join(name)).ok();
        }
    });
}

/// Notes what plugin `i` contributed as it started, for its next launch's record.
pub fn note_started(app: &mut App, i: usize) {
    let p = &app.plugins.list[i];
    let Some(hash) = super::sources::files_hash(&p.manifest.id, &p.origin, p.tier) else { return };
    let id = p.manifest.id.clone();
    let app_half = super::app_half::each(|a| (*a.half.id == *id).then(|| record_kinds(&a.half.contribs.borrow(), &["menubar_items", "mcp_tools"]))).into_iter().next().unwrap_or_default();
    let vm = p.script().and_then(opencode_plugin_runtime::machines::LiveVm::vm_id);
    let mut signals: Vec<String> = vm
        .and_then(|v| {
            p.half.signals.borrow().get(&v).map(|m| {
                m.keys().filter(|n| !n.starts_with("ctx.") && !n.starts_with("editor.")).cloned().collect()
            })
        })
        .unwrap_or_default();
    signals.sort();
    signals.dedup();
    let record = Record {
        hash,
        locale: opencode_i18n::locale().id().to_owned(),
        window: record_kinds(&p.half.contribs.borrow(), &[]),
        app: app_half,
        events: p.half.events.borrow().iter().map(|(_, prefix, _, _)| prefix.clone()).collect(),
        signals,
    };
    let now = *app.clock;
    let d = &mut app.plugins.dormant;
    d.active.note_started(&id, now);
    d.ensure_read();
    d.records.step(RecordsEvent::Note { id, record });
}

/// Writes the records back, when one changed (the storage's writer commits it off the app's thread).
pub fn save(app: &mut App) {
    // Read before it's taken: a write to the host rebuilds every region showing it.
    if !app.plugins.dormant.records.is_dirty() {
        return;
    }
    #[cfg(target_arch = "wasm32")]
    super::boot::merge_fresh_dormant_records(app);
    if let Some(RecordsEffect::Write { json, forget_old_file: clean_old }) = app.plugins.dormant.records.step(RecordsEvent::Save) {
        crate::storage::set(RECORDS.0, RECORDS.1, json);
        if clean_old {
            forget_old_file();
        }
    }
}

/// Puts plugin `i` to sleep with `record`: its contributions come from it until it starts.
pub fn doze(app: &mut App, i: usize, record: Record, background: bool) {
    let p = &app.plugins.list[i];
    let id = p.manifest.id.clone();
    super::sources::intern_origin_icons(&id, &p.origin);
    *p.half.contribs.borrow_mut() = contribs_of(&record.window);
    p.half.epoch.set(p.half.epoch.get() + 1);
    crate::plugin_host::contrib::bump();
    super::precompile::clear(app, &id);
    let wait = if background { Wait::Idle } else { Wait::FirstUse };
    app.plugins.dormant.asleep.insert(id, Asleep { record, wait, ..Asleep::default() });
    drive(app, i, LifeEvent::Doze);
    let id = app.plugins.list[i].manifest.id.clone();
    let app_half = contribs_of(&app.plugins.dormant.asleep[&id].record.app);
    APP_HALVES.with_borrow_mut(|a| a.push((id, app_half)));
}

/// One window's dormant app half `id` is gone (it started, was turned off, or its window closed).
fn release_app_half(id: &str) {
    APP_HALVES.with_borrow_mut(|a| {
        if let Some(at) = a.iter().position(|(owner, _)| owner == id) {
            a.remove(at);
        }
    });
}

/// The window is closing: its dormant plugins' app halves are no longer listed for it.
pub fn close(host: &PluginHost) {
    host.dormant.precompile.clear_all();
    for id in host.dormant.asleep.keys() {
        release_app_half(id);
    }
}

thread_local! {
    /// The app halves of dormant plugins, as their records list them: their app menu rows and MCP
    /// tools, which the app lists without a window (`commands::menubar_items`).
    static APP_HALVES: RefCell<Vec<(String, Contribs)>> = const { RefCell::new(Vec::new()) };
    /// Interned `plugin.<id>.woke` perf-mark labels (at most one allocation per plugin id).
    static WAKE_MARKS: RefCell<BTreeMap<String, &'static str>> = const { RefCell::new(BTreeMap::new()) };
}

fn wake_mark(id: &str) -> &'static str {
    WAKE_MARKS.with_borrow_mut(|m| {
        if let Some(&s) = m.get(id) {
            return s;
        }
        if m.len() >= MAX_WAKE_MARKS {
            return "plugin.woke";
        }
        let s: &'static str = Box::leak(format!("plugin.{id}.woke").into_boxed_str());
        m.insert(id.to_owned(), s);
        s
    })
}

/// Runs `f` on each dormant app half's recorded contributions, once per plugin, but for those whose
/// app half runs (another window started it): the running one lists them.
pub fn each_app_half<R>(mut f: impl FnMut(&str, &Contribs) -> Option<R>) -> Vec<R> {
    let running: Vec<String> = super::app_half::each(|a| Some(a.half.id.to_string()));
    APP_HALVES.with_borrow(|a| {
        let mut seen: Vec<&str> = Vec::new();
        let mut out = Vec::new();
        for (id, c) in a {
            if running.contains(id) || seen.contains(&id.as_str()) {
                continue;
            }
            seen.push(id);
            out.extend(f(id, c));
        }
        out
    })
}

/// Debug-only scratch-root hold used to keep `updater` dormant while proving the Settings fallback.
pub(super) fn debug_held(id: &str) -> bool {
    #[cfg(debug_assertions)]
    {
        id == "updater"
            && std::env::var_os("OPENCODE_RUNE_HOLD_UPDATER_DORMANT").is_some()
            && std::env::var_os("RUNE_DIRS_ROOT").is_some()
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = id;
        false
    }
}

/// Starts plugin `id` now, for `why`, if it's dormant; true when it was and runs now.
pub fn wake(app: &mut App, id: &str, why: Why) -> bool {
    if debug_held(id) || (why != Why::Use && super::engine::is_failed(app)) { return false; }
    let Some(i) = app.plugins.find(id).filter(|&i| matches!(app.plugins.list[i].life, Life::Dormant)) else { return false };
    if why == Why::Use { super::engine::mark_explicit(app); }
    #[cfg(debug_assertions)]
    let started = rune::time::Instant::now();
    let asleep = app.plugins.dormant.asleep.remove(id).unwrap_or_default();
    release_app_half(id);
    *app.plugins.list[i].half.contribs.borrow_mut() = Contribs::default();
    // `lifecycle::start_loaded` consumes any off-thread `precompile::Prepared` bundle (including
    // warmed `Arc`-shared `Catalogs` and `Sources`) directly so async store loads keep it intact.
    drive(app, i, LifeEvent::Load);
    // The events kept for it, but for those still waiting for this poll: it hears those with the rest.
    let asleep_events = asleep.events.into_inner();
    let kept: Vec<_> = if asleep_events.is_empty() {
        Vec::new()
    } else {
        let pending = app.plugins.events.borrow();
        asleep_events.into_iter().filter(|e| !pending.iter().any(|p| p.0 == e.0 && p.1 == e.1 && (std::sync::Arc::ptr_eq(&p.2, &e.2) || p.2 == e.2))).collect()
    };
    #[cfg(debug_assertions)]
    let caught = kept.len();
    if !kept.is_empty() {
        app.plugins.dormant.catch_up.entry(id.to_owned()).or_default().extend(kept);
    }
    let running = app.plugins.list[i].running();
    #[cfg(debug_assertions)]
    {
        let when = match why { Why::Use => "first use", Why::Near => "next turn (a session near, or a surface showing it)", Why::Idle => "idle time" };
        eprintln!("plugins: started {id} at its {when} in {} us; {caught} server events kept while it slept go to it", started.elapsed().as_micros());
    }
    #[cfg(not(debug_assertions))]
    let _ = why;
    rune::marks::mark(wake_mark(id));
    bump();
    running
}

/// Plugin `id` was turned off or replaced while dormant: its recorded contributions go with it.
pub fn forget(app: &mut App, id: &str) {
    super::precompile::clear(app, id);
    app.plugins.dormant.catch_up.remove(id);
    app.plugins.dormant.active.forget(id);
    app.plugins.clear_model_badges(id, None);
    crate::plugin_host::services::shaders::reap_plugin(app, id, None);
    crate::plugin_host::services::session::owners::reap_plugin(app, id, None);
    crate::plugin_host::services::mentions::clear_plugin(app, id);
    if app.plugins.dormant.asleep.remove(id).is_some() {
        if let Some(half) = app.plugins.half(id) {
            *half.contribs.borrow_mut() = Contribs::default();
        }
        release_app_half(id);
        crate::plugin_host::contrib::bump();
    }
}

pub(super) fn wake_owners_with_id(app: &mut App, owns: impl Fn(&str, &Contribs) -> bool) -> bool {
    let ids: Vec<String> = app.plugins.dormant.asleep.keys().filter(|id| app.plugins.half(id).is_some_and(|h| owns(id, &h.contribs.borrow()))).cloned().collect();
    let app_ids: Vec<String> = each_app_half(|id, c| owns(id, c).then(|| id.to_owned()));
    let mut any = false;
    for id in ids.into_iter().chain(app_ids) {
        any |= wake(app, &id, Why::Use);
    }
    any
}

/// Wakes, now, each dormant plugin whose recorded contributions `owns` picks; true when one woke.
pub fn wake_owners(app: &mut App, owns: impl Fn(&Contribs) -> bool) -> bool {
    wake_owners_with_id(app, |_, c| owns(c))
}

/// Wakes, now, each dormant plugin whose recorded signals contain `signal`; true when one woke.
pub fn wake_signal(app: &mut App, signal: &str) -> bool {
    let ids: Vec<String> = app
        .plugins
        .dormant
        .asleep
        .iter()
        .filter(|(_, a)| a.record.signals.iter().any(|s| s == signal))
        .map(|(id, _)| id.clone())
        .collect();
    let mut any = false;
    for id in ids {
        any |= wake(app, &id, Why::Use);
    }
    any
}

/// The palette, the slash list or a menu is opening: any queued built-ins contributing to `kind`
/// are adopted at once, and dormant plugins whose rows in it answer a function (`enabled`,
/// `hidden`, `when`) start, so the rows it lists are complete even on a first launch.
pub fn wake_kind(app: &mut App, kind: &str, fns: &[&str]) -> bool {
    super::boot::doze_owed(app);
    let adopted = match kind {
        "commands" => super::boot::adopt_later_kinds(app, &["Command"]),
        "menu_items" => super::boot::adopt_later_kinds(app, &["MenuItem"]),
        _ => false,
    };
    let ids: Vec<String> = app
        .plugins
        .dormant
        .asleep
        .iter()
        .filter(|(id, a)| {
            let bundled = app.plugins.find(id).is_some_and(|i| app.plugins.list[i].tier == Tier::Bundled);
            crate::plugin_host::bridge::command_flags::record_needs_wake(id, bundled, kind, &a.record, fns)
        })
        .map(|(id, _)| id.clone())
        .collect();
    let mut woke = false;
    for id in ids {
        woke |= wake(app, &id, Why::Use);
    }
    adopted || woke
}

/// Whether dormant plugin `id`'s recorded contribution `key` of `kind` handed over function `name`.
pub fn recorded_fn(app: &App, id: &str, kind: &str, key: &str, name: &str) -> bool {
    rune::Tracked::untracked(&app.plugins).dormant.asleep.get(id).and_then(|a| a.record.window.get(kind)).is_some_and(|es| es.iter().any(|e| e.key == key && e.fns.iter().any(|f| f == name)))
}

/// The side region's New tab view or its `+` menu is opening: any queued or dormant plugins with
/// entries there (panels, `session.panel` rows) start, so the entries are the ones they offer.
pub fn wake_launchers(app: &mut App) -> bool {
    super::boot::doze_owed(app);
    let adopted = super::boot::adopt_later_kinds(app, &["Panel", "MenuItem", "Slot"]);
    // A plugin whose entries there are all in its record (`launcher_needs`) stays asleep: the
    // view lists them from it (`panels::asleep_launchers`), and opening one starts it. A launch
    // reaches this before its first frame, for a side panel saved on New tab
    // (`panels::sync_empty_side`).
    let ids: Vec<String> = app.plugins.dormant.asleep.iter().filter(|(_, a)| launcher_needs(&a.record)).map(|(id, _)| id.clone()).collect();
    let mut woke = false;
    for id in ids {
        woke |= wake(app, &id, Why::Use);
    }
    adopted || woke
}

/// A surface on screen asked dormant plugin `id` something only its VM answers: it starts in idle
/// time. Called from views, so it only marks and nudges the window's waker for the next poll.
fn want_at(app: &App, id: &str, to: Wait) {
    if wants(app, id, to) {
        let first = {
            let mut w = app.plugins.dormant.asked.borrow_mut();
            let empty = w.is_empty();
            push_once(&mut w, id, to);
            empty
        };
        if first && let Some(wake) = &*app.waker {
            wake();
        }
    }
}

pub fn want(app: &App, id: &str) {
    want_at(app, id, Wait::Idle);
}

/// [`want`] for a surface that shows dormant plugin `id`'s part now (a slot, a code block, a file
/// view, or an open New tab launcher list): it starts at the next turn, so the surface draws
/// without it for one frame at most.
pub fn want_now(app: &App, id: &str) {
    want_at(app, id, Wait::Next);
}

/// Whether asking dormant plugin `id` to start at `to` moves it.
fn wants(app: &App, id: &str, to: Wait) -> bool {
    // The debug plugin's slot is its bar, which draws nothing while it's hidden.
    if (id == "debug" && !super::first_screen::debug_bar_shown()) || super::engine::is_failed(app) { return false; }
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.dormant.asleep.get(id).is_some_and(|a| a.wait < to)
        || (to >= Wait::Next && plugins.is_deferred(id))
}

fn push_once(list: &mut Vec<(String, Wait)>, id: &str, to: Wait) {
    match list.iter_mut().find(|(x, _)| x == id) {
        Some((_, w)) => *w = (*w).max(to),
        None => list.push((id.to_owned(), to)),
    }
}

/// Whether session `session`'s side region is open on New tab (empty side strip, or adding a tab).
pub(super) fn shows_launchers(app: &App, session: &str) -> bool {
    let side_state = app.kernel.slots.get(&crate::panels::SIDE);
    // A subagent's page draws its root's strip (`App::panel_root`).
    let session = app.panel_root(session);
    let st = side_state.sessions.get(session);
    let side_open = if app.settings.shared_side_panel {
        side_state.shared_open.unwrap_or(false)
    } else {
        st.is_some_and(|st| st.visibility.open())
    };
    if !side_open {
        return false;
    }
    let has_side_tab = st.is_some_and(|st| {
        st.tab_state.tabs.all.iter().any(|k| st.tab_state.tabs.panes.get(k).copied().unwrap_or(crate::panels::SessionPane::Side) != crate::panels::SessionPane::Bottom)
    });
    !has_side_tab || side_state.adding.iter().any(|n| n.session_id == session)
}

/// The dormant plugins a session's screen draws, as `first_screen` decides for a launch: its
/// header slots (the debug bar's only while shown), its composer pills, the plugins with a tab in
/// the session, and the file viewers when it has a Files tab. A code block a plugin draws asks for
/// it as it shows ([`want_now`]); a link handler answers when a link is opened.
fn for_session(app: &App, session: &str, include_goal: bool) -> Vec<String> {
    let split_tabs = super::first_screen::shown_panel_tabs(app, session);
    let with_tabs: Vec<&str> = split_tabs.iter().map(|&(plugin, _)| plugin).collect();
    let file_instances: Vec<&str> = split_tabs.iter().filter_map(|&(plugin, inst)| (plugin == "file").then_some(inst)).collect();
    let mobile = app.narrow();
    let on_new_tab = !mobile && shows_launchers(app, session);
    let has = |a: &Asleep, kind: &str| a.record.window.get(kind).is_some_and(|es| !es.is_empty());

    app.plugins
        .dormant
        .asleep
        .iter()
        .filter(|(id, a)| {
            let slot = (id.as_str() == "debug" && super::first_screen::debug_bar_shown())
                || super::first_screen::record_slot_shown_for_session(app, id, session, &a.record);
            let launcher = on_new_tab && launcher_needs(&a.record);
            let mobile_panel = mobile && super::dormant_sweep::has_shown_mobile_panel(app, &a.record);
            let pills = has(a, "composer_pills") && super::event_wakes::composer_pill_needs_wake(app, id, session, include_goal);
            slot || pills || with_tabs.contains(&id.as_str()) || super::first_screen::needs_file_viewer(&a.record, &file_instances) || launcher || mobile_panel
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The window routes to session `session`: what its screen draws starts before its frame
/// (dormant `goal` wakes after `*app.route` commits `session`, or when `RapidRepeat` settles;
/// an already-running `goal` refreshes warmth for unconfirmed sessions).
pub fn wake_for_route(app: &mut App, session: &str) {
    super::event_wakes::prune_mismatched_badges(app);
    if !rune::Tracked::untracked(&app.plugins).dormant.asleep.contains_key("goal")
        && super::event_wakes::goal_needs_wake(app, session)
    {
        note_in_use(app, "goal");
    }
    super::boot::adopt_later_for_session(app, session);
    for id in for_session(app, session, false) {
        wake(app, &id, Why::Use);
    }
}

/// A session row was hovered or highlighted: what a session's screen draws starts ahead of the
/// click, one per turn ([`poll`]).
pub fn near_session(app: &App, session: &str) {
    if super::engine::is_failed(app) { return; }
    let mut asked = app.plugins.dormant.asked.borrow_mut();
    for id in for_session(app, session, true) {
        push_once(&mut asked, &id, Wait::Next);
    }
}

/// The sleeping plugins with a composer pill start from the next turn, one per turn: a launch
/// leaves them out of its first frame (`first_screen`). True when one was asked for.
pub fn want_pills(app: &App) -> bool {
    if super::engine::is_failed(app) { return false; }
    let mut asked = app.plugins.dormant.asked.borrow_mut();
    let session = app.active_session_id();
    let ids: Vec<&String> = app
        .plugins
        .dormant
        .asleep
        .iter()
        .filter(|(id, a)| {
            a.wait < Wait::Next
                && a.record.window.get("composer_pills").is_some_and(|es| !es.is_empty())
                && session.is_some_and(|s| super::event_wakes::composer_pill_needs_wake(app, id, s, true))
        })
        .map(|(id, _)| id)
        .collect();
    for id in &ids {
        push_once(&mut asked, id, Wait::Next);
    }
    !ids.is_empty()
}

/// Keeps server event `ty` from `server_id` for each dormant plugin that listened for it.
pub fn buffer_event(app: &App, server_id: &str, ty: &str, data: &std::sync::Arc<serde_json::Value>) {
    for a in app.plugins.dormant.asleep.values().filter(|a| a.record.events.iter().any(|p| ty.starts_with(p.as_str()))) {
        let mut events = a.events.borrow_mut();
        if events.len() >= KEPT_EVENTS && let Some((_, _, old)) = events.pop_front() {
            crate::plugin_host::drop_arc_value_off_ui(old);
        }
        events.push_back((server_id.to_owned(), ty.to_owned(), std::sync::Arc::clone(data)));
    }
}

/// Whether a dormant plugin listened for server event `ty`.
pub fn listens(app: &App, ty: &str) -> bool {
    rune::Tracked::untracked(&app.plugins)
        .dormant
        .asleep
        .values()
        .any(|a| a.record.events.iter().any(|p| ty.starts_with(p.as_str())))
}

pub use super::poll_state::DormantReadiness;

/// Untracked readiness query so `Wait::Idle` plugins waiting on `idle::AFTER` (or deferred while
/// `input_waiting`) arm a single keyed wake without defeating `PluginPollState::Quiescent`.
pub fn readiness(app: &App, input_waiting: bool) -> DormantReadiness {
    if super::engine::is_failed(app) { return DormantReadiness::Idle; }
    if super::boot::has_ready_asked(app) { return DormantReadiness::ReadyNow; }
    let d = &rune::Tracked::untracked(&app.plugins).dormant;
    let needs_surface = super::dormant_sweep::has_shown_dormant_settings(app)
        || super::event_wakes::has_shown_dormant_pane(app);
    let (mut any_next, mut any_idle) = (false, false);
    for (id, a) in &d.asleep {
        if a.wait == Wait::FirstUse || debug_held(id) { continue; }
        if a.wait == Wait::Next { any_next = true; break; }
        any_idle = true;
    }
    if !needs_surface && !any_next && !any_idle { return DormantReadiness::Idle; }
    if let Some(left) = crate::launch::trace::held() { return DormantReadiness::DueAfter(left.as_secs_f64()); }
    if needs_surface || any_next { return DormantReadiness::ReadyNow; }
    if input_waiting { return DormantReadiness::DueAfter(crate::idle::AFTER.as_secs_f64()); }
    let quiet = crate::idle::quiet_for();
    if quiet < crate::idle::AFTER { DormantReadiness::DueAfter((crate::idle::AFTER - quiet).as_secs_f64()) } else { DormantReadiness::ReadyNow }
}

/// Syncs this window's unique keyed dormant wake for `readiness` and returns the armed `tx.clock()` deadline.
pub(crate) fn sync_idle_wake(app: &App, readiness: DormantReadiness, tx: &mut Tx) -> Option<f64> {
    rune::Tracked::untracked(&app.plugins).dormant.idle_wake.sync(readiness, tx)
}

fn kick_precompiles(app: &App, wait: Wait, now: rune::time::Instant) {
    let slots = super::precompile::available_slots(app);
    if slots == 0 { return; }
    let to_start: Vec<String> = rune::Tracked::untracked(&app.plugins)
        .dormant
        .asleep
        .iter()
        .filter(|(id, a)| a.wait == wait && !debug_held(id) && super::precompile::needs(app, id))
        .take(slots)
        .map(|(id, _)| id.clone())
        .collect();
    for cid in to_start {
        super::precompile::start(app, &cid, now);
    }
}

fn arm_next_wake(app: &App, tx: &mut Tx, now: rune::time::Instant, idle_delay: Duration) {
    let has_slot = super::precompile::available_slots(app) > 0;
    let pool_wait = if has_slot { None } else { super::precompile::pool_wait(app, now) };
    let (mut next_ready, mut idle_ready, mut min_wait): (bool, bool, Option<Duration>) = (false, false, None);
    for (id, a) in &rune::Tracked::untracked(&app.plugins).dormant.asleep {
        if a.wait == Wait::FirstUse || debug_held(id) {
            continue;
        }
        if a.wait == Wait::Next {
            let wait_rem = super::precompile::remaining_wait(app, id, now)
                .or_else(|| (!has_slot && super::precompile::needs(app, id)).then_some(pool_wait).flatten());
            if let Some(rem) = wait_rem {
                min_wait = Some(min_wait.map_or(rem, |cur| cur.min(rem)));
            } else {
                next_ready = true;
                break;
            }
        } else if !super::precompile::is_in_flight(app, id) && (has_slot || !super::precompile::needs(app, id)) {
            idle_ready = true;
        }
    }
    let deferred_idle = !next_ready && min_wait.is_none() && idle_ready && !idle_delay.is_zero();
    let _ = sync_idle_wake(app, if deferred_idle { DormantReadiness::DueAfter(idle_delay.as_secs_f64()) } else { DormantReadiness::Idle }, tx);
    if next_ready || (min_wait.is_none() && idle_ready && idle_delay.is_zero()) {
        tx.wake_after(Duration::ZERO);
    } else if let Some(rem) = min_wait {
        tx.wake_after(rem);
    }
}

fn step_wait(app: &mut App, tx: &mut Tx, wait: Wait, why: Why, now: rune::time::Instant) -> (bool, bool) {
    if wait != Wait::Next {
        kick_precompiles(app, wait, now);
    }
    let pool_wait = (wait == Wait::Next && super::precompile::available_slots(app) == 0)
        .then(|| super::precompile::pool_wait(app, now))
        .flatten();
    let (mut any, mut ready_id, mut min_wait): (bool, Option<String>, Option<Duration>) = (false, None, None);
    for (id, a) in &rune::Tracked::untracked(&app.plugins).dormant.asleep {
        if a.wait != wait || debug_held(id) {
            continue;
        }
        any = true;
        if wait == Wait::Next {
            if let Some(rem) = super::precompile::remaining_wait(app, id, now) {
                min_wait = Some(min_wait.map_or(rem, |cur| cur.min(rem)));
                continue;
            }
            if super::precompile::needs(app, id)
                && let Some(rem) = pool_wait
            {
                min_wait = Some(min_wait.map_or(rem, |cur| cur.min(rem)));
                continue;
            }
        } else if super::precompile::is_in_flight(app, id) || super::precompile::needs(app, id) {
            continue;
        }
        if ready_id.is_none() {
            ready_id = Some(id.clone());
        }
    }
    let Some(rid) = ready_id else {
        if let Some(rem) = min_wait {
            tx.wake_after(rem);
        }
        return (any, false);
    };
    // In pieces, one a turn: its app half first, then the rest (`wake`), so input arriving
    // meanwhile waits for one piece, not the whole start.
    if (wait == Wait::Idle || !crate::headless()) && super::lifecycle::start_app_half(app, &rid) {
        tx.wake_after(Duration::ZERO);
        return (true, false);
    }
    wake(app, &rid, why);
    arm_next_wake(app, tx, now, Duration::ZERO);
    (true, true)
}

/// Each turn: precompiles sleeping plugins off-thread and starts at most one ready plugin per
/// turn, none while input waits; a near one once ready (or after its fallback deadline), others
/// once quiet for [`crate::idle::AFTER`].
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    if super::engine::is_failed(app) { let _ = sync_idle_wake(app, DormantReadiness::Idle, tx); return false; }
    // Borrowed untracked so taking an empty queue or re-hovering never marks `app.plugins` dirty.
    let asked = {
        let mut q = rune::Tracked::untracked(&app.plugins).dormant.asked.borrow_mut();
        if q.is_empty() { Vec::new() } else { std::mem::take(&mut *q) }
    };
    for (id, to) in &asked {
        let should_bump = rune::Tracked::untracked(&app.plugins)
            .dormant
            .asleep
            .get(id)
            .is_some_and(|a| a.wait < *to);
        if should_bump && let Some(a) = app.plugins.dormant.asleep.get_mut(id) {
            a.wait = *to;
        }
    }
    if super::boot::adopt_asked_later(app, asked, tx) {
        arm_next_wake(app, tx, rune::time::now(), Duration::ZERO);
        return true;
    }
    let needs_settings = super::dormant_sweep::has_shown_dormant_settings(app);
    if rune::Tracked::untracked(&app.plugins).dormant.asleep.is_empty() && !needs_settings {
        let _ = sync_idle_wake(app, DormantReadiness::Idle, tx);
        return false;
    }
    // A launch trace's hold (`--launch-trace-hold`): nothing sleeping starts until it's over.
    if let Some(left) = crate::launch::trace::held() {
        let held_work = needs_settings
            || super::event_wakes::has_shown_dormant_pane(app)
            || rune::Tracked::untracked(&app.plugins).dormant.asleep.iter().any(|(id, a)| a.wait > Wait::FirstUse && !debug_held(id));
        let _ = sync_idle_wake(app, if held_work { DormantReadiness::DueAfter(left.as_secs_f64()) } else { DormantReadiness::Idle }, tx);
        return false;
    }
    let now = rune::time::now();
    if needs_settings && wake_settings(app) {
        arm_next_wake(app, tx, now, Duration::ZERO);
        return true;
    }
    if super::event_wakes::wake_shown_pane_plugins(app) {
        arm_next_wake(app, tx, now, Duration::ZERO);
        return true;
    }
    // Kick off speculative off-thread precompiles even while pointer input is active so hovered
    // sessions' bundles are already decoded before the user stops moving the cursor.
    kick_precompiles(app, Wait::Next, now);
    if tx.input_waiting() {
        arm_next_wake(app, tx, now, crate::idle::AFTER);
        return false;
    }
    let (any_next, woke_next) = step_wait(app, tx, Wait::Next, Why::Near, now);
    if any_next {
        return woke_next;
    }
    let any_idle = rune::Tracked::untracked(&app.plugins)
        .dormant
        .asleep
        .iter()
        .any(|(id, a)| a.wait == Wait::Idle && !debug_held(id));
    if !any_idle {
        let _ = sync_idle_wake(app, DormantReadiness::Idle, tx);
        return false;
    }
    let quiet = crate::idle::quiet_for();
    if quiet < crate::idle::AFTER {
        let _ = sync_idle_wake(app, DormantReadiness::DueAfter((crate::idle::AFTER - quiet).as_secs_f64()), tx);
        return false;
    }
    let _ = sync_idle_wake(app, DormantReadiness::Idle, tx);
    step_wait(app, tx, Wait::Idle, Why::Idle, now).1
}

/// The language changed: records in the old one name things in it, so every dormant plugin starts
/// in idle time and records itself again.
pub fn locale_changed(app: &mut App) {
    for a in app.plugins.dormant.asleep.values_mut() {
        a.wait = a.wait.max(Wait::Idle);
    }
}
