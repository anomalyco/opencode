//! The agent's plan as a pill over the composer, beside the subagent capsule, as Desktop shows it
//! (`app/src/session/composer/todo-pill.tsx`, `todos.ts`): the todo in hand, opening a list of
//! the whole plan. The `todowrite` tool keeps no server state, so the plan is the input of the
//! session's latest finished call before any staged revert. The timeline hides those calls.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use opencode_kit::model::{Message, Part, ToolPart, ToolStatus, Transcript};
use rune::{El, Icon, Shape, TextStyle, Tween, Tx, canvas, col, el, icon, row, text};
use rune_knobs::Knobs;
use serde_json::Value;
use session_view::focus::FocusExt;
use session_view::palette::Pal;
use session_view::style::UI;
use session_view::virtual_key::format_index_key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Todo {
    pub content: String,
    pub status: Status,
}

impl Todo {
    pub fn finished(&self) -> bool {
        matches!(self.status, Status::Completed | Status::Cancelled)
    }
}

/// Object-safe host boundary for the todo pill and floating plan list over the composer.
pub trait TodosHost: opencode_kernel::AppEnv {
    /// Server scope key isolating cached plans and completion animations across servers.
    fn server_scope(&self) -> &str { "" }
    /// Whether the active session route belongs to the currently checked-out server.
    fn active_route_matches_server(&self) -> bool { true }
    fn is_session_running(&self, id: &str) -> bool;
    /// Transcript for session `id` (untracked read preferred to avoid unrelated rebuilds).
    fn transcript(&self, id: &str) -> Option<&Transcript>;
    /// Monotonic version of `id`'s transcript family for plan caching.
    fn transcript_version(&self, id: &str) -> u64;
    /// Monotonic summary version of `id`'s transcript that stays constant across pure
    /// `Part::Text` / `Part::Reasoning` streaming deltas while advancing on every tool call,
    /// step/message change, cold unpack, or unaccounted write.
    fn transcript_summary_version(&self, id: &str) -> u64 {
        self.transcript_version(id)
    }
    /// Session `id`'s first message whose summary-visible fields (including `Part::Tool`) may
    /// have changed since [`Self::transcript_summary_version`] returned `since`; `None` when
    /// anything else may have changed.
    fn transcript_summary_changed_from(&self, _id: &str, _since: u64) -> Option<usize> {
        None
    }
    /// Session `id`'s first message that may have changed since [`Self::transcript_version`]
    /// `since`, when only a streamed reply's writes came between; `None` when anything else may have.
    fn transcript_changed_from(&self, _id: &str, _since: u64) -> Option<usize> {
        None
    }
    /// Active staged revert boundary for session `id`, if any.
    fn session_revert(&self, id: &str) -> Option<&str>;
    fn knobs(&self) -> &Knobs;
    fn todo_open(&self) -> bool;
    fn set_todo_open(&mut self, open: bool);
    fn todo_ticks(&self) -> &Ticks;
    fn todo_ticks_mut(&mut self) -> &mut Ticks;
    /// Called after the todo pill toggles (e.g. to close sibling composer popovers).
    fn on_todo_toggled(&mut self, open: bool) {
        let _ = open;
    }
    /// Base composer pill shell (desktop delegates to `subagents::chip` to share capsule knobs).
    fn todo_chip(&self, p: &Pal, key: &str, label: String, open: bool) -> El {
        default_chip(self.knobs(), p, key, label, open)
    }
}

const PLAN_CACHE_CAP: usize = 16;
const PLAN_MAX_BYTES: usize = 256 * 1024;

struct CachedPlan {
    /// Data pointer address of the owning `TodosHost` so multiple hosts on one UI thread
    /// (e.g. Storybook or multi-window) never share cached plans across matching local versions.
    host_addr: usize,
    scope: String,
    session: String,
    summary_ver: u64,
    all_ver: u64,
    visible_len: usize,
    revert: Option<String>,
    todos: Rc<[Todo]>,
    /// True when `todos` contains at least one unfinished item (O(1) pill visibility check).
    has_unfinished: bool,
    /// Message index of the latest completed `todowrite` call, if any.
    at: Option<usize>,
    /// `(tool_call_id, input_hash)` of the latest completed `todowrite` call so edits to the
    /// same assistant message never re-decompress or re-parse `t.payload.input()`.
    tool_key: Option<(Box<str>, u64)>,
}

impl CachedPlan {
    fn apply_tool(&mut self, found: Option<(usize, &ToolPart)>) {
        match found {
            Some((pos, tool)) => {
                let input_hash = tool.payload.summary().input.input_hash;
                let same_tool = self
                    .tool_key
                    .as_ref()
                    .is_some_and(|(cid, ch)| *cid == tool.id && *ch == input_hash);
                self.at = Some(pos);
                if !same_tool {
                    let parsed: Rc<[Todo]> = Rc::from(parse(&tool.payload.input()));
                    self.has_unfinished = parsed.iter().any(|t| !t.finished());
                    self.todos = parsed;
                    self.tool_key = Some((tool.id.clone(), input_hash));
                }
            }
            None => {
                self.todos = empty_todos();
                self.has_unfinished = false;
                self.at = None;
                self.tool_key = None;
            }
        }
    }

