//! A turn's work as Desktop's New timeline projects it (`session-ui/src/timeline-next/projection.ts`:
//! `turnRows`, `groupContent`, `groupNotices`; `rules.ts`: `contentShows`, `contentGroup`), by
//! Settings › Preferences › Timeline detail (`detail.rs`).
//!
//! Each kind of activity stands on its own row, folds into the turn's activity group, or doesn't
//! show, a failure included. What folds gathers across a turn's steps, up to the next row of its
//! own: thoughts, tool calls, notices and, where commentary folds, the text a later tool call
//! follows. Each subagent event, a launch, a follow-up or a report, is a row of its own in
//! timeline order, never counted (anomalyco/opencode#64017). Background shells are events: where
//! their setting groups them their launch joins the group, else launches one after another share
//! one events row ("Started 2 shells"), as reports one after another do; a report right after the
//! group that launched it finishes there. The thought the model is writing stands at
//! the turn's end as Thinking; finished, it settles where thoughts go. A group names what the
//! agent did (`activity::label`); one of thoughts alone is those thoughts, without a group.
//! Thoughts one after another with nothing between read as one thought (anomalyco/opencode#66349),
//! and while the turn runs the thoughts it ends on read as Thinking until something else shows.

mod labels;
pub mod codemode;
mod view;

pub use codemode::{output_after_from_script, script_output_for_blocks, script_output_for_steps, script_placement_locs};
pub use view::{block_row, calls, calls_row, events as events_row, file_run_head_is_card, group, group_disclosure_key, subagent as subagent_row, thought_row, thoughts};

use opencode_kit::model::{Assistant, Attachment, Notice, Part, ToolStatus};

use crate::activity::{events, rules};
use crate::detail::{Category, Detail, Placement};

/// One entry of a turn: a step, or a notice that folds with its work.
#[derive(Clone, Copy, Debug)]
pub enum Entry<'a> {
    Step(&'a Assistant),
    Notice(&'a Notice),
    /// A message the turn passes over without showing (a hidden notice).
    Skip,
    /// The run ended (an idle marker), unshown: a wake-up (a watch, a subagent, a job) can start
    /// another run in the same turn, and each run keeps its own answer ([`commentary`]).
    Idle,
}

/// Borrowed tool fields shared by direct (`Step::Tool`) and flattened (`Step::Synthetic`) steps.
#[derive(Clone, Copy)]
pub struct ToolRef<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub title: &'a str,
    pub status: &'a ToolStatus,
    pub files: &'a [Attachment],
    pub input: &'a serde_json::Value,
    pub metadata: &'a serde_json::Value,
}

/// One step inside a group, or on its own row.
#[derive(Debug)]
pub enum Step<'a> {
    Thought { msg: &'a str, index: usize, body: &'a str, secs: Option<i64>, took_ms: Option<i64>, started: i64 },
    Tool { id: &'a str, name: &'a str, title: &'a str, status: &'a ToolStatus, files: &'a [Attachment], input: &'a serde_json::Value, metadata: &'a serde_json::Value },
    /// A synthetic tool call or script error flattened from a Code Mode `execute` part (`opencode#67341`).
    Synthetic(std::rc::Rc<codemode::SyntheticTool>),
    Notice(&'a Notice),
    Text { body: &'a str },
    Change { msg: &'a str, script: &'a str, index: usize, file: &'a serde_json::Value },
}

impl<'a> Step<'a> {
    fn thought(msg: &'a str, index: usize, body: &'a str, started: i64, completed: Option<i64>) -> Self {
        let took_ms = completed.filter(|_| started > 0).map(|c| (c - started).max(0));
        let secs = took_ms.map(|ms| (ms as f64 / 1000.0).round() as i64);
        Step::Thought { msg, index, body, secs, took_ms, started }
    }

    /// Tool fields when `self` is either `Step::Tool` or `Step::Synthetic`.
    pub fn tool_ref(&self) -> Option<ToolRef<'_>> {
        match self {
            Step::Tool { id, name, title, status, files, input, metadata } => Some(ToolRef { id, name, title, status, files, input, metadata }),
            Step::Synthetic(s) => Some(ToolRef { id: &s.id, name: &s.name, title: "", status: &s.status, files: &s.files, input: &s.input, metadata: &s.metadata }),
            _ => None,
        }
    }
}

/// How calls on their own row draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Calls {
    /// One call as itself.
    One,
    /// Plain reads sharing a line.
    Reads,
    /// Edits, writes and patches sharing a file card.
    Files,
}

/// Which sub-item inside a transcript entry/part a [`Loc`] names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocKind {
    Direct,
    Notice,
    Thought(u32),
    Change(u32),
    FlattenedCall(u32),
    FlattenedError,
}

/// Where a group's step comes from so virtual rows reconstruct it without re-folding the turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Loc {
    pub entry: u32,
    pub part: u32,
    pub kind: LocKind,
}

