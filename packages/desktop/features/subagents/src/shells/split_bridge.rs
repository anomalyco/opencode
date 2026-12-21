//! Safe function-pointer hook table, load-state tracking, and pending-intent buffer for the lazy
//! `subagent_shells` WebAssembly chunk (`shells::{view, wire, capsule, follow, tail, wake}`,
//! detail drawer, output followers, and `activity::step`). Compiled strictly under
//! `target_arch = "wasm32"` (`opencode-feature-subagents` has no `build.rs` check-cfg for split
//! web builds); native builds bypass this module completely.

#![forbid(unsafe_code)]

use std::{any::Any, cell::{Cell, RefCell}};
use opencode_kit::model::Part;
use rune::{El, KeyEvent, Tx};
use serde_json::Value;
use session_view::palette::Pal;
use super::{FollowStampVersions, PollChange, Shell, Shells, SubagentReply, assistant_step, follow_stamp_parts, replace, retain_running_with, retain_scoped_vecs, retire, tail_impl};
use crate::{SubagentsHost, activity::{Event, Kind, Work}, jobs::{Media, Script}};

const MAX_PENDING_LISTS: usize = 32;
const MAX_LIST_EPOCHS: usize = 32;

/// Load lifecycle mirrored from `opencode-desktop`'s `subagent_shells` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

/// Deferred interactive activity-panel intent preserved while `subagent_shells` downloads.
pub enum PendingUi {
    OpenList { scope: String, session: String },
    OpenScript { scope: String, session: String, script: Script },
    SelectShell { scope: String, session: String, shell: Shell },
    ScriptSelected { scope: String, session: String, script: Script, code: String, now: i64 },
}

impl PendingUi {
    pub fn scope_and_session(&self) -> (&str, &str) { match self { Self::OpenList { scope, session } | Self::OpenScript { scope, session, .. } | Self::SelectShell { scope, session, .. } | Self::ScriptSelected { scope, session, .. } => (scope, session) } }
}

struct FollowCheck { versions: FollowStampVersions, scope: String, session: String }
struct PendingState { ui: Option<PendingUi>, follow: Option<(String, String)>, follow_check: Option<FollowCheck>, list_probes: Vec<(String, String)>, list_epochs: Vec<(String, u64)> }
impl PendingState { const fn new() -> Self { Self { ui: None, follow: None, follow_check: None, list_probes: Vec::new(), list_epochs: Vec::new() } } }