    fn shown(&self) -> Rc<[Todo]> {
        if self.has_unfinished { Rc::clone(&self.todos) } else { empty_todos() }
    }

    fn heap_bytes(&self) -> usize {
        let todos = self.todos.len().saturating_mul(std::mem::size_of::<Todo>());
        let strings = self.todos.iter().fold(0usize, |a, t| a.saturating_add(t.content.capacity()));
        self.scope.capacity().saturating_add(self.session.capacity())
            .saturating_add(self.revert.as_ref().map_or(0, String::capacity))
            .saturating_add(self.tool_key.as_ref().map_or(0, |(id, _)| id.len()))
            .saturating_add(todos).saturating_add(strings)
    }
}

thread_local! {
    /// Bounded MRU cache of per-session plans, keyed by `(host_addr, scope, session)`.
    static PLAN: RefCell<Vec<CachedPlan>> = const { RefCell::new(Vec::new()) };
}

fn trim_plan_budget(entries: &mut Vec<CachedPlan>) {
    let mut total = entries.iter().fold(0usize, |a, e| a.saturating_add(e.heap_bytes()));
    while entries.len() > PLAN_CACHE_CAP || (entries.len() > 1 && total > PLAN_MAX_BYTES) {
        if let Some(evicted) = entries.pop() { total = total.saturating_sub(evicted.heap_bytes()); }
    }
}

/// Evicts non-running or closed-tab plans owned by `host` in its active scope from `PLAN`.
pub fn rest(host: &dyn TodosHost, keep_session: &dyn Fn(&str) -> bool) {
    let (host_addr, scope) = (std::ptr::from_ref(host).cast::<()>().addr(), host.server_scope());
    PLAN.with_borrow_mut(|entries| {
        entries.retain(|c| c.host_addr != host_addr || c.scope != scope || (keep_session(&c.session) && host.is_session_running(&c.session)));
        if entries.is_empty() && entries.capacity() > 0 { entries.shrink_to_fit(); }
    });
}

/// Drops all cached plans owned by `host` when its window closes.
pub fn close(host: &dyn TodosHost) {
    let host_addr = std::ptr::from_ref(host).cast::<()>().addr();
    PLAN.with_borrow_mut(|entries| {
        entries.retain(|c| c.host_addr != host_addr);
        if entries.is_empty() && entries.capacity() > 0 { entries.shrink_to_fit(); }
    });
}

/// Estimated heap bytes retained by the UI-thread `PLAN` MRU cache.
pub fn plan_cache_bytes() -> usize {
    PLAN.with_borrow(|entries| {
        let base = entries.capacity().saturating_mul(std::mem::size_of::<CachedPlan>());
        entries.iter().fold(base, |a, e| a.saturating_add(e.heap_bytes()))
    })
}

/// The plan in a transcript: the latest completed `todowrite` call's todos, among the messages
/// a staged revert at `boundary` leaves.
pub fn session_todos(t: &Transcript, boundary: Option<&str>) -> Vec<Todo> {
    latest_plan_tool(&t.messages[..t.visible_len(boundary)], 0)
        .map_or_else(Vec::new, |(_, tool)| parse(&tool.payload.input()))
}

/// The latest completed `todowrite` call among `messages[from..]`: its message index and tool
/// part, without decompressing or materializing `tool.payload.input()`.
fn latest_plan_tool(messages: &[Message], from: usize) -> Option<(usize, &ToolPart)> {
    let slice = messages.get(from..)?;
    for (offset, m) in slice.iter().enumerate().rev() {
        let Message::Assistant(a) = m else { continue };
        for p in a.parts.iter().rev() {
            if let Part::Tool(t) = p
                && t.status == ToolStatus::Completed
                && t.name == "todowrite"
            {
                return Some((from + offset, t.as_ref()));
            }
        }
    }
    None
}

fn parse(input: &Value) -> Vec<Todo> {
    let Some(items) = input["todos"].as_array() else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| {
            let content = item["content"].as_str().filter(|c| !c.is_empty())?;
            let status = match item["status"].as_str() {
                Some("in_progress") => Status::InProgress,
                Some("completed") => Status::Completed,
                Some("cancelled") => Status::Cancelled,
                _ => Status::Pending,
            };
            Some(Todo { content: content.to_owned(), status })
        })
        .collect()
}