impl Loc {
    pub fn step<'a>(self, messages: &'a [opencode_kit::model::Message], script_diffs: bool) -> Option<Step<'a>> {
        use opencode_kit::model::Message;
        let m = messages.get(self.entry as usize)?;
        if self.kind == LocKind::Notice {
            return match m {
                Message::Notice(n) => Some(Step::Notice(n)),
                _ => None,
            };
        }
        let a = match m {
            Message::Assistant(a) => a,
            Message::Note { step, .. } => &**step,
            _ => return None,
        };
        Some(match (a.parts.get(self.part as usize)?, self.kind) {
            (Part::Text { text }, _) => Step::Text { body: text },
            (Part::Reasoning { text, started, completed }, LocKind::Thought(n)) => Step::thought(&a.id, n as usize, text, *started, *completed),
            (Part::Tool { id, status, name, metadata, .. }, LocKind::Change(idx)) => {
                Step::Change { msg: &a.id, script: id, index: idx as usize, file: rules::script_change_at(name, status, metadata, idx as usize)? }
            }
            (Part::Tool { id, status, metadata, files, .. }, LocKind::FlattenedCall(idx)) => {
                Step::Synthetic(codemode::resolve_shared_part(id, status, metadata, files, Some(idx), script_diffs)?)
            }
            (Part::Tool { id, status, metadata, files, .. }, LocKind::FlattenedError) => {
                Step::Synthetic(codemode::resolve_shared_part(id, status, metadata, files, None, script_diffs)?)
            }
            (Part::Tool { id, name, title, status, input, files, metadata }, _) => Step::Tool { id, name, title, status, files, input, metadata },
            _ => return None,
        })
    }
}