type TailOut = (tail_impl::Tail, Vec<tail_impl::TailEffect>);
#[derive(Clone, Copy)]
struct ShellsHooks {
    capsule_seen: fn(&Shells, &str) -> bool, timers_quiet: fn(&Shells, i64, f64) -> bool, work: fn(&dyn SubagentsHost) -> Work,
    dispatch: fn(&mut dyn SubagentsHost, Event), set_open: fn(&mut dyn SubagentsHost, bool), list: fn(&mut dyn SubagentsHost, &str),
    event: fn(&mut dyn SubagentsHost, &str, &Value) -> bool, apply_reply: fn(&mut dyn SubagentsHost, SubagentReply),
    sync_capsule: fn(&dyn SubagentsHost, Option<&str>) -> bool, poll: fn(&mut dyn SubagentsHost, &mut Tx) -> PollChange,
    tail_start: fn(bool) -> TailOut, tail_resume: fn(tail_impl::Text, bool, bool) -> TailOut, tail_step: fn(tail_impl::Tail, tail_impl::TailEvent) -> TailOut,
    view_row_of: fn(&dyn Any, &Pal, &Shell, f32) -> El, view_script_row: fn(&dyn Any, &Pal, &Script, f32) -> El,
    view_media_row: fn(&dyn Any, &Pal, &Media, f32) -> El, view_media_detail: fn(&Media) -> Option<String>,
    view_stop_on_delete: fn(&mut dyn SubagentsHost, &str, Kind, &KeyEvent, &mut Tx) -> bool, view_badge_w: fn(&str) -> f32,
    view_panel_end_w: fn(f32) -> f32, view_max_time_w: for<'a> fn(i64, &'a mut (dyn Iterator<Item = i64> + 'a)) -> f32,
    view_end: fn(&dyn Any, &Pal, &str, Kind, Option<i64>, f32) -> El, view_panel: fn(&dyn Any, &Pal, &str) -> Option<El>,
    view_open_script: fn(&mut dyn SubagentsHost, Script, &mut Tx), view_one_line: fn(&str) -> String,
}

thread_local! {
    static HOOKS: Cell<Option<ShellsHooks>> = const { Cell::new(None) };
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static FRESH_PENDING_UI: Cell<bool> = const { Cell::new(false) };
    static NEXT_LIST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static PENDING: RefCell<PendingState> = const { RefCell::new(PendingState::new()) };
}

fn wake_host() { if let Some(wake) = HOST_WAKE.get() { wake(); } }
fn request_load_if_idle() { if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) { wake_host(); } }
fn bump_epoch(epochs: &mut Vec<(String, u64)>, scope: &str) {
    let next = NEXT_LIST_EPOCH.get().wrapping_add(1).max(1); NEXT_LIST_EPOCH.set(next);
    if let Some((_, ep)) = epochs.iter_mut().find(|(s, _)| s == scope) { *ep = next; return; }
    if epochs.len() >= MAX_LIST_EPOCHS { epochs.remove(0); } epochs.push((scope.to_owned(), next));
}
fn clear_requests_if_idle() {
    let (cl, cr, cur) = (LOAD_REQ.replace(false), RETRY_REQ.replace(false), LOAD_STATE.get());
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false }) || ((cl || cr) && cur == LoadState::Idle) { LOAD_STATE.set(LoadState::Idle); NEEDS_DRIVER_RESET.set(true); }
}
fn request_load_or_retry() {
    match LOAD_STATE.get() {
        LoadState::Idle => if !LOAD_REQ.replace(true) { wake_host(); },
        LoadState::Failed { stale: false } => request_retry(),
        LoadState::Loading | LoadState::Ready | LoadState::Failed { stale: true } => {}
    }
}

pub fn register_host(wake: fn()) { HOST_WAKE.set(Some(wake)); }
pub fn set_state(next: LoadState) { let cur = LOAD_STATE.get(); if cur != next && cur != LoadState::Ready && (!matches!(cur, LoadState::Failed { stale: true }) || next == LoadState::Ready) { LOAD_STATE.set(next); } }
pub fn load_state() -> LoadState { LOAD_STATE.get() }
pub fn is_ready() -> bool { HOOKS.get().is_some() }
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }
pub fn take_fresh_pending_ui() -> bool { FRESH_PENDING_UI.replace(false) }
pub fn has_pending_ui() -> bool { PENDING.with(|c| c.borrow().ui.is_some()) }
pub fn has_pending_ui_for(session: &str) -> bool { PENDING.with(|c| c.borrow().ui.as_ref().is_some_and(|u| u.scope_and_session().1 == session)) }
pub fn has_pending_load() -> bool { PENDING.with(|c| { let p = c.borrow(); p.ui.is_some() || p.follow.is_some() }) }
pub fn clear_list_epochs() { PENDING.with(|c| c.borrow_mut().list_epochs.clear()); }
pub fn take_pending_list_probes() -> Vec<(String, String)> { PENDING.with(|c| std::mem::take(&mut c.borrow_mut().list_probes)) }
pub fn list_epoch(scope: &str) -> u64 { PENDING.with(|c| c.borrow().list_epochs.iter().find(|(s, _)| s == scope).map_or(0, |(_, ep)| *ep)) }
pub fn take_pending_ui() -> Option<PendingUi> { PENDING.with(|c| { let mut p = c.borrow_mut(); p.follow = None; p.ui.take() }) }
pub fn take_requests() -> (bool, bool) { let load = LOAD_REQ.replace(false); let retry = RETRY_REQ.replace(false); (load, retry) }
pub fn needs_poll() -> bool { has_request() || NEEDS_DRIVER_RESET.get() || LOAD_STATE.get() == LoadState::Loading || PENDING.with(|c| { let p = c.borrow(); p.ui.is_some() || p.follow.is_some() || !p.list_probes.is_empty() }) }
pub fn prune_follow_if_mismatch(scope: &str, session: Option<&str>, same: impl Fn(&str, &str) -> bool) {
    if let Some((s, sid)) = PENDING.with(|c| c.borrow().follow.clone()) && !session.is_some_and(|cur| cur == sid && same(&s, scope)) { clear_pending_follow(); }
}
pub fn request_retry() {
    if matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) { let (pr, pl) = (RETRY_REQ.replace(true), LOAD_REQ.replace(true)); if !pr || !pl { wake_host(); } }
}
pub fn cancel_pending_ui() -> bool { let (had, empty) = PENDING.with(|c| { let mut p = c.borrow_mut(); (p.ui.take().is_some(), p.follow.is_none()) }); if had && empty { clear_requests_if_idle(); } had }
pub fn clear_pending_follow() { if PENDING.with(|c| { let mut p = c.borrow_mut(); p.follow.take().is_some() && p.ui.is_none() }) { clear_requests_if_idle(); } }
pub fn cancel_all_pending() { FRESH_PENDING_UI.set(false); PENDING.with(|c| { let mut p = c.borrow_mut(); p.ui = None; p.follow = None; p.follow_check = None; }); clear_requests_if_idle(); }
pub fn reset_on_close() { cancel_all_pending(); PENDING.with(|c| { let mut p = c.borrow_mut(); p.list_probes.clear(); p.list_epochs.clear(); }); }

