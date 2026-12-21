//! A subagent steered by later calls: each call that names the same child gets its own window
//! of the child's work. A call's window opens when the call began and closes when the child next
//! ended, or when the next call to it began, whichever came first; a call cut short by the next
//! is Steered.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kit::model::{Assistant, Message, NoticeKind, Part, ToolPart, ToolStatus, Transcript};

static NEXT_LIVE_TIMER_ID: AtomicU64 = AtomicU64::new(1);
use rune::{LiveText, Tx};
use session_view::activity::tiles::{SubagentTimer, format_live_time, time_slot_tier};

use super::{AgentRowsHost, ClockWake, KEEP, Live, PollFastState, Run, SESSIONS_CAP, State, first_line, step_of_summary};

trait PairKey { fn parts(&self) -> (&str, &str); }
impl PairKey for (String, String) { #[inline] fn parts(&self) -> (&str, &str) { (self.0.as_str(), self.1.as_str()) } }
impl PairKey for (&str, &str) { #[inline] fn parts(&self) -> (&str, &str) { (self.0, self.1) } }
impl<'a> Borrow<dyn PairKey + 'a> for (String, String) { #[inline] fn borrow(&self) -> &(dyn PairKey + 'a) { self } }
impl PartialEq for dyn PairKey + '_ { #[inline] fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() } }
impl Eq for dyn PairKey + '_ {}
impl Hash for dyn PairKey + '_ { #[inline] fn hash<H: Hasher>(&self, state: &mut H) { self.parts().hash(state); } }

#[inline] pub(super) fn get_scoped<'m, V>(m: &'m HashMap<(String, String), V>, scope: &str, id: &str) -> Option<&'m V> {
    let key = (scope, id); let lookup: &dyn PairKey = &key; m.get(lookup)
}
#[inline] pub(super) fn has_scoped<V>(m: &HashMap<(String, String), V>, scope: &str, id: &str) -> bool {
    let key = (scope, id); let lookup: &dyn PairKey = &key; m.contains_key(lookup)
}
#[inline] pub(super) fn get_scoped_mut<'m, V>(m: &'m mut HashMap<(String, String), V>, scope: &str, id: &str) -> Option<&'m mut V> {
    let key = (scope, id); let lookup: &dyn PairKey = &key; m.get_mut(lookup)
}
#[inline] pub(super) fn remove_scoped<V>(m: &mut HashMap<(String, String), V>, scope: &str, id: &str) -> Option<V> {
    let key = (scope, id); let lookup: &dyn PairKey = &key; m.remove(lookup)
}

/// Where one call's share of its child's work begins, and whether a later call followed it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// When the call began, when known.
    pub from: Option<i64>,
    /// When the next call to the same child began (`Some(None)` when that isn't known), or None
    /// for the newest call.
    pub next: Option<Option<i64>>,
}

const MAX_CALL_INDEX: usize = 8;
type CallLoc = (usize, usize);
type WindowLoc = (usize, CallLoc, Option<CallLoc>);
type TrackedCall = (CallLoc, Option<NonZeroU64>, Box<str>, Option<Box<str>>);

/// Bounded 8-entry MRU per-`(host, scope, parent)` SipHash index of `task`/`subagent` tool locations.
/// Fast-paths on matching `transcript_summary_version` + `structural_rev != 0`; otherwise validates prefix
/// endpoints, `cold_message_count`, every indexed call's `part_gen`, and every assistant's `parts.len()`.
#[derive(Default)]
struct CallIndex {
    host: usize, scope: Box<str>, parent: Box<str>, rev: u64, summary_ver: Option<u64>,
    cold: usize, hot_len: usize, first_id: Box<str>, last_id: Box<str>,
    last_call_mi: usize, owner_msg: Option<usize>,
    asst_lens: Vec<CallLoc>, tracked: Vec<TrackedCall>,
    by_child: HashMap<Box<str>, Vec<CallLoc>>, by_call: HashMap<Box<str>, CallLoc>,
}

thread_local! {
    static CALL_INDEX: RefCell<Vec<CallIndex>> = const { RefCell::new(Vec::new()) };
    static CALL_INDEX_REST: Cell<bool> = const { Cell::new(false) };
}

fn is_agent_tool(t: &ToolPart) -> bool { matches!(t.name.as_str(), "task" | "subagent") }
fn is_owner_msg(m: &Message) -> bool { !matches!(m, Message::Notice(n) if !matches!(n.kind, NoticeKind::Idle(_))) }
fn open_step(m: &Message) -> Option<&Assistant> { match m { Message::Assistant(a) if a.completed.is_none() && !a.has_error() => Some(a), _ => None } }
fn last_open_step<'a>(host: &'a dyn AgentRowsHost, id: &str) -> Option<&'a Assistant> {
    host.transcript(id)?.messages.iter().rev().find(|m| is_owner_msg(m)).and_then(open_step)
}
fn tool_at(msgs: &[Message], (mi, pi): CallLoc) -> Option<&ToolPart> {
    let Some(Message::Assistant(a)) = msgs.get(mi) else { return None };
    if let Some(Part::Tool(t)) = a.parts.get(pi) { Some(t.as_ref()) } else { None }
}
fn call_child(t: &ToolPart) -> Option<&str> {
    if !is_agent_tool(t) { return None; }
    let s = t.payload.summary();
    if t.status == ToolStatus::Error && s.meta_session_id().is_none() { return None; }
    s.subagent_session()
}
fn shrink_vec<T>(v: &mut Vec<T>) { if v.capacity() > v.len().saturating_mul(2).saturating_add(16) { v.shrink_to(v.len()); } }