/// One timeline row of a turn's assistant work.
#[derive(Debug)]
pub enum Block<'a> {
    /// Folded thoughts, tool calls, notices and commentary; `at`: each step's [`Loc`].
    Group { key: String, steps: Vec<Step<'a>>, at: Vec<Loc> },
    Text { key: String, body: &'a str, msg: usize, part: usize, live: bool },
    /// Background shells started together, or reporting back one after another, as one events
    /// row (`groupContent`'s `events`, `groupNotices`): "Started 2 shells".
    Events { key: String, steps: Vec<Step<'a>>, at: Vec<Loc> },
    /// One subagent event, a call or a report, on a row of its own (`groupContent`'s
    /// `subagent`, anomalyco/opencode#64017); `at` locates its step directly inside the turn.
    Subagent { key: String, step: Step<'a>, at: Loc },
    /// A question call, once answered, dismissed or failed (`question_row`).
    Question { id: &'a str, status: &'a ToolStatus, input: &'a serde_json::Value, metadata: &'a serde_json::Value, at: Loc },
    /// Thoughts on a row of their own, one after another with nothing between (`groupContent`'s
    /// `thought`): Thinking separately, or (`live`) the row that stands at the end of a running
    /// turn in place of the status line (`TimelineRow.Thinking`): the thought the model is
    /// writing after the finished ones it follows (`before`), or the finished thoughts the turn
    /// ends on. Its key is its first thought's, so a thought joining it keeps the row.
    Thought { key: String, steps: Vec<Step<'a>>, at: Vec<Loc>, live: bool },
    /// Calls on their own row (their kind shows separately).
    Calls { key: String, kind: Calls, steps: Vec<Step<'a>>, at: Vec<Loc> },
}

/// Whether every step is a thought, or every step a notice: notices never join a run of
/// thoughts (`projection.ts`'s `joins`).
fn all_thoughts(group: &[Step]) -> bool {
    !group.is_empty() && group.iter().all(|s| matches!(s, Step::Thought { .. }))
}

fn all_notices(group: &[Step]) -> bool {
    !group.is_empty() && group.iter().all(|s| matches!(s, Step::Notice(_)))
}

/// The row key of a notice, delivered or still waiting ("`PendingNotice`"): a subagent's
/// report on the row its call made, a background shell's in the events that report, else the
/// notice's own, or the activity group's it opens when notices fold into one (`fold_with`). A
/// waiting notice becomes the delivered row under the same key, so delivery keeps its row.
pub fn notice_row_key(n: &Notice, detail: &Detail) -> String {
    match events::notice_event(n) {
        Some(ev) if ev.kind == events::Kind::Subagent => format!("a-{}", n.id),
        Some(_) => format!("c-ev-{}", n.id),
        None if crate::detail::notice_folds(n, detail) => format!("c-{}", n.id),
        None => format!("n-{}", n.id),
    }
}

/// The finished thoughts the rows so far end on, with nothing after them, taken off: the open
/// group's last steps, or the row of thoughts last pushed (`trailingThoughts`,
/// `projection.ts:632-637`), and the key they stood under. A live thought row keeps the
/// activity group's key (`c-`) it becomes when a call follows, and the group keeps it after.
fn take_tail<'a>(out: &mut Vec<Block<'a>>, group: &mut Vec<Step<'a>>, at: &mut Vec<Loc>, key: &mut Option<String>) -> (Vec<Step<'a>>, Vec<Loc>, Option<String>) {
    if group.is_empty() {
        if !matches!(out.last(), Some(Block::Thought { live: false, .. })) {
            return (Vec::new(), Vec::new(), key.take());
        }
        return match out.pop() {
            Some(Block::Thought { key: k, steps, at: locs, .. }) => (steps, locs, Some(k)),
            _ => (Vec::new(), Vec::new(), key.take()),
        };
    }
    let from = group.iter().rposition(|s| !matches!(s, Step::Thought { .. })).map_or(0, |i| i + 1);
    let tail_at = at.split_off(from);
    let tail = group.split_off(from);
    // Only a group of thoughts alone hands its key on; one a call remains in keeps it.
    let kept = if from == 0 { key.take() } else { None };
    (tail, tail_at, kept)
}

/// Whether a live thought row stands at the end of a running turn in place of the status line
/// (`timeline-next/rules.ts`'s `liveThinkingShows`): wherever thinking isn't hidden, so the user
/// sees the streaming thought summary and can open the thought live even when settled thoughts
/// fold into the activity group.
pub fn live_thinking_shows(detail: &Detail) -> bool {
    detail.placement(Category::Thinking) != Placement::Hidden
}

/// Whether the turn `messages` end on ends in thoughts: its last part that shows is a thought,
/// with only empty words, hidden calls or a run's end after it. A read of the last parts, not
/// a fold of the turn, for the status line each poll asks about (`working::thinking`).
pub fn ends_in_thought(messages: &[opencode_kit::model::Message], detail: &Detail) -> bool {
    use opencode_kit::model::{Message, NoticeKind};
    for m in messages.iter().rev() {
        let a = match m {
            Message::Assistant(a) => a,
            Message::Notice(n) if n.kind == NoticeKind::Idle || crate::detail::notice_placement(n, detail) == Placement::Hidden => continue,
            _ => return false,
        };
        for part in a.parts.iter().rev() {
            match part {
                Part::Text { text } if text.trim().is_empty() => {}
                Part::Reasoning { .. } => return true,
                Part::Tool { name, input, status, metadata, .. } if rules::rule(name, input).hidden || (rules::stopped(status, metadata) && input.as_object().is_none_or(|o| o.is_empty())) => {}
                _ => return false,
            }
        }
    }
    false
}

/// A row of thoughts' key: its first thought's.
fn thought_row_key(steps: &[Step]) -> String {
    match steps.first() {
        Some(Step::Thought { msg, index, .. }) => format!("th-{msg}-{index}"),
        _ => String::from("th-"),
    }
}

/// Folds consecutive assistant messages (a turn's steps) as Desktop's timeline does, by the
/// default Timeline detail. `live`: the last one is still streaming.
pub fn fold<'a>(steps: &[&'a Assistant], live: bool) -> Vec<Block<'a>> {
    let entries: Vec<Entry<'a>> = steps.iter().map(|a| Entry::Step(a)).collect();
    fold_with(&entries, live, &Detail::default())
}

/// Whether an events block holds only reports (notices), or only launches (calls): the two never
/// share a row (`projection.ts`'s `joins`, `groupContent`).
fn events_of_notices(steps: &[Step]) -> bool {
    steps.iter().all(|s| matches!(s, Step::Notice(_)))
}

/// Whether the open activity group started the work `e` is about (`launches`).
fn launched(group: &[Step], e: &events::Event) -> bool {
    let Some(key) = events::work_key(e) else { return false };
    group.iter().any(|st| st.tool_ref().is_some() && crate::activity::label::step_event(st).is_some_and(|l| events::work_key(&l) == Some(key)))
}

/// A turn's `entries` as rows, by `detail`. `live`: the last step is still streaming. A block's
/// `msg` is its entry's index.
pub fn fold_with<'a>(entries: &[Entry<'a>], live: bool, detail: &Detail) -> Vec<Block<'a>> {
    fold_with_flags(entries, live, detail, false, false)
}