fn clear_scope(scope: &str, same_scope: impl Fn(&str, &str) -> bool, drop_follow: bool) {
    let (mut probes, scopes, fs, cs) = PENDING.with(|c| {
        let mut p = c.borrow_mut();
        (std::mem::take(&mut p.list_probes), p.list_epochs.iter().map(|(s, _)| s.clone()).collect::<Vec<_>>(),
            drop_follow.then(|| p.follow.as_ref().map(|(s, _)| s.clone())).flatten(),
            drop_follow.then(|| p.follow_check.as_ref().map(|f| f.scope.clone())).flatten())
    });
    probes.retain(|(s, _)| !same_scope(s, scope));
    let matched: Vec<String> = scopes.into_iter().filter(|s| s != scope && same_scope(s, scope)).collect();
    let (rm_f, rm_c) = (fs.as_deref().is_some_and(|s| same_scope(s, scope)), cs.as_deref().is_some_and(|s| same_scope(s, scope)));
    if PENDING.with(|c| {
        let mut p = c.borrow_mut();
        probes.extend(std::mem::take(&mut p.list_probes)); p.list_probes = probes;
        bump_epoch(&mut p.list_epochs, scope);
        for s in matched { bump_epoch(&mut p.list_epochs, &s); }
        if rm_f && p.follow.as_ref().zip(fs.as_ref()).is_some_and(|((a, _), b)| a == b) { p.follow = None; }
        if rm_c && p.follow_check.as_ref().zip(cs.as_ref()).is_some_and(|(a, b)| a.scope == *b) { p.follow_check = None; }
        rm_f && p.ui.is_none() && p.follow.is_none()
    }) { clear_requests_if_idle(); }
}
pub fn forget_server(scope: &str, same_scope: impl Fn(&str, &str) -> bool) { clear_scope(scope, same_scope, true); }

/// Applies a lightweight `/api/shell` probe response without forming a `dyn SubagentsHost` vtable.
pub fn apply_listed_probe(shells: &mut Shells, scope: &str, directory: &str, value: &Value, same_scope: impl Fn(&str, &str) -> bool) {
    let dir = value["location"]["directory"].as_str().unwrap_or(directory);
    let list: Vec<Shell> = value["data"].as_array().into_iter().flatten().filter(|i| i["status"] == "running").filter_map(|i| parse_shell(i, dir)).collect();
    let _removed = retain_scoped_vecs(&mut shells.running, &mut shells.running_scopes, |s, r| !(same_scope(s, scope) && r.directory == directory));
    for sh in list { shells.push_running_scoped(scope.to_owned(), sh); }
    if !shells.listed.iter().any(|(s, d)| d == directory && same_scope(s, scope)) { shells.listed.insert((scope.to_owned(), directory.to_owned())); }
}