impl CallIndex {
    fn record_parts(&mut self, mi: usize, a: &Assistant, from: usize) -> bool {
        for (off, p) in a.parts[from..].iter().enumerate() {
            let Part::Tool(t) = p else { continue };
            if !is_agent_tool(t) { continue; }
            if !self.by_call.is_empty() && mi < self.last_call_mi { return false; }
            let (pi, child) = (from + off, call_child(t));
            if let Some(c) = child {
                if let Some(list) = self.by_child.get_mut(c) { list.push((mi, pi)); } else { self.by_child.insert(Box::from(c), vec![(mi, pi)]); }
            }
            self.by_call.insert(t.id.clone(), (mi, pi));
            self.last_call_mi = mi;
            self.tracked.push(((mi, pi), a.part_gen(pi), t.id.clone(), child.map(Box::from)));
        }
        true
    }
    fn scan_tail(&mut self, msgs: &[Message], start: usize) {
        for (off, m) in msgs[start..].iter().enumerate() {
            let mi = start + off;
            if is_owner_msg(m) { self.owner_msg = Some(mi); }
            let Message::Assistant(a) = m else { continue };
            self.record_parts(mi, a, 0);
            self.asst_lens.push((mi, a.parts.len()));
        }
        if start == 0 { self.first_id = Box::from(msgs.first().map_or("", Message::id)); }
        (self.last_id, self.hot_len) = (Box::from(msgs.last().map_or("", Message::id)), msgs.len());
    }
    fn rebuild(&mut self, msgs: &[Message], rev: u64, summary_ver: Option<u64>, cold: usize) {
        (self.rev, self.summary_ver, self.cold, self.last_call_mi, self.owner_msg) = (rev, summary_ver, cold, 0, None);
        self.asst_lens.clear(); self.tracked.clear(); self.by_child.clear(); self.by_call.clear();
        self.scan_tail(msgs, 0);
        super::shrink_map(&mut self.by_child); super::shrink_map(&mut self.by_call);
        shrink_vec(&mut self.asst_lens); shrink_vec(&mut self.tracked);
    }
    fn sync(&mut self, t: &Transcript, rev: u64, summary_ver: Option<u64>) -> bool {
        if summary_ver.is_some() && self.summary_ver == summary_ver && self.rev == rev { return false; }
        let (msgs, cold) = (t.messages.as_slice(), t.cold_message_count());
        let same = self.rev == rev && self.cold == cold && self.hot_len <= msgs.len()
            && (self.hot_len == 0 || (msgs[0].id() == &*self.first_id && msgs[self.hot_len - 1].id() == &*self.last_id));
        if !same { self.rebuild(msgs, rev, summary_ver, cold); return true; }
        let tracked_ok = self.tracked.iter_mut().all(|((mi, pi), pgen, id, child)| {
            let Some(Message::Assistant(a)) = msgs.get(*mi) else { return false };
            let cur = a.part_gen(*pi);
            if cur.is_some() && cur == *pgen { return true; }
            let Some(Part::Tool(tool)) = a.parts.get(*pi) else { return false };
            if !is_agent_tool(tool) || tool.id != *id || call_child(tool) != child.as_deref() { return false; }
            *pgen = cur;
            true
        });
        if !tracked_ok { self.rebuild(msgs, rev, summary_ver, cold); return true; }
        for i in 0..self.asst_lens.len() {
            let (mi, plen) = self.asst_lens[i];
            let Some(Message::Assistant(a)) = msgs.get(mi) else { self.rebuild(msgs, rev, summary_ver, cold); return true; };
            if a.parts.len() < plen || (a.parts.len() > plen && !self.record_parts(mi, a, plen)) { self.rebuild(msgs, rev, summary_ver, cold); return true; }
            self.asst_lens[i].1 = a.parts.len();
        }
        if self.hot_len < msgs.len() { self.scan_tail(msgs, self.hot_len); }
        self.summary_ver = summary_ver;
        false
    }
    fn lookup_window(&self, msgs: &[Message], call: &str, child: &str) -> Option<Option<WindowLoc>> {
        if call.is_empty() && !self.by_call.contains_key("") { return Some(None); }
        if let Some(locs) = self.by_child.get(child) {
            let mut found = None;
            for (k, &loc) in locs.iter().enumerate() {
                let t = tool_at(msgs, loc)?;
                if call_child(t) != Some(child) { return None; }
                if let Some((fi, floc)) = found { return Some(Some((fi, floc, Some(loc)))); }
                if &*t.id == call { found = Some((k, loc)); }
            }
            if let Some((fi, floc)) = found { return Some(Some((fi, floc, None))); }
        }
        let t = tool_at(msgs, *self.by_call.get(call)?)?;
        (&*t.id == call && call_child(t) != Some(child)).then_some(None)
    }
    fn lookup_owns(&self, msgs: &[Message], call: &str) -> bool {
        let Some(owner_mi) = self.owner_msg else { return false };
        let Some(step) = msgs.get(owner_mi).and_then(open_step) else { return false };
        if let Some(&loc) = self.by_call.get(call) && loc.0 == owner_mi && tool_at(msgs, loc).is_some_and(|t| &*t.id == call) { return true; }
        step.parts.iter().any(|p| matches!(p, Part::Tool(t) if &*t.id == call))
    }
}