/// The todo the agent is on: the one in progress, else the next pending one, else the last
/// finished one.
pub fn current(todos: &[Todo]) -> Option<&Todo> {
    todos
        .iter()
        .find(|t| t.status == Status::InProgress)
        .or_else(|| todos.iter().find(|t| t.status == Status::Pending))
        .or_else(|| todos.iter().rev().find(|t| t.status == Status::Completed))
        .or(todos.first())
}

fn empty_todos() -> Rc<[Todo]> {
    thread_local! {
        static EMPTY: Rc<[Todo]> = Rc::from([]);
    }
    EMPTY.with(Rc::clone)
}

/// Shared-slice fast path for [`shown_todos`], avoiding per-poll and per-frame `Vec<Todo>` clones.
fn shown_todos_rc(host: &dyn TodosHost, id: &str) -> Rc<[Todo]> {
    if !host.is_session_running(id) {
        return empty_todos();
    }
    let Some(t) = host.transcript(id) else { return empty_todos() };
    let revert = host.session_revert(id);
    // Every poll asks: key on summary version (invariant across streaming text/reasoning deltas)
    // and the latest completed `todowrite` call's `(id, input_hash)` so streaming tokens or
    // sibling tools in the same assistant message never re-decompress/re-parse `payload.input()`.
    let (host_addr, scope) = (std::ptr::from_ref(host).cast::<()>().addr(), host.server_scope());
    let s_ver = host.transcript_summary_version(id);
    PLAN.with_borrow_mut(|entries| {
        if let Some(idx) = entries.iter().position(|c| c.host_addr == host_addr && c.scope == scope && c.session == id) {
            if idx > 0 { entries[..=idx].rotate_right(1); }
            let cached = &mut entries[0];
            if cached.revert.as_deref() == revert {
                if cached.summary_ver == s_ver {
                    return cached.shown();
                }
                let (prev_summary_ver, prev_all_ver, prev_vis) =
                    (cached.summary_ver, cached.all_ver, cached.visible_len);
                let all_ver = host.transcript_version(id);
                let vis = t.visible_len(revert);
                let visible = &t.messages[..vis];
                // Prefer `transcript_summary_changed_from` so streaming text deltas cannot evict
                // the edit ring; clamping by `prev_vis` also catches newly exposed messages when
                // an unloaded revert boundary resolves to a later index.
                let changed_from = host
                    .transcript_summary_changed_from(id, prev_summary_ver)
                    .or_else(|| host.transcript_changed_from(id, prev_all_ver));
                cached.summary_ver = s_ver;
                cached.all_ver = all_ver;
                cached.visible_len = vis;
                match changed_from {
                    Some(low) => {
                        let from = low.min(prev_vis).min(vis);
                        if let Some(found) = latest_plan_tool(visible, from) {
                            cached.apply_tool(Some(found));
                        } else if cached.at.is_some_and(|pos| pos >= from) {
                            cached.apply_tool(latest_plan_tool(&visible[..from], 0));
                        }
                    }
                    None => cached.apply_tool(latest_plan_tool(visible, 0)),
                }
                let out = cached.shown();
                trim_plan_budget(entries);
                return out;
            }
            let all_ver = host.transcript_version(id);
            let vis = t.visible_len(revert);
            cached.summary_ver = s_ver;
            cached.all_ver = all_ver;
            cached.visible_len = vis;
            cached.revert = revert.map(str::to_owned);
            cached.apply_tool(latest_plan_tool(&t.messages[..vis], 0));
            let out = cached.shown();
            trim_plan_budget(entries);
            return out;
        }
        let all_ver = host.transcript_version(id);
        let vis = t.visible_len(revert);
        let mut entry = CachedPlan {
            host_addr, scope: scope.to_owned(), session: id.to_owned(), summary_ver: s_ver, all_ver,
            visible_len: vis, revert: revert.map(str::to_owned), todos: empty_todos(),
            has_unfinished: false, at: None, tool_key: None,
        };
        entry.apply_tool(latest_plan_tool(&t.messages[..vis], 0));
        let out = entry.shown();
        entries.insert(0, entry);
        trim_plan_budget(entries);
        out
    })
}

/// The plan the pill shows: only while the session runs and work is left, so a finished or
/// abandoned plan never lingers.
pub fn shown_todos(host: &dyn TodosHost, id: &str) -> Vec<Todo> {
    shown_todos_rc(host, id).to_vec()
}

/// Seconds a finished todo's fill takes to close.
pub const CLOSE: f32 = 0.4;
/// How far the fill springs past full.
pub const BOUNCE: f32 = 0.4;

struct SeenCheck {
    scope: String, session: String, running: bool, has_transcript: bool, summary_ver: u64, revert: Option<String>,
}

impl SeenCheck {
    fn matches(&self, scope: &str, session: &str, running: bool, has_t: bool, summary_ver: u64, revert: Option<&str>) -> bool {
        self.scope == scope && self.session == session && self.running == running
            && self.has_transcript == has_t && self.summary_ver == summary_ver && self.revert.as_deref() == revert
    }