pub fn list_if_ready(h: &mut dyn SubagentsHost, dir: &str) { if let Some(k) = HOOKS.get() { (k.list)(h, dir); } }
pub fn apply_shell_reply(h: &mut dyn SubagentsHost, reply: SubagentReply) { if let Some(k) = HOOKS.get() { (k.apply_reply)(h, reply); } }
pub fn replay_ui(h: &mut dyn SubagentsHost, tx: &mut Tx, ui: PendingUi) {
    let Some(k) = HOOKS.get() else { return };
    match ui { PendingUi::OpenList { .. } => (k.set_open)(h, true), PendingUi::OpenScript { script, .. } => (k.view_open_script)(h, script, tx), PendingUi::SelectShell { shell, .. } => (k.dispatch)(h, Event::Selected(shell)), PendingUi::ScriptSelected { script, code, now, .. } => (k.dispatch)(h, Event::ScriptSelected { script, code, now }) }
}
/// Installs the live `ShellsHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: SubagentsHost + 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
    LOAD_REQ.set(false); RETRY_REQ.set(false); NEEDS_DRIVER_RESET.set(false); FRESH_PENDING_UI.set(false);
    PENDING.with(|c| c.borrow_mut().follow_check = None);
    set_state(LoadState::Ready);
}

fn parse_shell(info: &Value, dir: &str) -> Option<Shell> {
    Some(Shell { id: info["id"].as_str()?.to_owned(), session: info["metadata"]["sessionID"].as_str().unwrap_or("").to_owned(), call: info["metadata"]["callID"].as_str().unwrap_or("").to_owned(), command: info["command"].as_str().unwrap_or("").to_owned(), started: info["time"]["started"].as_i64().unwrap_or(0), directory: dir.to_owned() })
}
fn active_scope_session(h: &dyn SubagentsHost) -> Option<(String, String)> { (h.background_activity_enabled() && h.active_route_matches_server()).then(|| h.active_session_id().map(|s| (h.server_scope().to_owned(), s.to_owned()))).flatten() }
fn set_pending_ui(h: &mut dyn SubagentsHost, next: PendingUi) { FRESH_PENDING_UI.set(PENDING.with(|c| c.borrow_mut().ui.replace(next).is_none())); h.on_activity_open_changed(true); FRESH_PENDING_UI.set(false); request_load_or_retry(); }
fn has_open_followable_shell(host: &dyn SubagentsHost, session: &str) -> bool {
    let Some(t) = host.transcript(session) else { return false };
    t.messages.iter().rev().any(|m| assistant_step(m).is_some_and(|a| a.parts.iter().any(|p| match p {
        Part::Tool(tool) if tool.name == "shell" => {
            let call = session_view::tools::Call::from_payload(&tool.id, &tool.name, &tool.status, &tool.payload);
            session_view::tools::shell_follow(&call, |_| false).is_some() && host.is_shell_console_open(&call)
        }
        _ => false,
    })))
}