fn clear_call_index() { CALL_INDEX.try_with(|c| if let Ok(mut v) = c.try_borrow_mut() { v.clear(); v.shrink_to_fit(); }).ok(); }
fn with_call_index<R>(host: &dyn AgentRowsHost, scope: &str, parent: &str, t: &Transcript, f: impl FnOnce(&mut CallIndex, bool) -> R) -> Option<R> {
    let rev = t.structural_rev();
    if rev == 0 { return None; }
    let summary_ver = host.transcript_summary_version(parent);
    CALL_INDEX_REST.try_with(|d| if !d.replace(true) { rune::register_thread_rest_hook(clear_call_index); }).ok();
    let host_addr = std::ptr::from_ref(host).cast::<()>().addr();
    CALL_INDEX.try_with(|cell| {
        let mut list = cell.try_borrow_mut().ok()?;
        let rebuilt = if let Some(pos) = list.iter().position(|e| e.host == host_addr && &*e.scope == scope && &*e.parent == parent) {
            if pos > 0 { list[..=pos].rotate_right(1); }
            list[0].sync(t, rev, summary_ver)
        } else {
            if list.len() >= MAX_CALL_INDEX { list.pop(); }
            let mut entry = CallIndex { host: host_addr, scope: Box::from(scope), parent: Box::from(parent), ..Default::default() };
            entry.rebuild(t.messages.as_slice(), rev, summary_ver, t.cold_message_count());
            list.insert(0, entry);
            true
        };
        Some(f(&mut list[0], rebuilt))
    }).ok().flatten()
}
fn parent_owns_call(host: &dyn AgentRowsHost, scope: &str, parent: &str, call: &str) -> bool {
    let Some(t) = host.transcript(parent) else { return false };
    with_call_index(host, scope, parent, t, |e, _| e.lookup_owns(&t.messages, call)).unwrap_or_else(|| session_view::tools::owns_call(t, call))
}
fn scan_window(msgs: &[Message], call: &str, child: &str) -> Option<WindowLoc> {
    let (mut index, mut found) = (0usize, None);
    for (mi, m) in msgs.iter().enumerate() {
        let Message::Assistant(a) = m else { continue };
        for (pi, p) in a.parts.iter().enumerate() {
            let Part::Tool(t) = p else { continue };
            if call_child(t) != Some(child) { continue; }
            if let Some((k, loc)) = found { return Some((k, loc, Some((mi, pi)))); }
            if &*t.id == call { found = Some((index, (mi, pi))); }
            index += 1;
        }
    }
    found.map(|(k, loc)| (k, loc, None))
}
fn call_began(host: &dyn AgentRowsHost, scope: &str, t: &ToolPart) -> Option<i64> {
    t.payload.summary().ran().or_else(|| get_scoped(&host.agent_rows().called, scope, &t.id).copied())
}

/// When each `subagent` or `task` call in `parent` that names `child` began, in order, by tool part id.
pub fn calls_to<'a>(host: &'a dyn AgentRowsHost, parent: &str, child: &str) -> Vec<(&'a str, Option<i64>)> {
    let (scope, mut out) = (host.server_scope(), Vec::new());
    for m in host.transcript(parent).map_or(&[][..], |t| &t.messages[..]) {
        let Message::Assistant(a) = m else { continue };
        for p in &a.parts { if let Part::Tool(t) = p && call_child(t) == Some(child) { out.push((&*t.id, call_began(host, scope, t))); } }
    }
    out
}

/// Call `call`'s window of `child`'s work, including the first call.
pub fn window(host: &dyn AgentRowsHost, parent: &str, call: &str, child: &str) -> Option<Window> {
    let (scope, t) = (host.server_scope(), host.transcript(parent)?);
    let msgs = t.messages.as_slice();
    let (k, loc, next_loc) = with_call_index(host, scope, parent, t, |e, rebuilt| match e.lookup_window(msgs, call, child) {
        Some(found) => found,
        None if rebuilt => None,
        None => { let sv = e.summary_ver; e.rebuild(msgs, t.structural_rev(), sv, t.cold_message_count()); e.lookup_window(msgs, call, child).flatten() }
    }).unwrap_or_else(|| scan_window(msgs, call, child))?;
    let began = call_began(host, scope, tool_at(msgs, loc)?);
    let next = next_loc.map(|nl| tool_at(msgs, nl).and_then(|nt| call_began(host, scope, nt)));
    let from = if k == 0 { began.or_else(|| host.session_info(child).map(|i| i.created).filter(|c| *c > 0)) } else { began };
    Some(Window { from, next })
}