/// Like [`fold_with`], gated by `script_diffs` (the server's `full_codemode` flag,
/// `opencode#66509`) and `flatten_code_mode` (`opencode#67515`): with `flatten_code_mode`,
/// scripts flatten into native rows while `script_diffs` keeps script file diff cards active.
pub fn fold_with_flags<'a>(
    entries: &[Entry<'a>],
    live: bool,
    detail: &Detail,
    script_diffs: bool,
    flatten_code_mode: bool,
) -> Vec<Block<'a>> {
    let execute_block = script_diffs && !flatten_code_mode;
    let commentary = commentary(entries, !live);
    let mut out: Vec<Block<'a>> = Vec::new();
    let mut group: Vec<Step<'a>> = Vec::new();
    let mut at: Vec<Loc> = Vec::new();
    let mut key: Option<String> = None;
    // A group takes the key its first step seeded; one no step used (a live thought row's, or
    // one a separate block split off) never leaks past it.
    let flush = |out: &mut Vec<Block<'a>>, group: &mut Vec<Step<'a>>, at: &mut Vec<Loc>, key: &mut Option<String>| {
        let seeded = key.take();
        if !group.is_empty() {
            out.push(Block::Group { key: seeded.unwrap_or_else(|| String::from("c-")), steps: std::mem::take(group), at: std::mem::take(at) });
        }
    };
    // An events block joins the one before it only while nothing came between.
    let push_event = |out: &mut Vec<Block<'a>>, key: String, step: Step<'a>, loc: Loc| {
        let notice = matches!(step, Step::Notice(_));
        match out.last_mut() {
            Some(Block::Events { steps, at: locs, .. }) if events_of_notices(steps) == notice => { steps.push(step); locs.push(loc); }
            _ => out.push(Block::Events { key, steps: vec![step], at: vec![loc] }),
        }
    };
    let last = entries.iter().rposition(|e| matches!(e, Entry::Step(_)));
    for (mi, e) in entries.iter().enumerate() {
        let a = match e {
            Entry::Notice(n) => {
                // Background work reporting back (`groupNotices`): a subagent's report is a row of
                // its own; a shell's, right after the group that started it, finishes there, else
                // it is an event of its own.
                if let Some(ev) = events::notice_event(n) {
                    if ev.kind == events::Kind::Subagent {
                        flush(&mut out, &mut group, &mut at, &mut key);
                        out.push(Block::Subagent { key: notice_row_key(n, detail), step: Step::Notice(n), at: Loc { entry: mi as u32, part: 0, kind: LocKind::Notice } });
                    } else if !ev.failed && launched(&group, &ev) {
                        group.push(Step::Notice(n));
                        at.push(Loc { entry: mi as u32, part: 0, kind: LocKind::Notice });
                    } else {
                        flush(&mut out, &mut group, &mut at, &mut key);
                        push_event(&mut out, notice_row_key(n, detail), Step::Notice(n), Loc { entry: mi as u32, part: 0, kind: LocKind::Notice });
                    }
                    continue;
                }
                if all_thoughts(&group) {
                    flush(&mut out, &mut group, &mut at, &mut key);
                }
                if group.is_empty() {
                    key = Some(format!("c-{}", n.id));
                }
                group.push(Step::Notice(n));
                at.push(Loc { entry: mi as u32, part: 0, kind: LocKind::Notice });
                continue;
            }
            Entry::Skip | Entry::Idle => continue,
            Entry::Step(a) => *a,
        };
        let live_msg = live && Some(mi) == last && a.completed.is_none();
        // Keys count each kind apart, as the server's ordinals do: a thought arriving or
        // showing up in a refetched copy doesn't re-key the answer beside it.
        let (mut texts, mut thoughts) = (0, 0);
        for (pi, part) in a.parts.iter().enumerate() {
            let is_last = live_msg && pi + 1 == a.parts.len();
            // The group's key is its first step's: only that one formats it.
            let fold_in = |group: &mut Vec<Step<'a>>, at: &mut Vec<Loc>, key: &mut Option<String>, first: &dyn Fn() -> String, step: Step<'a>, kind: LocKind| {
                if key.is_none() {
                    *key = Some(first());
                }
                group.push(step);
                at.push(Loc { entry: mi as u32, part: pi as u32, kind });
            };
            match part {
                Part::Text { text } => {
                    let n = texts;
                    texts += 1;
                    // An empty text part shows nothing, live or not: its row arrives with its
                    // first words.
                    if text.trim().is_empty() {
                        continue;
                    }
                    let placement = if commentary.binary_search(&(mi, pi)).is_ok() { detail.placement(Category::Commentary) } else { Placement::Separate };
                    match placement {
                        Placement::Hidden => {}
                        Placement::Grouped => fold_in(&mut group, &mut at, &mut key, &|| format!("c-{}-t{n}", a.id), Step::Text { body: text }, LocKind::Direct),
                        Placement::Separate => {
                            flush(&mut out, &mut group, &mut at, &mut key);
                            out.push(Block::Text { key: format!("t-{}-{n}", a.id), body: text, msg: mi, part: pi, live: is_last });
                        }
                    }
                }
                Part::Reasoning { text, started, completed } => {
                    let n = thoughts;
                    thoughts += 1;
                    if detail.placement(Category::Thinking) == Placement::Hidden {
                        continue;
                    }
                    let step = Step::thought(&a.id, n, text, *started, *completed);
                    // The thought the model is writing stands at the end of the turn, even before
                    // its first words (`textShows`, `stepEvent`'s `reasoning`), after the finished
                    // thoughts it follows with nothing between (`projection.ts:568-575`, `before`).
                    let grouped = detail.placement(Category::Thinking) == Placement::Grouped;
                    // A thought that ended with no words still ends the running turn: it reads as
                    // Thinking until the next part arrives, rather than leaving its row for a
                    // moment before that part takes it.
                    if is_last && (completed.is_none() || text.trim().is_empty()) {
                        if grouped {
                            // Grouped (default): the unified status lane (`WordMorph`) rolls
                            // Working <-> Thinking (+ live heading) in one slot without mounting a
                            // separate floating Thinking row above Working.
                            if all_notices(&group) {
                                flush(&mut out, &mut group, &mut at, &mut key);
                            }
                            if group.is_empty() && key.is_none() {
                                key = Some(format!("c-{}-{n}", a.id));
                            }
                            if !text.trim().is_empty() {
                                fold_in(&mut group, &mut at, &mut key, &|| format!("c-{}-{n}", a.id), step, LocKind::Thought(n as u32));
                            }
                            continue;
                        }
                        let (mut steps, mut locs, _kept) = take_tail(&mut out, &mut group, &mut at, &mut key);
                        flush(&mut out, &mut group, &mut at, &mut key);
                        steps.push(step);
                        locs.push(Loc { entry: mi as u32, part: pi as u32, kind: LocKind::Thought(n as u32) });
                        let key = thought_row_key(&steps);
                        out.push(Block::Thought { key, steps, at: locs, live: true });
                        continue;
                    }
                    if text.trim().is_empty() {
                        // It still seeds the activity group's key, as it did while it ran, so
                        // the group a call after it opens is the row its Thinking stood on.
                        if grouped && group.is_empty() && key.is_none() {
                            key = Some(format!("c-{}-{n}", a.id));
                        }
                        continue;
                    }
                    match detail.placement(Category::Thinking) {
                        Placement::Grouped => {
                            if all_notices(&group) {
                                flush(&mut out, &mut group, &mut at, &mut key);
                            }
                            fold_in(&mut group, &mut at, &mut key, &|| format!("c-{}-{n}", a.id), step, LocKind::Thought(n as u32))
                        }
                        // A thought right after a row of thoughts joins it (`projection.ts:956-988`).
                        _ if group.is_empty() && matches!(out.last(), Some(Block::Thought { live: false, .. })) => {
                            if let Some(Block::Thought { steps, at: locs, .. }) = out.last_mut() {
                                steps.push(step);
                                locs.push(Loc { entry: mi as u32, part: pi as u32, kind: LocKind::Thought(n as u32) });
                            }
                        }
                        _ => {
                            flush(&mut out, &mut group, &mut at, &mut key);
                            out.push(Block::Thought { key: format!("th-{}-{n}", a.id), steps: vec![step], at: vec![Loc { entry: mi as u32, part: pi as u32, kind: LocKind::Thought(n as u32) }], live: false });
                        }
                    }
                }
                Part::Tool { id, name, title, status, input, files, metadata } => {
                    if name == "execute" && let Some(flat_parts) = codemode::shared_execute_parts(id, status, metadata, files, script_diffs, execute_block) {
                        let (calls, errors): (Vec<_>, Vec<_>) = flat_parts.iter().cloned().partition(|p| !p.id.ends_with(":error"));
                        for p in calls {
                            let loc_kind = p.id.rsplit(":call:").next().and_then(|s| s.parse::<u32>().ok()).map_or(LocKind::Direct, LocKind::FlattenedCall);
                            place_tool(&mut out, &mut group, &mut at, &mut key, detail, (mi, pi), Step::Synthetic(p), loc_kind);
                        }
                        if script_diffs {
                            place_changes(&mut out, &mut group, &mut at, &mut key, detail, (mi, pi), (&a.id, id, name, status, metadata));
                        }
                        for p in errors {
                            place_tool(&mut out, &mut group, &mut at, &mut key, detail, (mi, pi), Step::Synthetic(p), LocKind::FlattenedError);
                        }
                        continue;
                    }
                    let rule = rules::rule(name, input);
                    let empty = input.as_object().is_none_or(|o| o.is_empty());
                    if rule.hidden {
                        continue;
                    }
                    if rules::stopped(status, metadata) && empty {
                        if script_diffs {
                            place_changes(&mut out, &mut group, &mut at, &mut key, detail, (mi, pi), (&a.id, id, name, status, metadata));
                        }
                        continue;
                    }
                    if rule.alone {
                        if !matches!(status, ToolStatus::Pending | ToolStatus::Running) {
                            flush(&mut out, &mut group, &mut at, &mut key);
                            out.push(Block::Question { id, status, input, metadata, at: Loc { entry: mi as u32, part: pi as u32, kind: LocKind::Direct } });
                        }
                        continue;
                    }
                    let step = Step::Tool { id, name, title, status, files, input, metadata };
                    place_tool(&mut out, &mut group, &mut at, &mut key, detail, (mi, pi), step, LocKind::Direct);
                    if script_diffs {
                        place_changes(&mut out, &mut group, &mut at, &mut key, detail, (mi, pi), (&a.id, id, name, status, metadata));
                    }
                }
            }
        }
    }
    // When Thinking stands apart (Separate), the trailing thoughts read as a live Thinking row.
    // When Grouped (default), the unified status lane (`TurnTail`) owns and expands the trailing
    // thoughts in place, so they never duplicate inside the activity group above it.
    let live_thinking = live && live_thinking_shows(detail);
    let (tail, tail_at, _kept) = if live_thinking { take_tail(&mut out, &mut group, &mut at, &mut key) } else { (Vec::new(), Vec::new(), None) };
    flush(&mut out, &mut group, &mut at, &mut key);
    if !tail.is_empty() && detail.placement(Category::Thinking) == Placement::Separate {
        let key = thought_row_key(&tail);
        out.push(Block::Thought { key, steps: tail, at: tail_at, live: true });
    }
    out
}