    fn update(slot: &mut Option<Self>, scope: &str, session: &str, running: bool, has_t: bool, summary_ver: u64, revert: Option<&str>) {
        if let Some(c) = slot {
            if c.scope != scope { scope.clone_into(&mut c.scope); }
            if c.session != session { session.clone_into(&mut c.session); }
            (c.running, c.has_transcript, c.summary_ver) = (running, has_t, summary_ver);
            if c.revert.as_deref() != revert { c.revert = revert.map(str::to_owned); }
        } else {
            *slot = Some(Self {
                scope: scope.to_owned(), session: session.to_owned(), running, has_transcript: has_t,
                summary_ver, revert: revert.map(str::to_owned),
            });
        }
    }
}

/// The open session's plan as last seen, and the todos that finished while it showed, each
/// filling its circle and striking its words on tracks of its own (t1150).
pub struct Ticks {
    scope: String,
    session: String,
    seen: Rc<[Todo]>,
    growing: HashMap<usize, Fill>,
    /// App-clock deadline of the latest unfinished fill in `growing`, cleared once settled.
    active_until: Option<f64>,
    /// The host's clock as of the last poll, which a filling todo is drawn at.
    now: f64,
    /// Last checked `(scope, session, running, has_transcript, summary_version, revert)` while no
    /// fill is animating. Interior-mutable so non-todo transcript edits or empty-to-empty tab
    /// switches skip mutating the tracked `Ticks` slot.
    seen_ver: RefCell<Option<SeenCheck>>,
}

impl Default for Ticks {
    fn default() -> Self {
        Self {
            scope: String::new(), session: String::new(), seen: empty_todos(),
            growing: HashMap::new(), active_until: None, now: 0.0, seen_ver: RefCell::new(None),
        }
    }
}

impl Ticks {
    /// True while at least one todo completion fill is still animating or awaiting its final
    /// settled frame in [`sync`] (O(1); false once settled even while completed fills remain).
    #[inline]
    pub fn has_active_fills(&self, now: f64) -> bool {
        self.active_until.is_some_and(|until| now <= until || self.now <= until)
    }
}

/// A todo finishing: its fill sweeps clockwise from the top, from the half it had round to a
/// full disc, then springs out past full and back, all about its centre and drawn afresh each
/// frame from `at`, the host's clock. From halfway through, a clip over its struck words opens
/// left to right at the same pace.
struct Fill {
    from: Status, start: f64, end_at: f64, secs: f32, bounce: f32,
    strike: Tween<[f32; 4]>, strike_cache: RefCell<Option<StrikeCache>>,
}
struct StrikeCache { wrap_bits: u32, stamp: (u64, u64), content_hash: u64, ranges: Box<[(usize, usize)]> }

impl Fill {
    fn new(from: Status, content: &str, wrap: f32, now: f64, secs: f32, bounce: f32) -> Self {
        let (w, _) = rune::text::measure(content, &[], ROW, Some(wrap));
        let w = if w.is_finite() { w.max(1.0) } else { 1.0 };
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        let bounce = if bounce.is_finite() { bounce.clamp(-0.999, 0.999) } else { 0.0 };
        // The clip runs on past the words to the widest a row can be, so a list that widens
        // later never cuts a finished strike; it opens at zero halfway through the fill.
        let (from_w, to_w) = (-w / 2.0, WIDEST);
        let strike = Duration::try_from_secs_f32((secs * (to_w - from_w) / w).max(0.0)).unwrap_or(Duration::ZERO);
        let close = secs * SWEEP_SHARE;
        let pop = rune::Spring::try_new(secs, bounce).unwrap_or(rune::Spring::NONE);
        let settle = pop.settling_duration_from(1.0, KICK, 1.0, 0.002);
        Fill {
            from, start: now, end_at: now + f64::from(close) + f64::from(settle) + 1e-4, secs, bounce,
            strike: Tween::linear([0.0, 0.0, from_w, TALLEST], [0.0, 0.0, to_w, TALLEST], strike),
            strike_cache: RefCell::new(None),
        }
    }

    /// Cached per-line strike spans; bypasses on `None` or mid-call `metrics_stamp` changes.
    fn strikes(&self, words: &str, wrap: f32, color: rune::Color) -> Vec<(usize, usize, Option<rune::Color>)> {
        let colored = |rs: &[(usize, usize)]| rs.iter().map(|&(s, e)| (s, e, Some(color))).collect::<Vec<_>>();
        let Some(stamp) = rune::text::metrics_stamp() else { return colored(&strike_spans(words, wrap)) };
        let (mut h, wrap_bits) = (DefaultHasher::new(), wrap.to_bits());
        words.hash(&mut h);
        let content_hash = h.finish();
        if let Some(hit) = self.strike_cache.borrow().as_ref().and_then(|c| {
            (c.wrap_bits == wrap_bits && c.stamp == stamp && c.content_hash == content_hash).then(|| colored(&c.ranges))
        }) { return hit; }
        let ranges = strike_spans(words, wrap);
        let out = colored(&ranges);
        if rune::text::metrics_stamp() == Some(stamp) {
            *self.strike_cache.borrow_mut() = Some(StrikeCache { wrap_bits, stamp, content_hash, ranges: ranges.into_boxed_slice() });
        }
        out
    }