/// How call `call` in `parent`, which started `child` or sent it more work, is going: only
/// its own share of the child's work when other calls name the same child (`calls.rs`).
pub fn agent_run(host: &dyn AgentRowsHost, parent: &str, call: &str, child: Option<&str>, status: &ToolStatus) -> Run {
    use super::{run_clock, run_started};
    let window = child.and_then(|c| window(host, parent, call, c));
    if let (Some(c), Some(w)) = (child, &window)
        && let Some(next) = &w.next
    {
        if !call.is_empty() {
            remove_live_timer(host.agent_rows(), host.server_scope(), call);
        }
        return earlier_run(host, c, w, next, status);
    }
    let from = window.and_then(|w| w.from);
    let info = child.and_then(|c| host.session_info(c));
    // A recorded end belongs to this call unless a newer call woke the same child.
    // Raw Running is only a claim on the foreground step, not a second owner.
    let scope = host.server_scope();
    let ended = child.and_then(|c| host.agent_rows().ended_run(scope, c));
    let waking = ended.is_some_and(|(at, _)| from.is_some_and(|start| at < start));
    let ended = ended.filter(|_| !waking);
    let last_idle = info.and_then(|i| i.idle.get()).filter(|at| {
        from.is_some_and(|start| *at >= start) && info.and_then(|i| i.busy.get()).is_none_or(|busy| busy <= *at)
    });
    let foreground = *status == ToolStatus::Running && host.running_sessions().contains(parent)
        && parent_owns_call(host, scope, parent, call);
    // A live child outranks the launching call's end, even if its parent was interrupted.
    let detached = child.is_some_and(|c| host.child_job_running(c) || super::subtree_running(host, c));
    let terminal = ended.is_some() || last_idle.is_some() || *status == ToolStatus::Error;
    let activity = session_view::tools::CallActivity::resolve(foreground || waking, detached, !detached && terminal);
    let running = activity.live();
    let outcome = ended.map(|(_, o)| o);
    let state = if running {
        State::Running
    } else if matches!(outcome, Some(super::RunOutcome::Interrupted))
        || (last_idle.is_some() && info.and_then(|i| i.outcome_str()) == Some("interrupted"))
        || (*status == ToolStatus::Running && activity == session_view::tools::CallActivity::Orphan)
    {
        State::Stopped
    } else if *status == ToolStatus::Error || outcome.is_some_and(super::RunOutcome::is_failed)
        || (outcome.is_none() && info.and_then(|i| i.outcome_str()) == Some("failed"))
    {
        State::Failed
    } else {
        State::Done
    };
    // Its steps start with its own call or the child's latest run, whichever came later.
    let began = child.and_then(|c| get_scoped(&host.agent_rows().began, scope, c).copied());
    let since = from.max(began);
    let (steps, taken) = match child.and_then(|c| steps_in(host, c, since, None)).filter(|s| !s.0.is_empty()) {
        Some(s) => s,
        None => (child.and_then(|c| last_tool(host, c, from)).into_iter().collect(), 0),
    };
    let mut live_time = None;
    let mut live_time_id = 0;
    let ms = info.filter(|i| i.created > 0).and_then(|i| {
        let start = i.created.max(from.unwrap_or(0));
        if running {
            if !host.shows_run_clock() || call.is_empty() {
                return None;
            }
            let started = run_started(host, &i.id, None).max(start);
            if let Some(mode) = host.live_timer_mode() {
                let sec = live_clock_sec(host, parent, call);
                let elapsed = sec * 1000 - started;
                if let Some((id, handle)) = ensure_live_timer(host, (parent, call, i.id.as_str()), started, sec, mode) {
                    live_time_id = id;
                    live_time = Some(handle);
                }
                return Some(elapsed);
            }
            return Some(run_clock(host) - started);
        }
        let end = match ended {
            Some((at, _)) => at,
            None => i.idle.unwrap_or(i.updated).max(i.created),
        };
        Some((end - start).max(0))
    });
    if !running && !call.is_empty() {
        remove_live_timer(host.agent_rows(), scope, call);
    }
    let result = (state == State::Done).then(|| child.and_then(|c| answer(host, c, from, None))).flatten();
    let error = (state == State::Failed).then(|| ended.and_then(|(_, o)| o.error()).and_then(first_line)).flatten();
    Run { state, steps, taken, ms, live_time, live_time_id, result, error }
}