pub(super) fn capsule_seen(shells: &Shells, session: &str) -> bool { HOOKS.get().is_some_and(|h| (h.capsule_seen)(shells, session)) }
pub(super) fn timers_quiet(shells: &Shells, now_ms: i64, now_clock: f64) -> bool { HOOKS.get().is_none_or(|h| (h.timers_quiet)(shells, now_ms, now_clock)) }
pub(super) fn on_forget_lists(host: &dyn SubagentsHost, scope: &str) { if HOOKS.get().is_none() { clear_scope(scope, |a, b| host.same_server_scope(a, b), false); } }
pub fn work(host: &dyn SubagentsHost) -> Work { HOOKS.get().map_or_else(Work::default, |h| (h.work)(host)) }
pub fn sync_capsule(host: &dyn SubagentsHost, active_session: Option<&str>) -> bool { HOOKS.get().is_some_and(|h| (h.sync_capsule)(host, active_session)) }
pub fn dispatch(host: &mut dyn SubagentsHost, event: Event) {
    if let Some(h) = HOOKS.get() { (h.dispatch)(host, event); return; }
    match event {
        Event::Toggled(open) => set_open(host, open),
        Event::Back => if cancel_pending_ui() { host.on_activity_open_changed(false); },
        Event::Selected(shell) => if let Some((scope, session)) = active_scope_session(host) { set_pending_ui(host, PendingUi::SelectShell { scope, session, shell }); },
        Event::ScriptSelected { script, code, now } => if let Some((scope, session)) = active_scope_session(host) { set_pending_ui(host, PendingUi::ScriptSelected { scope, session, script, code, now }); },
        _ => {}
    }
}
pub fn set_open(host: &mut dyn SubagentsHost, open: bool) {
    if let Some(h) = HOOKS.get() { (h.set_open)(host, open); return; }
    if !open { if cancel_pending_ui() { host.on_activity_open_changed(false); } return; }
    if let Some((scope, session)) = active_scope_session(host) && crate::live_counts(host, &session) != (0, 0, 0) { set_pending_ui(host, PendingUi::OpenList { scope, session }); }
}
pub fn list(host: &mut dyn SubagentsHost, directory: &str) {
    if let Some(h) = HOOKS.get() { (h.list)(host, directory); return; }
    if directory.is_empty() || !host.is_live() { return; }
    let scope = host.server_scope().to_owned();
    if host.shells().listed.iter().any(|(s, d)| d == directory && host.same_server_scope(s, &scope)) { return; }
    if PENDING.with(|c| {
        let mut p = c.borrow_mut();
        if p.list_probes.iter().any(|(s, d)| s.as_str() == scope.as_str() && d.as_str() == directory) { return false; }
        if p.list_probes.len() >= MAX_PENDING_LISTS { p.list_probes.remove(0); }
        p.list_probes.push((scope, directory.to_owned())); true
    }) { wake_host(); }
}
pub fn event(host: &mut dyn SubagentsHost, ty: &str, data: &Value) -> bool {
    if let Some(h) = HOOKS.get() { return (h.event)(host, ty, data); }
    match ty {
        "shell.created" if data["info"]["status"] == "running" => {
            let (info, session) = (&data["info"], data["info"]["metadata"]["sessionID"].as_str().unwrap_or(""));
            let dir = data["eventLocation"]["directory"].as_str().filter(|d| !d.is_empty()).or_else(|| data["location"]["directory"].as_str().filter(|d| !d.is_empty()))
                .map(str::to_owned).or_else(|| host.session_info(session).map(|i| i.directory.clone())).unwrap_or_default();
            let Some(sh) = parse_shell(info, &dir) else { return false };
            let scope = host.server_scope().to_owned();
            let _rm = retain_running_with(host, |h, s, r| !(r.id == sh.id && h.same_server_scope(s, &scope)));
            host.shells_mut().push_running_scoped(scope, sh); true
        }
        "shell.exited" | "shell.deleted" => data["id"].as_str().is_some_and(|id| retire(host, id)),
        _ => false,
    }
}
pub fn apply_reply(host: &mut dyn SubagentsHost, reply: SubagentReply) {
    let reply = match reply { SubagentReply::Jobs { attempt, result } => { crate::jobs::listed(host, attempt, result); return; } SubagentReply::None => return, other => other };
    if let Some(h) = HOOKS.get() { (h.apply_reply)(host, reply); return; }
    if let SubagentReply::Listed { scope, directory, shells } = reply { replace(host, &scope, &directory, shells); }
}
pub fn poll(host: &mut dyn SubagentsHost, tx: &mut Tx) -> PollChange {
    if let Some(h) = HOOKS.get() { return (h.poll)(host, tx); }
    if host.shells().activity.is_open() { request_load_if_idle(); return PollChange::None; }
    if !tx.window_visible() { return PollChange::None; }
    let (versions, scope) = (follow_stamp_parts(host), host.server_scope());
    let Some(session) = host.active_route_matches_server().then(|| host.active_session_id()).flatten() else {
        clear_pending_follow(); if NEEDS_DRIVER_RESET.get() { wake_host(); } return PollChange::None;
    };
    if let Some(v) = versions && PENDING.with(|c| c.borrow().follow_check.as_ref().is_some_and(|f| f.versions == v && f.scope == scope && f.session == session)) { return PollChange::None; }
    let (found, sc, sid) = (has_open_followable_shell(host, session), scope.to_owned(), session.to_owned());
    let reset = PENDING.with(|c| {
        let mut p = c.borrow_mut();
        p.follow_check = versions.map(|v| FollowCheck { versions: v, scope: sc.clone(), session: sid.clone() });
        if found { p.follow = Some((sc, sid)); false } else { p.follow.take().is_some() && p.ui.is_none() }
    });
    if found { request_load_if_idle(); } else if reset { clear_requests_if_idle(); if NEEDS_DRIVER_RESET.get() { wake_host(); } }
    PollChange::None
}