    /// How far round the fill has swept (0 to 1) and its radius at `at`; `None` once settled.
    fn at(&self, at: f64) -> Option<(f32, f32)> {
        let t = (at - self.start).max(0.0) as f32;
        let close = self.secs * SWEEP_SHARE;
        if t < close {
            let u = 1.0 - t / close;
            return Some((1.0 - u * u, DISC_R));
        }
        let pop = rune::Spring::try_new(self.secs, self.bounce).unwrap_or(rune::Spring::NONE);
        let t = t - close;
        if t > pop.settling_duration_from(1.0, KICK, 1.0, 0.002) {
            return None;
        }
        Some((1.0, DISC_R * pop.sample(1.0, KICK, 1.0, t).0))
    }
}

/// Closes the list once its pill goes, so the next plan doesn't bring it back open (t1132),
/// starts a fill for each todo that has just finished, and draws each frame of those filling.
pub fn sync(host: &mut dyn TodosHost, now: f64, tx: &mut Tx) -> bool {
    if !host.active_route_matches_server() { return false; }
    let Some(id_ref) = host.active_session_id() else { return false };
    let scope_ref = host.server_scope();
    let running = host.is_session_running(id_ref);
    let (has_t, t_ver, revert_ref) = if running {
        (host.transcript(id_ref).is_some(), host.transcript_summary_version(id_ref), host.session_revert(id_ref))
    } else {
        (false, 0, None)
    };
    {
        let seen = host.todo_ticks();
        if !seen.has_active_fills(now)
            && seen.seen_ver.borrow().as_ref().is_some_and(|c| c.matches(scope_ref, id_ref, running, has_t, t_ver, revert_ref))
        {
            if !host.todo_open() || !seen.seen.is_empty() { return false; }
            host.set_todo_open(false);
            return true;
        }
    }
    let todos = if running { shown_todos_rc(host, id_ref) } else { empty_todos() };
    let (secs, bounce) = (CLOSE, BOUNCE);
    // Every poll comes here: with no active fill animating and the list as last seen (or both
    // sessions empty with no fills), nothing changes, so the tracked `Ticks` slot isn't dirtied.
    let seen = host.todo_ticks();
    let quiet = !seen.has_active_fills(now)
        && ((seen.scope == scope_ref && seen.session == id_ref && (Rc::ptr_eq(&seen.seen, &todos) || seen.seen == todos))
            || (seen.growing.is_empty() && seen.seen.is_empty() && todos.is_empty()));
    if quiet {
        SeenCheck::update(&mut seen.seen_ver.borrow_mut(), scope_ref, id_ref, running, has_t, t_ver, revert_ref);
        if !host.todo_open() || current(&todos).is_some() { return false; }
        host.set_todo_open(false);
        return true;
    }
    let (scope, id, revert_owned) = (scope_ref.to_owned(), id_ref.to_owned(), revert_ref.map(str::to_owned));
    let reduced = host.reduced_motion();
    let ticks = host.todo_ticks_mut();
    let was_filling = ticks.growing.values().any(|f| f.at(ticks.now).is_some());
    ticks.now = now;
    if ticks.scope != scope || ticks.session != id {
        *ticks = Ticks { scope, session: id, now, ..Ticks::default() };
    } else if !reduced && secs > 0.0 && !(Rc::ptr_eq(&ticks.seen, &todos) || ticks.seen == todos) {
        let mut wrap = None;
        for (k, t) in todos.iter().enumerate() {
            let was = ticks.seen.get(k).filter(|prev| prev.content == t.content).map(|prev| prev.status);
            if let Some(was) = was.filter(|st| *st != Status::Completed && t.status == Status::Completed) {
                let w = *wrap.get_or_insert_with(|| words_width(&todos));
                ticks.growing.insert(k, Fill::new(was, &t.content, w, now, secs, bounce));
            }
        }
    }
    ticks.seen = Rc::clone(&todos);
    *ticks.seen_ver.borrow_mut() = Some(SeenCheck {
        scope: ticks.scope.clone(), session: ticks.session.clone(), running,
        has_transcript: has_t, summary_ver: t_ver, revert: revert_owned,
    });
    ticks.growing.retain(|k, _| todos.get(*k).is_some_and(|t| t.status == Status::Completed));
    let mut active_until: Option<f64> = None;
    for f in ticks.growing.values() {
        if f.at(now).is_some() {
            active_until = Some(active_until.map_or(f.end_at, |cur| cur.max(f.end_at)));
        }
    }
    ticks.active_until = active_until;
    let filling = active_until.is_some();
    if filling {
        tx.wake_after(Duration::ZERO);
    }
    let changed = filling || was_filling;
    if !host.todo_open() || current(&todos).is_some() {
        return changed;
    }
    host.set_todo_open(false);
    true
}