/// The run of a call a later one followed: done or failed when the child ended before the
/// next call began, else Steered, its clock stopped there.
pub fn earlier_run(host: &dyn AgentRowsHost, child: &str, w: &Window, next: &Option<i64>, status: &ToolStatus) -> Run {
    let to = *next;
    let inside = |t: i64| w.from.is_none_or(|f| t >= f) && to.is_none_or(|n| t < n);
    let ended = get_scoped(&host.agent_rows().ends, host.server_scope(), child)
        .and_then(|e| e.iter().find(|e| inside(e.0)).copied())
        .or_else(|| finished(host, child, w.from, to));
    let (state, end) = match ended {
        Some((at, true)) => (State::Failed, Some(at)),
        Some((at, false)) => (State::Done, Some(at)),
        None if *status == ToolStatus::Error => (State::Failed, None),
        None => (State::Steered, to),
    };
    let (steps, taken) = match steps_in(host, child, w.from, end.or(to)).filter(|s| !s.0.is_empty()) {
        Some(s) => s,
        None => (steps_of(host, child, w.from, end.or(to)).find_map(|a| a.parts.iter().rev().find_map(tool_step)).into_iter().collect(), 0),
    };
    let ms = w.from.zip(end).map(|(f, e)| (e - f).max(0));
    let result = (state == State::Done).then(|| answer(host, child, w.from, to)).flatten();
    Run { state, steps, taken, ms, live_time: None, live_time_id: 0, result, error: None }
}

/// When the child's transcript shows it finished between `from` and `to`: its last step
/// there answered in words and called nothing.
fn finished(host: &dyn AgentRowsHost, child: &str, from: Option<i64>, to: Option<i64>) -> Option<(i64, bool)> {
    let last = steps_of(host, child, from, to).next()?;
    let answered = last.parts.iter().any(|p| matches!(p, Part::Text { text } if !text.is_blank()));
    let called = last.parts.iter().any(|p| matches!(p, Part::Tool(_)));
    let at = last.completed.filter(|_| answered && !called && (from.is_some() || to.is_some()))?;
    Some((at, last.has_error()))
}

fn tool_step(p: &Part) -> Option<String> {
    match p {
        Part::Tool(t) => Some(step_of_summary(&t.name, t.payload.summary())),
        _ => None,
    }
}

/// Trailing live foreground `task`/`subagent` call in `active_id` (whether explicit child ID has
/// landed or `subagents::child_of` resolves it by title before `execution.started` arrives).
fn active_foreground_subagent<'a>(host: &'a dyn AgentRowsHost, active_id: &str) -> Option<&'a str> {
    if !host.running_sessions().contains(active_id) { return None; }
    last_open_step(host, active_id)?.parts.iter().rev().find_map(|p| match p {
        Part::Tool(t) if t.status == ToolStatus::Running && is_agent_tool(t) => Some(t.payload.summary().subagent_session().unwrap_or(&t.id)),
        _ => None,
    })
}

/// Returns `(witness_subagent_id, all_running_loaded)` for `active_id` (`include_self` includes a
/// running subagent page's own `subagent-bar`, never a root parent session).
pub(super) fn find_shown_running_subagent<'a>(
    host: &'a dyn AgentRowsHost,
    active_id: &str,
    include_self: bool,
) -> (Option<&'a str>, bool) {
    let mut all_loaded = true;
    for r in host.running_sessions() {
        if !include_self && r == active_id {
            continue;
        }
        let Some(info) = host.session_info(r) else {
            all_loaded = false;
            continue;
        };
        if info.parent.is_some() && super::descends(host, r, active_id) {
            return (Some(r.as_str()), all_loaded);
        }
    }
    let witness = host
        .child_job_of(active_id)
        .or_else(|| active_foreground_subagent(host, active_id));
    (witness, all_loaded)
}

/// Whether `active_id` displays a running subagent row needing 1 Hz elapsed refreshes.
pub fn has_shown_running_subagent_row(host: &dyn AgentRowsHost, active_id: &str) -> bool {
    find_shown_running_subagent(host, active_id, false).0.is_some()
}

pub(super) struct LiveTimerEntry {
    pub(super) id: u64,
    pub(super) child: String,
    pub(super) parent: String,
    start_ms: i64,
    mode: SubagentTimer,
    pub(super) tier: Option<u8>,
    last_sec: i64,
    text: LiveText,
}

#[inline]
fn coarse_bucket(ms: i64) -> i64 {
    let t = (ms / 1000).max(0);
    if t < 60 { (t / 10) * 10 } else { (t / 60) * 60 }
}

pub(super) fn retain_live_times(
    rows: &Live,
    f: impl FnMut(&(String, String), &mut LiveTimerEntry) -> bool,
) {
    let mut map = rows.live_times.borrow_mut();
    let before = map.len();
    if before == 0 {
        return;
    }
    map.retain(f);
    if map.len() != before {
        rows.bump_tier_gen();
        super::shrink_map(&mut map);
    }
}

fn remove_live_timer(rows: &Live, scope: &str, call: &str) {
    let mut map = rows.live_times.borrow_mut();
    if !map.is_empty() && remove_scoped(&mut map, scope, call).is_some() {
        rows.bump_tier_gen();
        super::shrink_map(&mut map);
    }
}