pub mod tail {
    pub use super::super::tail_impl::{Page, ReadPhase, Tail, TailEffect, TailEvent, Text};
    pub fn start(running: bool) -> (Tail, Vec<TailEffect>) { match super::HOOKS.get() { Some(h) => (h.tail_start)(running), None => (Tail::Complete { text: Text::default() }, Vec::new()) } }
    pub fn resume(text: Text, complete: bool, running: bool) -> (Tail, Vec<TailEffect>) { match super::HOOKS.get() { Some(h) => (h.tail_resume)(text, complete, running), None => (Tail::Complete { text }, Vec::new()) } }
    pub fn step(state: Tail, event: TailEvent) -> (Tail, Vec<TailEffect>) { match super::HOOKS.get() { Some(h) => (h.tail_step)(state, event), None => (state, Vec::new()) } }
}

pub mod view {
    use rune::{El, KeyEvent, Tx};
    use session_view::palette::Pal;
    use super::{HOOKS, PendingUi, Shell, active_scope_session, request_load_if_idle, set_pending_ui};
    pub use super::super::view_impl::COMMAND;
    pub(crate) use super::super::view_impl::{END_GAP_EXTRA, TITLE_FADE_EM};
    use crate::{SubagentsHost, activity::Kind, jobs::{Media, Script}};
    pub fn row_of<H: SubagentsHost + 'static>(h: &H, p: &Pal, sh: &Shell, w: f32) -> El { HOOKS.get().map_or_else(|| { request_load_if_idle(); rune::el() }, |k| (k.view_row_of)(h, p, sh, w)) }
    pub fn script_row<H: SubagentsHost + 'static>(h: &H, p: &Pal, sc: &Script, w: f32) -> El { HOOKS.get().map_or_else(|| { request_load_if_idle(); rune::el() }, |k| (k.view_script_row)(h, p, sc, w)) }
    pub fn media_row<H: SubagentsHost + 'static>(h: &H, p: &Pal, m: &Media, w: f32) -> El { HOOKS.get().map_or_else(|| { request_load_if_idle(); rune::el() }, |k| (k.view_media_row)(h, p, m, w)) }
    pub(crate) fn media_detail(m: &Media) -> Option<String> { HOOKS.get().and_then(|k| (k.view_media_detail)(m)) }
    pub(crate) fn stop_on_delete(h: &mut dyn SubagentsHost, key: &str, kind: Kind, ev: &KeyEvent, tx: &mut Tx) -> bool { HOOKS.get().is_some_and(|k| (k.view_stop_on_delete)(h, key, kind, ev, tx)) }
    pub(crate) fn badge_w(name: &str) -> f32 { HOOKS.get().map_or(0.0, |k| (k.view_badge_w)(name)) }
    pub(crate) fn max_time_w(clock: i64, mut starts: impl Iterator<Item = i64>) -> f32 { HOOKS.get().map_or(0.0, |k| (k.view_max_time_w)(clock, &mut starts)) }
    pub(crate) fn panel_end_w(w: f32) -> f32 { HOOKS.get().map_or(0.0, |k| (k.view_panel_end_w)(w)) }
    pub fn end<H: SubagentsHost + 'static>(h: &H, p: &Pal, key: &str, kind: Kind, ms: Option<i64>, w: f32) -> El { HOOKS.get().map_or_else(|| { request_load_if_idle(); rune::el() }, |k| (k.view_end)(h, p, key, kind, ms, w)) }
    pub fn panel<H: SubagentsHost + 'static>(h: &H, p: &Pal, id: &str) -> Option<El> { HOOKS.get().map_or_else(|| { request_load_if_idle(); None }, |k| (k.view_panel)(h, p, id)) }
    pub fn open_script(h: &mut dyn SubagentsHost, script: Script, tx: &mut Tx) {
        if let Some(k) = HOOKS.get() { (k.view_open_script)(h, script, tx); return; }
        tx.instant(); if let Some((scope, session)) = active_scope_session(h) { set_pending_ui(h, PendingUi::OpenScript { scope, session, script }); }
    }
    pub fn one_line(command: &str) -> String { HOOKS.get().map_or_else(|| command.to_owned(), |k| (k.view_one_line)(command)) }
}