/// The list's width for these todos: its widest todo's words on one line, from 240 to 400.
fn panel_width(todos: &[Todo]) -> f32 {
    let widest = todos.iter().map(|t| rune::text::measure(&t.content, &[], ROW, None).0).fold(0.0, f32::max);
    // Panel inset 4 + hairline 0.5, row inset 6, glyph 16 and its gap 8.
    let natural = 2.0 * (PAD + 0.5 + 6.0) + 16.0 + 8.0 + widest;
    natural.clamp(240.0, 400.0).ceil()
}

/// The width a row's words wrap to.
fn words_width(todos: &[Todo]) -> f32 {
    panel_width(todos) - 2.0 * (PAD + 0.5 + 6.0) - 16.0 - 8.0
}

/// "2 of 5 todos done", the pill's and list's name for screen readers (`todo-pill.tsx:31`).
fn label(todos: &[Todo]) -> String {
    let done = todos.iter().filter(|t| t.status == Status::Completed).count();
    opencode_i18n::plural!("session.todo.label", todos.len(), done = done)
}

/// Toggles the todo plan popover, notifies sibling popovers, and reveals the active todo.
pub fn toggle_pill(host: &mut dyn TodosHost, id: &str, tx: &mut Tx) {
    let open = !host.todo_open();
    host.set_todo_open(open);
    host.on_todo_toggled(open);
    session_view::popover::motion::toggled(host.knobs(), tx, open);
    if open {
        reveal_current(host, id, tx);
    }
}

/// The pill: the current todo's glyph and words, cut with a fade past 260, and "+2" when more
/// than one is in progress.
pub fn pill<H: TodosHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    let chip = pill_shell(host, p, id)?;
    let sid = id.to_owned();
    Some(chip.on_press(move |s: &mut H, tx: &mut Tx| toggle_pill(s, &sid, tx)))
}

fn pill_shell(host: &dyn TodosHost, p: &Pal, id: &str) -> Option<El> {
    let todos = shown_todos_rc(host, id);
    let now = current(&todos)?;
    let more = todos.iter().filter(|t| t.status == Status::InProgress).count().saturating_sub(1);
    let pill_key = format!("todo-pill-{id}");
    let mut chip = host.todo_chip(p, &pill_key, label(&todos), host.todo_open())
        .pl(8.0).gap(6.0).shrink().min_w(0.0)
        .child(glyph(p, now.status, 0.0, None))
        .child(text(now.content.clone()).key(format!("todo-now-{id}")).dir(rune::Direction::Auto).font(UI).color(p.text).truncate_fade().max_w(PILL_TEXT_MAX).shrink().min_w(0.0));
    if more > 0 {
        // Desktop's compact `Badge`: 16 tall, a hairline over `layer-02`.
        let hairline = rune::Shadow { spread: 0.5, color: p.border, inset: true, ..rune::Shadow::default() };
        chip = chip.child(
            row().key(format!("todo-more-{id}")).h(16.0).px(4.0).center().radius(2.0).fill(p.layer2).box_shadow(hairline)
                .child(text(opencode_i18n::t!("session.todo.moreInProgress", count = more)).dir(rune::Direction::Ltr).font(BADGE).color(p.muted)),
        );
    }
    Some(chip)
}

/// The list (`session-todo-panel`), at once above the pill, start edges aligned: every todo
/// with its glyph, the one in progress in full text, finished ones struck through and faint.
/// At least 240 wide, at most 400, its words wrapping; past 232 it scrolls, keeping the todo in
/// progress in view.
pub fn panel<H: TodosHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    let content = build_panel_content(host, p, id)?;
    // `MenuScroll` (`todo-pill.tsx:85`). What it holds comes in with the list, not on fades of its
    // own, and changes at once; only a finishing todo's fill springs, on its own curves.
    let viewport = col().transition(rune::Transition::none()).w_full().max_h(MAX_H).scroll_edge_fade(12.0).scroll_margin(PAD).motion(rune::Spring::NONE);
    let rows = session_view::scroller::scroller(format!("todo-scroll-{id}")).bar(session_view::scroller::Bar::MenuScroll).build::<H>(p, viewport, content.list);
    Some(build_panel_frame::<H>(host.knobs(), p, id, content.width, content.label, rows).on_press(|_: &mut H| {}))
}

struct PanelContent {
    list: El,
    width: f32,
    label: String,
}