pub(super) fn clear_live_timers_scope(rows: &Live, scope: &str) {
    rows.live_sec.set(None);
    retain_live_times(rows, |(s, _), _| s != scope);
}

pub(super) fn clear_drawn_scope(rows: &Live, scope: &str) {
    let mut map = rows.last_drawn_running.borrow_mut();
    if !map.is_empty() {
        map.retain(|(s, _), _| s != scope);
        super::shrink_map(&mut map);
    }
}

pub(super) fn has_live_timers_for(rows: &Live, scope: &str, parent: &str) -> bool {
    rows.live_times.borrow().iter().any(|((s, _), e)| s == scope && e.parent == parent)
}

fn live_clock_sec(host: &dyn AgentRowsHost, parent: &str, call: &str) -> i64 {
    let rows = host.agent_rows();
    let scope = host.server_scope();
    let sec = rows.live_sec.get()
        .or_else(|| rows.polled.map(|ms| ms.div_euclid(1000)))
        .unwrap_or_else(|| host.now_ms().div_euclid(1000));
    let known_offscreen = get_scoped(&rows.last_drawn_running.borrow(), scope, parent) == Some(&false)
        && has_scoped(&rows.live_times.borrow(), scope, call);
    if !known_offscreen && matches!(rows.wake.get(), ClockWake::Idle) && let Some(waker) = host.waker() {
        rows.wake.set(ClockWake::Requested);
        waker();
    }
    sec
}

fn ensure_live_timer(
    host: &dyn AgentRowsHost,
    ids: (&str, &str, &str),
    start_ms: i64,
    sec: i64,
    mode: SubagentTimer,
) -> Option<(u64, LiveText)> {
    let (parent, call, child) = ids;
    let rows = host.agent_rows();
    let scope = host.server_scope();
    let elapsed = sec * 1000 - start_ms;
    let tier = (elapsed >= 0).then(|| time_slot_tier(elapsed));
    let mut map = rows.live_times.borrow_mut();
    if let Some(entry) = get_scoped_mut(&mut map, scope, call) {
        if entry.child == child && entry.parent == parent && entry.start_ms == start_ms
            && entry.mode == mode && entry.last_sec == sec && entry.tier == tier
        {
            return (elapsed >= 0).then(|| (entry.id, entry.text.clone()));
        }
        let changed = entry.start_ms != start_ms || entry.mode != mode || entry.last_sec != sec || entry.tier != tier;
        if entry.child != child || entry.parent != parent || entry.tier != tier {
            rows.bump_tier_gen();
        }
        if entry.child != child { entry.child.clear(); entry.child.push_str(child); }
        if entry.parent != parent { entry.parent.clear(); entry.parent.push_str(parent); }
        entry.start_ms = start_ms;
        entry.mode = mode;
        entry.tier = tier;
        entry.last_sec = sec;
        if changed && elapsed >= 0 {
            entry.text.set(format_live_time(elapsed, mode));
        }
        return (elapsed >= 0).then(|| (entry.id, entry.text.clone()));
    }
    // Replace any earlier steered call's handle for the same (parent, child) so tier lookups stay 1:1.
    map.retain(|(s, _), e| !(s == scope && e.parent == parent && e.child == child));
    if map.len() >= SESSIONS_CAP
        && let Some(oldest) = map.iter().min_by_key(|(_, e)| e.last_sec).map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    let id = NEXT_LIVE_TIMER_ID.fetch_add(1, Ordering::Relaxed);
    let text = if elapsed >= 0 {
        LiveText::new(format_live_time(elapsed, mode))
    } else {
        LiveText::new("")
    };
    let handle = (elapsed >= 0).then(|| (id, text.clone()));
    map.insert(
        (scope.to_owned(), call.to_owned()),
        LiveTimerEntry { id, child: child.to_owned(), parent: parent.to_owned(), start_ms, mode, tier, last_sec: sec, text },
    );
    rows.bump_tier_gen();
    handle
}

fn is_active_foreground_call(host: &dyn AgentRowsHost, parent: &str, call_id: &str) -> bool {
    !call_id.is_empty() && host.running_sessions().contains(parent) && last_open_step(host, parent).is_some_and(|s| {
        s.parts.iter().any(|p| matches!(p, Part::Tool(t) if &*t.id == call_id && t.status == ToolStatus::Running && is_agent_tool(t)))
    })
}

fn is_call_row_running(host: &dyn AgentRowsHost, parent: &str, call_id: &str, child: Option<&str>, status: Option<&ToolStatus>) -> bool {
    if let Some(c) = child && (host.child_job_running(c) || super::subtree_running(host, c)) {
        return call_id.is_empty() || window(host, parent, call_id, c).is_none_or(|w| w.next.is_none());
    }
    match status {
        Some(ToolStatus::Running | ToolStatus::Pending) => host.running_sessions().contains(parent)
            && (call_id.is_empty() || parent_owns_call(host, host.server_scope(), parent, call_id)),
        Some(ToolStatus::Completed | ToolStatus::Error) => false,
        None => is_active_foreground_call(host, parent, call_id),
    }
}