mod cold {
    use std::any::Any;
    use rune::El;
    use session_view::palette::Pal;
    use super::super::{Shell, Shells, apply_reply_non_jobs, dispatch_impl, event_impl, list_impl, poll_impl, set_open_impl, sync_capsule_impl, tail_impl, view_impl, work_impl};
    use super::{Kind, Media, Script, ShellsHooks, SubagentsHost};
    fn row_of<H: SubagentsHost + 'static>(h: &dyn Any, p: &Pal, sh: &Shell, w: f32) -> El { h.downcast_ref::<H>().map_or_else(rune::el, |s| view_impl::row_of(s, p, sh, w)) }
    fn script_row<H: SubagentsHost + 'static>(h: &dyn Any, p: &Pal, sc: &Script, w: f32) -> El { h.downcast_ref::<H>().map_or_else(rune::el, |s| view_impl::script_row(s, p, sc, w)) }
    fn media_row<H: SubagentsHost + 'static>(h: &dyn Any, p: &Pal, m: &Media, w: f32) -> El { h.downcast_ref::<H>().map_or_else(rune::el, |s| view_impl::media_row(s, p, m, w)) }
    fn end<H: SubagentsHost + 'static>(h: &dyn Any, p: &Pal, k: &str, kind: Kind, ms: Option<i64>, w: f32) -> El { h.downcast_ref::<H>().map_or_else(rune::el, |s| view_impl::end(s, p, k, kind, ms, w)) }
    fn panel<H: SubagentsHost + 'static>(h: &dyn Any, p: &Pal, id: &str) -> Option<El> { h.downcast_ref::<H>().and_then(|s| view_impl::panel(s, p, id)) }
    pub(super) fn build<H: SubagentsHost + 'static>() -> ShellsHooks {
        ShellsHooks {
            capsule_seen: Shells::capsule_seen_impl, timers_quiet: Shells::timers_quiet_impl, work: work_impl, dispatch: dispatch_impl,
            set_open: set_open_impl, list: list_impl, event: event_impl, apply_reply: apply_reply_non_jobs, sync_capsule: sync_capsule_impl,
            poll: poll_impl, tail_start: tail_impl::start, tail_resume: tail_impl::resume, tail_step: tail_impl::step,
            view_row_of: row_of::<H>, view_script_row: script_row::<H>, view_media_row: media_row::<H>, view_media_detail: view_impl::media_detail,
            view_stop_on_delete: view_impl::stop_on_delete, view_badge_w: view_impl::badge_w, view_panel_end_w: view_impl::panel_end_w,
            view_max_time_w: |clock, starts| view_impl::max_time_w(clock, starts), view_end: end::<H>, view_panel: panel::<H>,
            view_open_script: view_impl::open_script, view_one_line: view_impl::one_line,
        }
    }
}