/// Places one direct or flattened tool step according to `detail` (`turnRows`, `opencode#67341`).
#[allow(clippy::too_many_arguments)]
fn place_tool<'a>(
    out: &mut Vec<Block<'a>>,
    group: &mut Vec<Step<'a>>,
    at: &mut Vec<Loc>,
    key: &mut Option<String>,
    detail: &Detail,
    (mi, pi): (usize, usize),
    step: Step<'a>,
    loc_kind: LocKind,
) {
    let Some(t) = step.tool_ref() else { return };
    let rule = rules::rule(t.name, t.input);
    if rule.hidden {
        return;
    }
    let id = t.id.to_owned();
    let failed = rules::failed(t.name, t.status, t.metadata);
    let placement = detail.placement(rule.category);
    let flush = |out: &mut Vec<Block<'a>>, group: &mut Vec<Step<'a>>, at: &mut Vec<Loc>, key: &mut Option<String>| {
        let seeded = key.take();
        if !group.is_empty() {
            out.push(Block::Group { key: seeded.unwrap_or_else(|| String::from("c-")), steps: std::mem::take(group), at: std::mem::take(at) });
        }
    };
    if rule.category == Category::Subagents {
        if placement != Placement::Hidden {
            flush(out, group, at, key);
            out.push(Block::Subagent { key: format!("a-{id}"), step, at: Loc { entry: mi as u32, part: pi as u32, kind: loc_kind } });
        }
        return;
    }
    match placement {
        Placement::Hidden => {}
        Placement::Grouped if rule.layout != rules::Layout::Event || !failed => {
            if key.is_none() {
                *key = Some(format!("c-{id}"));
            }
            group.push(step);
            at.push(Loc { entry: mi as u32, part: pi as u32, kind: loc_kind });
        }
        _ if rule.layout == rules::Layout::Event => {
            flush(out, group, at, key);
            let loc = Loc { entry: mi as u32, part: pi as u32, kind: loc_kind };
            let notice = matches!(step, Step::Notice(_));
            match out.last_mut() {
                Some(Block::Events { steps, at: locs, .. }) if events_of_notices(steps) == notice => { steps.push(step); locs.push(loc); }
                _ => out.push(Block::Events { key: format!("c-ev-{id}"), steps: vec![step], at: vec![loc] }),
            }
        }
        _ => {
            flush(out, group, at, key);
            let loc = Loc { entry: mi as u32, part: pi as u32, kind: loc_kind };
            let kind = if grouped_read(&step) {
                Calls::Reads
            } else if !failed && file_tool(&step) {
                Calls::Files
            } else {
                Calls::One
            };
            match out.last_mut() {
                Some(Block::Calls { kind: k, steps, at: locs, .. }) if *k == kind && (kind == Calls::Files || (kind == Calls::Reads && steps.first().map(source_call_id) == Some(source_call_id(&step)))) => { steps.push(step); locs.push(loc); }
                _ => out.push(Block::Calls { key: format!("p-{id}"), kind, steps: vec![step], at: vec![loc] }),
            }
        }
    }
}