fn resolve_drawn_running(rows: &Live, scope: &str, session: &str, probe: Option<bool>) -> bool {
    let mut map = rows.last_drawn_running.borrow_mut();
    match probe {
        Some(val) => {
            if let Some(slot) = get_scoped_mut(&mut map, scope, session) {
                *slot = val;
            } else {
                if map.len() >= 64 { map.clear(); }
                map.insert((scope.to_owned(), session.to_owned()), val);
            }
            val
        }
        None => get_scoped(&map, scope, session).copied().unwrap_or(true),
    }
}

/// Whether `session`'s last drawn row window contains a currently running subagent row,
/// preserving the previous `Some(..)` result across temporary `None` projection-swap frames.
pub fn has_drawn_running_subagent_row(host: &dyn AgentRowsHost, session: &str) -> bool {
    let mut check = |call_id: &str, child: Option<&str>, status: Option<&ToolStatus>| {
        is_call_row_running(host, session, call_id, child, status)
    };
    let probe = host.drawn_subagent_row_matching(session, &mut check);
    resolve_drawn_running(host.agent_rows(), host.server_scope(), session, probe)
}

/// Clears cached quiet poll state and wakes the host when a running subagent row re-enters
/// the drawn viewport so live timers resume even when a prior overscan build keeps outer stamps hit.
pub fn wake_for_reentered_row(host: &dyn AgentRowsHost) {
    let rows = host.agent_rows();
    if rows.poll_cache.borrow().is_some() {
        *rows.poll_cache.borrow_mut() = None;
    }
    if host.shows_run_clock()
        && host.live_timer_mode().is_none()
        && rows.polled.is_none()
        && rows.observed_sec.get().is_none()
    {
        rows.observed_sec.set(Some(host.now_ms().div_euclid(1000).saturating_sub(1)));
    }
    if matches!(rows.wake.get(), ClockWake::Idle)
        && let Some(waker) = host.waker()
    {
        rows.wake.set(ClockWake::Requested);
        waker();
    }
}

pub(super) fn prune_live_timers(host: &dyn AgentRowsHost) {
    let rows = host.agent_rows();
    let scope = host.server_scope();
    let mut dead: Vec<(String, String)> = Vec::new();
    {
        let map = rows.live_times.borrow();
        if map.is_empty() { return; }
        for (key, entry) in map.iter() {
            if key.0 != scope { continue; }
            let live = host.child_job_running(&entry.child)
                || super::subtree_running(host, &entry.child)
                || is_active_foreground_call(host, &entry.parent, &key.1);
            if !live { dead.push(key.clone()); }
        }
    }
    if !dead.is_empty() {
        let mut map = rows.live_times.borrow_mut();
        let before = map.len();
        for key in dead { map.remove(&key); }
        if map.len() != before { rows.bump_tier_gen(); }
        super::shrink_map(&mut map);
    }
}

fn update_live_timers(rows: &Live, scope: &str, parent: &str, second: i64, mode: SubagentTimer) -> bool {
    let clock_ms = second * 1000;
    let mut tier_changed = false;
    let mut map = rows.live_times.borrow_mut();
    for ((entry_scope, _), entry) in map.iter_mut() {
        if entry_scope != scope || entry.parent != parent { continue; }
        let elapsed = clock_ms - entry.start_ms;
        let new_tier = (elapsed >= 0).then(|| time_slot_tier(elapsed));
        let mode_changed = entry.mode != mode;
        if new_tier != entry.tier {
            tier_changed = true;
            entry.tier = new_tier;
        }
        if elapsed >= 0 {
            let need_text = mode_changed
                || (second != entry.last_sec
                    && (mode != SubagentTimer::Coarse || {
                        let prev = entry.last_sec.saturating_mul(1000).saturating_sub(entry.start_ms);
                        prev < 0 || coarse_bucket(elapsed) != coarse_bucket(prev)
                    }));
            if need_text {
                entry.text.set(format_live_time(elapsed, mode));
            }
        }
        entry.mode = mode;
        entry.last_sec = second;
    }
    if tier_changed { rows.bump_tier_gen(); }
    tier_changed
}

fn live_witness(host: &dyn AgentRowsHost, scope: &str, parent: &str) -> Option<String> {
    let running = host.running_sessions();
    let found = host.agent_rows().live_times.borrow().iter()
        .find(|((s, _), e)| s == scope && e.parent == parent && (running.contains(&e.child) || host.child_job_running(&e.child)))
        .map(|(_, e)| e.child.clone());
    found.or_else(|| {
        find_shown_running_subagent(host, parent, true).0
            .filter(|&w| running.contains(w) || host.child_job_running(w))
            .map(str::to_owned)
    })
}

pub(super) struct LivePollCtx {
    pub(super) bar_running: bool,
    pub(super) poll_stamp: Option<[(u64, u64); 3]>,
    pub(super) cached_now_ms: Option<i64>,
    pub(super) now_clock: f64,
}