fn build_panel_content(host: &dyn TodosHost, p: &Pal, id: &str) -> Option<PanelContent> {
    if !host.todo_open() { return None; }
    let todos = shown_todos_rc(host, id);
    if todos.is_empty() { return None; }
    let (scope, ticks) = (host.server_scope(), host.todo_ticks());
    let same_ticks = ticks.scope == scope && ticks.session == id;
    let width = panel_width(&todos);
    let wrap = width - 2.0 * (PAD + 0.5 + 6.0) - 16.0 - 8.0;
    let mut env = DefaultHasher::new();
    (p.theme, p.generation, p.dark, p.forced, p.readable, rune::text::font_epoch(), wrap.to_bits()).hash(&mut env);
    let mut key_buf = [0u8; 32];
    let mut list = col().key("todo-list").transition(rune::Transition::none()).w_full().padding(PAD);
    for (k, t) in todos.iter().enumerate() {
        let color = match t.status { Status::InProgress => p.text, Status::Pending => p.muted, Status::Completed | Status::Cancelled => p.faint };
        let fill = same_ticks.then(|| ticks.growing.get(&k)).flatten();
        let make = || row().transition(rune::Transition::none()).w_full().px(6.0).py(4.0).gap(8.0)
            .radius(session_view::popover::LIST.row_radius)
            .fill(session_view::popover::lit(p, t.status == Status::InProgress))
            .child(el().h(ROW.line_height).center().transition(rune::Transition::none()).child(glyph(p, t.status, ticks.now, fill)))
            .child(words(t, color, wrap, fill));
        let key = format_index_key(b"todo-", k, &mut key_buf);
        list = list.child(if fill.is_some() { make().key(key) } else {
            let mut h = env.clone();
            (t.status as u8, t.content.as_str()).hash(&mut h);
            rune::memo(key, h.finish(), make)
        });
    }
    Some(PanelContent { list, width, label: label(&todos) })
}

fn build_panel_frame<H: TodosHost + 'static>(
    knobs: &Knobs,
    p: &Pal,
    id: &str,
    width: f32,
    label: String,
    rows: El,
) -> El {
    let pill_key = format!("todo-pill-{id}");
    session_view::popover::surface::<H>(
        p,
        session_view::popover::LIST,
        format!("todo-panel-{id}"),
        label,
    )
    .role("dialog")
    .above(pill_key.clone(), 8.0)
    .w(width)
    .clip_soft(0.0)
    .focusable(true)
    .tab_index(-1)
    .focus_return(pill_key)
    .transition(session_view::popover::motion::transition(
        knobs,
        rune::Side::Top,
        rune::Align::Start,
    ))
    .child(rows)
}

/// Keeps the todo in progress in view when the list opens or the plan moves on.
pub fn reveal_current(host: &dyn TodosHost, id: &str, tx: &mut Tx) {
    if let Some(k) = shown_todos_rc(host, id).iter().position(|t| t.status == Status::InProgress) {
        tx.scroll_into_view_in(format!("todo-scroll-{id}"), format!("todo-{k}"));
    }
}

fn default_chip(knobs: &Knobs, p: &Pal, key: &str, label: String, open: bool) -> El {
    let bg = match (open, p.dark) {
        (false, _) => session_view::composer::composer_fill(p),
        (true, false) => p.layer1,
        (true, true) => p.layer2,
    };
    let [far, near, ring, edge] = p.raised;
    let chip = row().key(key).role("button").label(label).expanded(open).focus_default(p)
        .h(session_view::jump::chip_height())
        .px(10.0).gap(8.0).center_y().radius(knobs.get(&session_view::knobs::CAPSULE_RADIUS)).fill(bg)
        .box_shadow(far).box_shadow(near).box_shadow(ring).box_shadow(edge);
    if open { chip } else { chip.hover(p.hover).press(p.pressed) }
}

/// A row's words, struck through once finished. A todo finishing draws its strike: the same
/// words, struck with clear glyphs, over its own, in a clip that opens left to right.
fn words(t: &Todo, color: rune::Color, wrap: f32, fill: Option<&Fill>) -> El {
    let words = || text(t.content.clone()).dir(rune::Direction::Auto).font(ROW).wrap().w_full();
    let own = words().key("text").color(color);
    let own = if t.finished() && fill.is_none() { own.strikes(strike_spans(&t.content, wrap).into_iter().map(|(s, e)| (s, e, None))) } else { own };
    el().key("words").grow(1.0).shrink().min_w(0.0).transition(rune::Transition::none()).instant_changes().child(own).children(fill.map(|fill| {
        el().key("strike").transition(rune::Transition::none()).absolute(0.0, 0.0).w_full().h_full().clip_soft(0.0).live_rect(&fill.strike)
            .child(words().color(rune::Color::TRANSPARENT).strikes(fill.strikes(&t.content, wrap, color)))
    }))
}