/// A script's changes, right after it, placed by the Edits setting even where the script itself
/// hides (`scriptChangeItems`, `placeScriptChange`): in the group, beside the files edited around
/// them, or not at all. `(mi, pi)`: the script's entry and part.
#[allow(clippy::type_complexity)]
fn place_changes<'a>(
    out: &mut Vec<Block<'a>>,
    group: &mut Vec<Step<'a>>,
    at: &mut Vec<Loc>,
    key: &mut Option<String>,
    detail: &Detail,
    (mi, pi): (usize, usize),
    (msg, id, name, status, metadata): (&'a str, &'a str, &str, &ToolStatus, &'a serde_json::Value),
) {
    let placement = detail.placement(Category::Edit);
    if placement == Placement::Hidden {
        return;
    }
    for (k, file) in rules::script_changes(name, status, metadata) {
        let step = Step::Change { msg, script: id, index: k, file };
        if placement == Placement::Grouped {
            if group.is_empty() {
                *key = Some(format!("c-{msg}-{id}-f{k}"));
            }
            group.push(step);
            at.push(Loc { entry: mi as u32, part: pi as u32, kind: LocKind::Change(k as u32) });
            continue;
        }
        if !group.is_empty() {
            let key = key.take().unwrap_or_else(|| String::from("c-"));
            out.push(Block::Group { key, steps: std::mem::take(group), at: std::mem::take(at) });
        }
        let loc = Loc { entry: mi as u32, part: pi as u32, kind: LocKind::Change(k as u32) };
        match out.last_mut() {
            Some(Block::Calls { kind: Calls::Files, steps, at: locs, .. }) => { steps.push(step); locs.push(loc); }
            _ => out.push(Block::Calls { key: format!("p-{msg}-{id}-f{k}"), kind: Calls::Files, steps: vec![step], at: vec![loc] }),
        }
    }
}