pub(super) fn poll_live_mode(
    host: &mut dyn AgentRowsHost,
    tx: &mut Tx,
    mode: SubagentTimer,
    ctx: LivePollCtx,
) -> bool {
    let LivePollCtx { bar_running, poll_stamp, cached_now_ms, now_clock } = ctx;
    let Some(active_sid) = host.active_session_id().map(str::to_owned) else { return false };
    let scope = host.server_scope().to_owned();
    if host.agent_rows().polled.is_some() {
        host.agent_rows_mut().polled = None;
    }
    prune_live_timers(host);
    let has_entries = has_live_timers_for(host.agent_rows(), &scope, &active_sid);
    let drawn_running = has_entries && has_drawn_running_subagent_row(host, &active_sid);
    if !drawn_running && !bar_running {
        let fallback = (!has_entries && poll_stamp.is_none() && host.session_info(&active_sid).is_some())
            .then(|| (active_sid.clone(), super::running_fingerprint(host.running_sessions())));
        super::disarm_clock(host, tx);
        // Leave `poll_cache` empty while offscreen `live_times` exist so scrolling back into view
        // re-checks `drawn_subagent_row_matching` on the next poll and immediately re-arms.
        *host.agent_rows().poll_cache.borrow_mut() = (!has_entries)
            .then(|| super::quiet_cache(scope, poll_stamp, fallback, Some(mode)))
            .flatten();
        return false;
    }
    let now = cached_now_ms.unwrap_or_else(|| host.now_ms());
    let second = now.div_euclid(1000);
    let tier_changed = if drawn_running {
        let rows = host.agent_rows();
        let changed = update_live_timers(rows, &scope, &active_sid, second, mode);
        rows.live_sec.set(Some(second));
        rows.observed_sec.set(None);
        if changed {
            // Bump AGENT_ROWS's Tracked slot version on width-tier crossings without writing `polled`.
            let _ = host.agent_rows_mut();
        }
        changed
    } else {
        let rows = host.agent_rows();
        rows.live_sec.set(None);
        rows.observed_sec.set(None);
        false
    };
    let witness = if drawn_running {
        live_witness(host, &scope, &active_sid)
    } else {
        Some(active_sid.clone())
    };
    let rows = host.agent_rows();
    super::arm_next_second(rows, tx, now, second, now_clock);
    *rows.poll_cache.borrow_mut() = witness.map(|w| PollFastState::Armed {
        scope,
        active_sid,
        witness: w,
        bar_running,
        live_mode: Some(mode),
    });
    tier_changed
}

/// `child`'s latest steps between `from` and `to` (either open), newest last, and how many
/// came before them; None when we saw none.
pub(crate) fn steps_in(host: &dyn AgentRowsHost, child: &str, from: Option<i64>, to: Option<i64>) -> Option<(Vec<String>, usize)> {
    let log = get_scoped(&host.agent_rows().steps, host.server_scope(), child)?;
    let mut ring: [&str; KEEP] = [""; KEEP];
    let mut matched = 0usize;
    for (at, step) in &log.list {
        if from.is_none_or(|f| *at >= f) && to.is_none_or(|t| *at < t) {
            ring[matched % KEEP] = step.as_str();
            matched += 1;
        }
    }
    // Steps the log let go of came before every step it kept: count them when the window
    // reaches back past the newest of them.
    let dropped = if log.dropped > 0 && from.is_none_or(|f| f <= log.dropped_at) { log.dropped } else { 0 };
    let count = matched + if matched == 0 { 0 } else { dropped };
    let n = matched.min(KEEP);
    let start = matched - n;
    let mut shown = Vec::with_capacity(n);
    for i in start..matched {
        shown.push(ring[i % KEEP].to_owned());
    }
    Some((shown, count - n))
}

/// The child's last tool call since `from`.
fn last_tool(host: &dyn AgentRowsHost, child: &str, from: Option<i64>) -> Option<String> {
    steps_of(host, child, from, None).find_map(|a| a.parts.iter().rev().find_map(tool_step))
}

/// The first line of the child's last answer between `from` and `to`.
pub(crate) fn answer(host: &dyn AgentRowsHost, child: &str, from: Option<i64>, to: Option<i64>) -> Option<String> {
    steps_of(host, child, from, to).find_map(|a| {
        a.parts.iter().rev().find_map(|p| match p {
            Part::Text { text } => text.with_str(first_line),
            _ => None,
        })
    })
}

/// The child's steps that began between `from` and `to`, newest first: all of them when
/// both are open.
pub(crate) fn steps_of<'a>(host: &'a dyn AgentRowsHost, child: &str, from: Option<i64>, to: Option<i64>) -> impl Iterator<Item = &'a Assistant> {
    let open = from.is_none() && to.is_none();
    let messages = host.transcript(child).map_or(&[][..], |t| &t.messages[..]);
    messages.iter().rev().filter_map(move |m| match m {
        Message::Assistant(a) if open || (a.created > 0 && from.is_none_or(|f| a.created >= f) && to.is_none_or(|t| a.created < t)) => Some(a),
        _ => None,
    })
}