/// One strike range per line `words` wraps to at `wrap`, from each line's first word to its last.
fn strike_spans(words: &str, wrap: f32) -> Vec<(usize, usize)> {
    if rune::text::measure(words, &[], ROW, None).0 <= wrap { return vec![(0, words.len())]; }
    let (mut spans, mut at) = (Vec::new(), 0);
    for chunk in words.split_inclusive(char::is_whitespace) {
        let word = chunk.trim_end();
        if !word.is_empty() { spans.push((at, at + word.len())); }
        at += chunk.len();
    }
    let Some(&first) = spans.first() else { return Vec::new() };
    let last = spans.len() - 1;
    if last == 0 { return vec![first]; }
    let lines = |end: usize| (rune::text::measure(&words[..end], &[], ROW, Some(wrap)).1 / ROW.line_height).round();
    let total = lines(spans[last].1);
    if total.is_nan() || total <= 1.0 { return vec![(first.0, spans[last].1)]; }
    let (mut out, mut i, mut cur) = (Vec::new(), 0, 1.0_f32);
    loop {
        if i >= last || cur >= total { out.push((spans[i].0, spans[last].1)); return out; }
        let (mut lo, mut hi, mut next_line) = (i + usize::from(i > 0 || cur > 1.0), last, total);
        while lo < hi {
            let mid = lo.midpoint(hi);
            let n = lines(spans[mid].1);
            if n > cur { (hi, next_line) = (mid, n); } else { lo = mid + 1; }
        }
        if lo > i { out.push((spans[i].0, spans[lo - 1].1)); }
        (i, cur) = (lo, next_line);
    }
}

/// Desktop's 16 pt status glyph: a ring, half filled in progress, filled when done, struck
/// through when cancelled.
fn glyph(p: &Pal, status: Status, now: f64, fill: Option<&Fill>) -> El {
    let (shape, color) = match status {
        Status::Pending => (&PENDING, p.icon_faint),
        Status::InProgress => (&IN_PROGRESS, p.warning),
        Status::Completed => (&PENDING, p.icon_muted),
        Status::Cancelled => (&CANCELLED, p.icon_faint),
    };
    let filling = fill.and_then(|f| f.at(now).map(|(swept, r)| (f.from, swept, r)));
    let filling = filling.or((status == Status::Completed).then_some((Status::Completed, 1.0, DISC_R)));
    let shape = if filling.is_some() { &PENDING } else { shape };
    el().key("todo-glyph")
        .size(16.0, 16.0)
        .transition(rune::Transition::none())
        .child(icon(shape, 16.0).key("shape").color(color).transition(rune::Transition::none()).instant_changes())
        .children(filling.map(|(from, swept, r)| {
            canvas(disc(from, swept, r, color)).key("disc").absolute(0.0, 0.0).size(16.0, 16.0).transition(rune::Transition::none())
        }))
}

/// A finishing todo's fill, `r` points about the glyph's centre.
fn disc(from: Status, swept: f32, r: f32, color: rune::Color) -> Shape {
    use std::f32::consts::{FRAC_PI_2, PI, TAU};
    let (start, rest) = if from == Status::InProgress { (FRAC_PI_2, PI) } else { (-FRAC_PI_2, TAU) };
    let end = -FRAC_PI_2 + rest * swept + if from == Status::InProgress { TAU } else { 0.0 };
    // Within a few degrees of closing it draws closed, so no hairline shows at the seam.
    let closed = end - start > TAU - 0.12;
    let (start, end) = if closed { (-FRAC_PI_2, -FRAC_PI_2 + TAU) } else { (start, end) };
    let steps = ((end - start) / TAU * 64.0).ceil().max(1.0) as usize;
    let at = |a: f32| [8.0 + r * a.cos(), 8.0 + r * a.sin()];
    let mut points: Vec<[f32; 2]> = (0..=steps).map(|i| at(start + (end - start) * i as f32 / steps as f32)).collect();
    if !closed {
        points.push([8.0, 8.0]);
    }
    Shape::new().fill(points, color)
}

const DISC_R: f32 = 4.0;
const KICK: f32 = 3.5;
const SWEEP_SHARE: f32 = 0.6;
const RING: &str = r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor"/>"#;
static PENDING: Icon = Icon { name: "todo-pending", view: 16.0, body: RING };
static IN_PROGRESS: Icon = Icon {
    name: "todo-in-progress",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor"/><path d="M8 4a4 4 0 0 0 0 8V4Z" fill="currentColor"/>"#,
};
static CANCELLED: Icon = Icon {
    name: "todo-cancelled",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor"/><path d="M3.5 12.5 12.5 3.5" stroke="currentColor"/>"#,
};
const PILL_TEXT_MAX: f32 = 260.0;
const PAD: f32 = session_view::popover::LIST.inset;
const MAX_H: f32 = 232.0;
const WIDEST: f32 = 400.0;
const TALLEST: f32 = 2000.0;
const ROW: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const BADGE: TextStyle = TextStyle::new(11.0, 530.0).lh(11.0).tracking(0.05).features("\"tnum\"");