/// The turn's commentary (`turnCommentary`, `session-ui/src/timeline/commentary.ts`,
/// anomalyco/opencode#64917), by entry and part, run by run: a prompt starts a turn, but wake-ups
/// from watches, subagents and jobs add idle-bounded runs to it, and each run keeps its own answer
/// out of the activity group. A run an idle marker closed is settled; the turn's last run is
/// settled once the turn is (`settled`). Sorted, for `binary_search`.
fn commentary(entries: &[Entry], settled: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    for (i, e) in entries.iter().enumerate() {
        if matches!(e, Entry::Idle) {
            run_commentary(entries, from..i, true, &mut out);
            from = i + 1;
        }
    }
    run_commentary(entries, from..entries.len(), settled, &mut out);
    out
}

/// One run's commentary (`runCommentary`): provider `native.phase` labels take precedence over
/// tool order (`commentary` always groups, `final_answer` never groups); otherwise text before
/// the run's last tool call is commentary. A `settled` run whose every visible text would be
/// commentary keeps its last as the answer, so an interrupted or tool-ending run still leaves
/// something to read.
fn run_commentary(entries: &[Entry], run: std::ops::Range<usize>, settled: bool, out: &mut Vec<(usize, usize)>) {
    use opencode_kit::model::TextPhase;
    let parts = || entries[run.clone()].iter().zip(run.clone()).flat_map(|(e, mi)| {
        let step = match e {
            Entry::Step(a) => Some(*a),
            Entry::Notice(_) | Entry::Skip | Entry::Idle => None,
        };
        step.into_iter().flat_map(move |a| a.parts.iter().enumerate().map(move |(pi, p)| ((mi, pi), p, a.text_phase(pi))))
    });
    let last_tool = parts().rfind(|(_, p, _)| matches!(p, Part::Tool { .. })).map(|(at, _, _)| at);
    let start = out.len();
    for (at, p, phase) in parts() {
        if !matches!(p, Part::Text { .. }) {
            continue;
        }
        let is_commentary = phase == Some(TextPhase::Commentary)
            || (phase != Some(TextPhase::FinalAnswer) && last_tool.is_some_and(|lt| at < lt));
        if is_commentary {
            out.push(at);
        }
    }
    if start == out.len() {
        return;
    }
    let slice = &out[start..];
    let has_answer = parts().any(|(at, p, _)| {
        matches!(p, Part::Text { text } if !text.trim().is_empty()) && slice.binary_search(&at).is_err()
    });
    if settled && !has_answer {
        let last_visible = parts().rfind(|(_, p, _)| matches!(p, Part::Text { text } if !text.trim().is_empty())).map(|(at, _, _)| at);
        if let Some(answer) = last_visible
            && let Some(i) = out[start..].iter().position(|t| *t == answer)
        {
            out.remove(start + i);
        }
    }
}

/// A tool's name in a group's label (`toolTitle`).
pub fn tool_title(name: &str) -> &str {
    use opencode_i18n::t;
    match name {
        "read" => t!("ui.tool.read"),
        "list" => t!("ui.tool.list"),
        "glob" => t!("ui.tool.glob"),
        "grep" => t!("ui.tool.grep"),
        "browser" => t!("ui.tool.browser"),
        "webfetch" => t!("ui.tool.webfetch"),
        "websearch" => t!("ui.tool.websearch"),
        "subagent" | "task" => t!("ui.tool.agent.default"),
        "shell" | "bash" => t!("ui.tool.shell"),
        "execute" => t!("ui.tool.execute"),
        "edit" => t!("ui.messagePart.title.edit"),
        "write" => t!("ui.messagePart.title.write"),
        "patch" | "apply_patch" => t!("ui.tool.patch"),
        "question" => t!("ui.tool.questions"),
        "skill" => t!("ui.tool.skill"),
        _ => name,
    }
}

