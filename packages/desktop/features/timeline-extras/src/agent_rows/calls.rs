//! A subagent steered by later calls: each call that names the same child gets its own window
//! of the child's work. A call's window opens when the call began and closes when the child next
//! ended, or when the next call to it began, whichever came first; a call cut short by the next
//! is Steered.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{Assistant, Message, NoticeKind, Part, ToolPart, ToolStatus};

use super::{AgentRowsHost, KEEP, Run, State, first_line, step_of_summary};

trait PairKey {
    fn parts(&self) -> (&str, &str);
}

impl PairKey for (String, String) {
    #[inline]
    fn parts(&self) -> (&str, &str) { (self.0.as_str(), self.1.as_str()) }
}

impl PairKey for (&str, &str) {
    #[inline]
    fn parts(&self) -> (&str, &str) { (self.0, self.1) }
}

impl<'a> Borrow<dyn PairKey + 'a> for (String, String) {
    #[inline]
    fn borrow(&self) -> &(dyn PairKey + 'a) { self }
}

impl PartialEq for dyn PairKey + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for dyn PairKey + '_ {}

impl Hash for dyn PairKey + '_ {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) { self.parts().hash(state); }
}

#[inline]
pub(super) fn get_scoped<'m, V>(m: &'m HashMap<(String, String), V>, scope: &str, id: &str) -> Option<&'m V> {
    let key = (scope, id);
    let lookup: &dyn PairKey = &key;
    m.get(lookup)
}

#[inline]
pub(super) fn has_scoped<V>(m: &HashMap<(String, String), V>, scope: &str, id: &str) -> bool {
    let key = (scope, id);
    let lookup: &dyn PairKey = &key;
    m.contains_key(lookup)
}

#[inline]
pub(super) fn remove_scoped<V>(m: &mut HashMap<(String, String), V>, scope: &str, id: &str) -> Option<V> {
    let key = (scope, id);
    let lookup: &dyn PairKey = &key;
    m.remove(lookup)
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

fn is_call_to(t: &ToolPart, child: &str) -> bool {
    if !matches!(t.name.as_str(), "task" | "subagent") {
        return false;
    }
    let summary = t.payload.summary();
    !(t.status == ToolStatus::Error && summary.meta_session_id().is_none())
        && summary.subagent_session() == Some(child)
}

fn call_began(host: &dyn AgentRowsHost, scope: &str, t: &ToolPart) -> Option<i64> {
    t.payload.summary().ran().or_else(|| get_scoped(&host.agent_rows().called, scope, &t.id).copied())
}

/// When each `subagent` or `task` call in `parent` that names `child` began, in order, by
/// tool part id.
pub fn calls_to<'a>(host: &'a dyn AgentRowsHost, parent: &str, child: &str) -> Vec<(&'a str, Option<i64>)> {
    let scope = host.server_scope();
    let mut out = Vec::new();
    for m in host.transcript(parent).map_or(&[][..], |t| &t.messages[..]) {
        let Message::Assistant(a) = m else { continue };
        for p in &a.parts {
            if let Part::Tool(t) = p
                && is_call_to(t, child)
            {
                out.push((&*t.id, call_began(host, scope, t)));
            }
        }
    }
    out
}

/// Call `call`'s window of `child`'s work, including the first call.
pub fn window(host: &dyn AgentRowsHost, parent: &str, call: &str, child: &str) -> Option<Window> {
    let scope = host.server_scope();
    let finish = |k: usize, began: Option<i64>, next: Option<Option<i64>>| {
        let from = if k == 0 {
            began.or_else(|| host.session_info(child).map(|i| i.created).filter(|c| *c > 0))
        } else {
            began
        };
        Window { from, next }
    };
    let mut index = 0usize;
    let mut found: Option<(usize, Option<i64>)> = None;
    for m in host.transcript(parent).map_or(&[][..], |t| &t.messages[..]) {
        let Message::Assistant(a) = m else { continue };
        for p in &a.parts {
            let Part::Tool(t) = p else { continue };
            if !is_call_to(t, child) {
                continue;
            }
            if let Some((k, began)) = found {
                return Some(finish(k, began, Some(call_began(host, scope, t))));
            }
            if &*t.id == call {
                found = Some((index, call_began(host, scope, t)));
            }
            index += 1;
        }
    }
    found.map(|(k, began)| finish(k, began, None))
}

/// How call `call` in `parent`, which started `child` or sent it more work, is going: only
/// its own share of the child's work when other calls name the same child (`calls.rs`).
pub fn agent_run(host: &dyn AgentRowsHost, parent: &str, call: &str, child: Option<&str>, status: &ToolStatus) -> Run {
    use super::{run_clock, run_started};
    let window = child.and_then(|c| window(host, parent, call, c));
    if let (Some(c), Some(w)) = (child, &window)
        && let Some(next) = &w.next
    {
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
        && host.transcript(parent).is_some_and(|t| session_view::tools::owns_call(t, call));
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
    let ms = info.filter(|i| i.created > 0).and_then(|i| {
        let start = i.created.max(from.unwrap_or(0));
        if running {
            return host
                .shows_run_clock()
                .then(|| run_clock(host) - run_started(host, &i.id, None).max(start));
        }
        let end = match ended {
            Some((at, _)) => at,
            None => i.idle.unwrap_or(i.updated).max(i.created),
        };
        Some((end - start).max(0))
    });
    let result = (state == State::Done).then(|| child.and_then(|c| answer(host, c, from, None))).flatten();
    let error = (state == State::Failed).then(|| ended.and_then(|(_, o)| o.error()).and_then(first_line)).flatten();
    Run { state, steps, taken, ms, result, error }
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
    Run { state, steps, taken, ms, result, error: None }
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
fn active_foreground_subagent<'a>(
    host: &'a dyn AgentRowsHost,
    active_id: &str,
) -> Option<&'a str> {
    if !host.running_sessions().contains(active_id) {
        return None;
    }
    let last = host
        .transcript(active_id)?
        .messages
        .iter()
        .rev()
        .find(|m| !matches!(m, Message::Notice(n) if !matches!(n.kind, NoticeKind::Idle(_))));
    let Some(Message::Assistant(step)) = last else {
        return None;
    };
    if step.completed.is_some() || step.has_error() {
        return None;
    }
    step.parts.iter().rev().find_map(|p| match p {
        Part::Tool(t)
            if t.status == ToolStatus::Running
                && matches!(t.name.as_str(), "task" | "subagent") =>
        {
            Some(t.payload.summary().subagent_session().unwrap_or(&t.id))
        }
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