/// The label of a group with no calls and no work that runs on (`usedLabel`):
/// `ui.messagePart.tools.used` ("Used {count} {title}") over its thoughts, split around its
/// count and title as Desktop splits it, or "Updates" alone for notices and commentary (in
/// `before`).
#[derive(Debug, PartialEq)]
pub struct Label {
    pub count: Option<usize>,
    pub title: String,
    /// The words before the count, between it and the title, and after the title.
    pub before: String,
    pub between: String,
    pub after: String,
    /// The whole label, as its button names it.
    pub text: String,
}

impl Label {
    pub fn text(&self) -> String {
        self.text.clone()
    }

    /// `ui.messagePart.tools.used` for `count` and `title`, cut where its count and title stand.
    fn used(count: usize, title: String) -> Label {
        let text = opencode_i18n::plural!("ui.messagePart.tools.used", count, tools = title);
        let at = text.find(&title).unwrap_or(text.len());
        let before = text[..at].trim();
        let after = text.get(at + title.len()..).unwrap_or("").trim().to_owned();
        let digits = count.to_string();
        match before.find(&digits) {
            Some(n) => Label { count: Some(count), before: before[..n].trim().to_owned(), between: before[n + digits.len()..].trim().to_owned(), after, title, text },
            None => Label { count: None, before: before.to_owned(), between: String::new(), after, title, text },
        }
    }
}

/// "Used 2 Thoughts", or "Updates" (`usedLabel`). Thoughts one after another count as one, as
/// they show (`activity-label.ts:23-25`).
pub fn label(steps: &[Step]) -> Label {
    let is_thought = |s: &Step| matches!(s, Step::Thought { .. });
    let thoughts = steps.iter().enumerate().filter(|(i, s)| is_thought(s) && !(*i > 0 && is_thought(&steps[i - 1]))).count();
    if thoughts == 0 {
        let updates = opencode_i18n::t!("ui.messagePart.context.updates");
        return Label { count: None, title: String::new(), before: updates.into(), between: String::new(), after: String::new(), text: updates.into() };
    }
    Label::used(thoughts, opencode_i18n::plural!("ui.messagePart.context.thought", thoughts))
}

/// How long something took, as Desktop counts it (`ui.message.duration.*`): "3s",
/// "1m 5s", "1h 2m".
pub fn elapsed(ms: i64) -> String {
    use opencode_i18n::{integer, t};
    let total = (ms / 1000).max(0);
    if total < 60 {
        return t!("ui.message.duration.seconds", count = integer(total));
    }
    if total < 3600 {
        return t!("ui.message.duration.minutesSeconds", minutes = integer(total / 60), seconds = integer(total % 60));
    }
    t!("ui.message.duration.hoursMinutes", hours = integer(total / 3600), minutes = integer(total / 60 % 60))
}

fn call<'a>(st: &'a Step<'a>) -> Option<crate::tools::Call<'a>> {
    let t = st.tool_ref()?;
    Some(crate::tools::Call { id: t.id, name: t.name, status: t.status, input: t.input, metadata: t.metadata })
}

/// Plain read sharing a line (`facts.ts:220-225`, `opencode#67341`): not failed, not image, no loaded instructions, not repeated.
fn grouped_read(st: &Step) -> bool {
    let Some(t) = st.tool_ref().filter(|t| t.name == "read") else { return false };
    let image = crate::images::shows(t.files) || crate::tools::path(t.input).is_some_and(|p| {
        let p = p.to_ascii_lowercase();
        [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".avif", ".bmp", ".ico"].iter().any(|e| p.ends_with(e))
    });
    let loaded = t.metadata["loaded"].as_array().is_some_and(|a| a.iter().any(|v| v.is_string()));
    *t.status != ToolStatus::Error && !image && !loaded && codemode::repeat_count_of(t.metadata).is_none()
}


/// An edit, write or patch that didn't fail: it joins the file card of the steps beside it.
fn file_tool(st: &Step) -> bool {
    call(st).is_some_and(|c| crate::tools::is_file_tool(&c))
}

/// A change a script made, which shows with the files edited beside it.
fn script_change(st: &Step) -> bool {
    matches!(st, Step::Change { .. })
}

/// A file edit or a script's change: they share a row, in the order they happened (`fileRuns`).
fn file_like(st: &Step) -> bool {
    file_tool(st) || script_change(st)
}

fn named_skill(st: &Step) -> bool {
    st.tool_ref().is_some_and(|t| t.name == "skill" && *t.status != ToolStatus::Error && codemode::repeat_count_of(t.metadata).is_none())
        && call(st).is_some_and(|c| crate::tools::skill_name(&c).is_some())
}

fn source_call_id<'a>(st: &'a Step<'a>) -> Option<&'a str> {
    st.tool_ref()
        .filter(|t| t.metadata["fromExecute"].as_bool() == Some(true))
        .and_then(|t| t.metadata["sourceCallID"].as_str().filter(|s| !s.is_empty()))
}


