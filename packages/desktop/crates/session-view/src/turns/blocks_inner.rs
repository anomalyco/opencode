//! Non-generic thought, call, file-run, group-step, and layout helpers outlined from
//! [`super`] and [`super::super::view`].

use std::collections::HashSet;
use std::rc::Rc;

use opencode_kit::model::{
    Attachment, Message, Notice, Part, ToolFileSummary, ToolPayload, Transcript,
};
use rune::{El, col};

use super::super::view::{ROW_MIN_H, TRIGGER_INSET, is_work, work_notice_id};
use super::super::{Calls, Step, call, file_like, grouped_read, named_skill, script_change};
use super::{SCRIPT_CHANGE_GAP, file_step_is_card, with_key};
use crate::activity::{events, label as activity};
use crate::disclosure::{Disclosure, Disclosures};
use crate::style::ThoughtPart;
use crate::tools::Call;

pub(in super::super) type ScriptChangeItem<'a> = (
    &'a str,
    &'a str,
    usize,
    &'a ToolFileSummary,
    &'a ToolPayload,
);

#[derive(Clone, Copy)]
pub(in super::super) enum GroupKind {
    Thoughts,
    Work,
    Normal,
}

#[inline(never)]
pub(in super::super) fn classify_group(steps: &[Step]) -> GroupKind {
    if steps.iter().all(|st| matches!(st, Step::Thought { .. })) {
        GroupKind::Thoughts
    } else if steps.iter().all(is_work) {
        GroupKind::Work
    } else {
        GroupKind::Normal
    }
}

pub(in super::super) struct WorkGroupPrep {
    pub(in super::super) work: Vec<events::Event>,
    pub(in super::super) rk: Rc<str>,
    pub(in super::super) hk: Rc<str>,
    pub(in super::super) dk: Rc<str>,
    pub(in super::super) hint: f32,
}

#[inline(never)]
pub(in super::super) fn prepare_work_group(key: &str, steps: &[Step]) -> WorkGroupPrep {
    // When every step satisfies `is_work`, all steps are `Step::Notice`, so `work_events` keeps
    // the exact same events as `run_events`; count titled rows directly instead of scanning twice.
    let work = activity::work_events(steps);
    let hint = events_hint(&work);
    fn rc_str(s: &str) -> Rc<str> {
        Rc::from(s)
    }
    let rk = rc_str(key);
    let hk = with_key(format_args!("{key}/trigger"), rc_str);
    // Work alone folds by its events key, while its timeline row and scroll hold live on `key`.
    let dk = match steps.first() {
        Some(first) => {
            let nid = work_notice_id(first);
            with_key(format_args!("{key}:events:work-{nid}"), rc_str)
        }
        None => Rc::clone(&rk),
    };
    WorkGroupPrep {
        work,
        rk,
        hk,
        dk,
        hint,
    }
}

#[inline(never)]
pub(in super::super) fn with_apps_in(
    row: El,
    steps: &[Step],
    render: &dyn Fn(&[Call<'_>]) -> Option<El>,
) -> El {
    let calls: Vec<Call<'_>> = steps
        .iter()
        .filter_map(call)
        .filter(|c| c.summary().has_mcp_app())
        .collect();
    if calls.is_empty() {
        return row;
    }
    match render(&calls) {
        Some(app) => row.child(app).pb(TRIGGER_INSET),
        None => row,
    }
}

/// Whether disclosure `key` is open (matching [`crate::disclosure::is_open`]) without touching `<S>`.
#[inline]
pub(in super::super) fn is_open_in(expanded: &Disclosures, key: &str, default_open: bool) -> bool {
    expanded.get(key).map_or(default_open, Disclosure::is_open)
}

#[inline(never)]
pub(in super::super) fn full_col(child: El) -> El {
    col().w_full().child(child)
}

#[inline(never)]
fn prefixed_full_col(prefix: &str, id: &str, child: El) -> El {
    with_key(format_args!("{prefix}{id}"), |k| {
        col().key(k).w_full().child(child)
    })
}

#[inline(never)]
pub(super) fn thought_row_wrap(inner: El, pt: f32) -> El {
    col().w_full().pt(pt).child(inner)
}

#[inline(never)]
pub(super) fn calls_row_wrap(inner: El, foot: f32, pt: f32) -> El {
    inner.pt(pt).pb((TRIGGER_INSET - foot).max(0.0))
}

#[inline(never)]
fn events_hint(list: &[events::Event]) -> f32 {
    list.iter().filter(|e| e.title.is_some()).count() as f32 * ROW_MIN_H
}

#[inline(never)]
pub(super) fn collect_events(steps: &[Step]) -> (Vec<events::Event>, f32) {
    let list: Vec<events::Event> = steps.iter().filter_map(activity::step_event).collect();
    let hint = events_hint(&list);
    (list, hint)
}

#[inline(never)]
pub(super) fn calls_has_after(kind: Calls, steps: &[Step], after_changes: &HashSet<&str>) -> bool {
    kind == Calls::One
        && steps
            .first()
            .and_then(Step::tool_ref)
            .is_some_and(|t| after_changes.contains(t.id))
}

#[inline(never)]
pub(super) fn needs_reply_dedupe(knobs: &rune_knobs::Knobs) -> bool {
    crate::media::Config::read(true, knobs).dedupe == crate::media::Dedupe::Reply
}

/// Calls `f` with the resolved [`Call`] slice for `steps`, using a stack slot for single-step runs.
#[inline]
fn with_step_calls<'a, R>(steps: &'a [Step<'a>], f: impl FnOnce(&[Call<'a>]) -> R) -> R {
    if let [st] = steps {
        match call(st) {
            Some(c) => f(&[c]),
            None => f(&[]),
        }
    } else {
        let calls: Vec<Call<'a>> = steps.iter().filter_map(call).collect();
        f(&calls)
    }
}

/// Whether a run of `file_like` steps ends with a bordered card or a flat `Output` row (0 pt
/// trigger bottom overhang).
#[inline(never)]
fn file_run_foot_is_flush_in(
    steps: &[Step],
    has_output: bool,
    contains_output: &dyn Fn(&str) -> bool,
) -> bool {
    let Some(last) = steps.last() else {
        return false;
    };
    if let Step::Change {
        msg, script, index, ..
    } = last
        && has_output
        && with_key(format_args!("{msg}-{script}-file-{index}"), contains_output)
    {
        return true;
    }
    if script_change(last) {
        file_step_is_card(last)
    } else {
        steps
            .iter()
            .rev()
            .take_while(|st| !script_change(st))
            .any(file_step_is_card)
    }
}

#[inline(never)]
pub(in super::super) fn step_foot_in(
    steps: &[Step],
    has_output: bool,
    contains_output: &dyn Fn(&str) -> bool,
    shows_body: &dyn Fn(&str, &Call<'_>) -> bool,
) -> f32 {
    let Some(first) = steps.first() else {
        return TRIGGER_INSET;
    };
    match first {
        st if is_work(st) => TRIGGER_INSET,
        Step::Thought { .. } => TRIGGER_INSET,
        Step::Notice(_) => 0.0,
        Step::Text { body } => crate::timeline::rhythm::prose_bottom_trim_prose(body),
        st if grouped_read(st) || named_skill(st) => TRIGGER_INSET,
        _ if file_like(first) => {
            if file_run_foot_is_flush_in(steps, has_output, contains_output) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        st if st.tool_ref().is_some() => {
            let id = st.tool_ref().map_or("", |t| t.id);
            if call(st).is_some_and(|c| shows_body(id, &c)) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        Step::Change { .. } => {
            if file_run_foot_is_flush_in(steps, has_output, contains_output) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        _ => TRIGGER_INSET,
    }
}

pub(in super::super) struct StepItemHooks<'a> {
    pub(in super::super) work: &'a dyn Fn(&[events::Event], String, String) -> El,
    pub(in super::super) thought: &'a dyn Fn(&str, f32) -> El,
    pub(in super::super) notice: &'a dyn Fn(&Notice) -> El,
    pub(in super::super) text: &'a dyn Fn(&str, &str, f32) -> El,
    pub(in super::super) reads: &'a dyn Fn(&[Call<'_>]) -> El,
    pub(in super::super) files: &'a dyn Fn() -> El,
    pub(in super::super) skills: &'a dyn Fn(&[Call<'_>]) -> El,
    pub(in super::super) tool: &'a dyn Fn(&Call<'_>, bool) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(in super::super) fn step_item_in(
    group: &str,
    row_key: &str,
    steps: &[Step],
    sticky: f32,
    live: bool,
    fade: f32,
    after_ids: &HashSet<String>,
    hooks: &StepItemHooks<'_>,
) -> El {
    let Some(first) = steps.first() else {
        return col();
    };
    match first {
        st if is_work(st) => {
            let nid = work_notice_id(st);
            let mut key = String::with_capacity(
                group.len().saturating_add(":events:work-".len()).saturating_add(nid.len()),
            );
            key.push_str(group);
            key.push_str(":events:work-");
            key.push_str(nid);
            let mut hold = String::with_capacity("work-".len().saturating_add(key.len()));
            hold.push_str("work-");
            hold.push_str(&key);
            let evs: Vec<events::Event> = steps.iter().filter_map(activity::step_event).collect();
            let outer = col().key(hold.as_str()).w_full();
            outer.child((hooks.work)(&evs, key, hold))
        }
        // A 28 pt thought trigger has `TRIGGER_INSET` (6 pt) top overhang above its 16 pt line, so
        // subtracting it aligns the stuck trigger with its resting spot `GROUP_GAP` under the group
        // header with zero jump. Inside an open group, the nested row's key is its own `r-*` key.
        Step::Thought { msg, index, .. } => with_key(format_args!("r-{msg}-{index}"), |rkey| {
            (hooks.thought)(rkey, (sticky - TRIGGER_INSET).max(0.0))
        }),
        // No vertical padding on grouped notices (`timeline-next/row.tsx:1066`, `opencode#67760`).
        Step::Notice(n) => prefixed_full_col("notice-", n.id.as_str(), (hooks.notice)(n)),
        // Commentary is keyed by its place among the group's steps, as it has no id.
        Step::Text { body } => {
            let step_fade = if live { fade } else { 0.0 };
            body.with_str(|b| {
                with_key(format_args!("{group}:{row_key}"), |k| {
                    full_col((hooks.text)(k, b, step_fade))
                })
            })
        }
        st if grouped_read(st) => with_step_calls(steps, |calls| {
            let id = calls.first().map_or("", |c| c.id);
            prefixed_full_col("reads-", id, (hooks.reads)(calls))
        }),
        st if file_like(st) => (hooks.files)(),
        st if named_skill(st) => with_step_calls(steps, |calls| {
            let id = calls.first().map_or("", |c| c.id);
            prefixed_full_col("skills-", id, (hooks.skills)(calls))
        }),
        st if st.tool_ref().is_some() => {
            let Some(t) = st.tool_ref() else {
                return col();
            };
            let c = Call::from_payload(t.id, t.name, t.status, t.payload);
            let after_changes = after_ids.contains(t.id);
            prefixed_full_col("step-", t.id, (hooks.tool)(&c, after_changes))
        }
        Step::Change { .. } => (hooks.files)(),
        _ => col(),
    }
}

/// Whether a thought run is expanded with non-empty text (and thus shows its body and pins its
/// sticky header).
fn thought_is_open_in(expanded: &Disclosures, default_open: bool, steps: &[Step]) -> bool {
    let Some(Step::Thought { msg, index, .. }) = steps.first() else {
        return false;
    };
    if !steps
        .iter()
        .any(|st| matches!(st, Step::Thought { body, .. } if !body.is_blank()))
    {
        return false;
    }
    // Shutting, it still holds its open padding until the fold lands, so nothing under it jumps
    // 400 ms before it moves.
    with_key(format_args!("r-{msg}-{index}"), |key| {
        expanded.get(key).map_or(default_open, |d| {
            d.open() || matches!(d, Disclosure::Shutting { .. })
        })
    })
}

#[inline(never)]
pub(super) fn has_open_thought_in(
    expanded: &Disclosures,
    default_open: bool,
    steps: &[Step],
) -> bool {
    let mut i = 0;
    while i < steps.len() {
        if matches!(steps[i], Step::Thought { .. }) {
            let n = steps[i..]
                .iter()
                .take_while(|st| matches!(st, Step::Thought { .. }))
                .count();
            if thought_is_open_in(expanded, default_open, &steps[i..i + n]) {
                return true;
            }
            i += n;
        } else {
            i += 1;
        }
    }
    false
}

#[inline(never)]
pub(super) fn calls_foot_in(
    kind: Calls,
    steps: &[Step],
    has_output: bool,
    contains_output: &dyn Fn(&str) -> bool,
    mcp_apps_enabled: &dyn Fn() -> bool,
    shows_body: &dyn Fn(&Call<'_>) -> bool,
) -> f32 {
    match kind {
        Calls::Reads => TRIGGER_INSET,
        Calls::Files => {
            if file_run_foot_is_flush_in(steps, has_output, contains_output) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
        Calls::One => {
            let Some(first) = steps.first() else {
                return TRIGGER_INSET;
            };
            let has_images = first
                .tool_ref()
                .is_some_and(|t| crate::images::shows_tool(t.name, t.payload, t.files));
            if has_images
                || first
                    .tool_ref()
                    .is_some_and(|t| t.summary().has_mcp_app() && mcp_apps_enabled())
            {
                return 0.0;
            }
            if call(first).is_some_and(|c| shows_body(&c)) {
                0.0
            } else {
                TRIGGER_INSET
            }
        }
    }
}

fn collect_multi_thought_parts<'a>(
    steps: &'a [Step<'a>],
    live: bool,
    thinking: bool,
) -> (bool, Option<i64>, Vec<ThoughtPart<'a>>) {
    let mut any_unfinished = false;
    let mut sum: Option<i64> = Some(0);
    let mut collected = Vec::with_capacity(steps.len());
    for st in steps {
        match st {
            Step::Thought { body, took_ms, .. } => {
                if took_ms.is_none() {
                    any_unfinished = true;
                }
                sum = sum.zip(*took_ms).map(|(acc, ms)| acc + ms);
                collected.push(ThoughtPart {
                    body,
                    streaming: live && took_ms.is_none(),
                });
            }
            _ => {
                sum = None;
            }
        }
    }
    (thinking || (live && any_unfinished), sum, collected)
}

#[inline(never)]
pub(super) fn thoughts_in_row_in(
    expanded: &Disclosures,
    steps: &[Step],
    live: bool,
    thinking: bool,
    default_open: &dyn Fn() -> bool,
    render: &dyn Fn(&str, &[ThoughtPart<'_>], Option<i64>, bool, bool) -> El,
) -> El {
    let Some(Step::Thought {
        msg,
        index,
        body: first_body,
        took_ms: first_took,
        ..
    }) = steps.first()
    else {
        return col();
    };
    let (single_part, many_parts);
    let (thinking, took, parts): (bool, Option<i64>, &[ThoughtPart]) = if steps.len() == 1 {
        single_part = [ThoughtPart {
            body: first_body,
            streaming: live && first_took.is_none(),
        }];
        (
            thinking || (live && first_took.is_none()),
            *first_took,
            &single_part,
        )
    } else {
        let (t, sum, collected) = collect_multi_thought_parts(steps, live, thinking);
        many_parts = collected;
        (t, sum, &many_parts)
    };
    // What they took together, added up before it's rounded (`thought.tsx:24-31`); sub-second
    // runs (`< 1000 ms`) omit a `"0s"` subtitle.
    let secs = took
        .filter(|&ms| !thinking && ms >= 1000)
        .map(|ms| (ms as f64 / 1000.0).round() as i64);
    crate::disclosure::with_thought_key(msg, *index, |key| {
        let open = is_open_in(expanded, key, default_open());
        render(key, parts, secs, thinking, open).key(key)
    })
}

#[inline(never)]
pub(super) fn find_turn_media_for_tool(t: &Transcript, tool_id: &str) -> Option<Vec<String>> {
    let idx = t.messages.iter().position(|m| match m {
        Message::Assistant(a) => a
            .parts
            .iter()
            .any(|part| matches!(part, Part::Tool(tp) if &*tp.id == tool_id)),
        Message::Note { step, .. } => step
            .parts
            .iter()
            .any(|part| matches!(part, Part::Tool(tp) if &*tp.id == tool_id)),
        _ => false,
    })?;
    let range = crate::media::turn::turn_range(t, idx);
    Some(crate::media::turn::turn_media(&t.messages[range], "", &[]))
}

pub(super) struct CallsHooks<'a> {
    pub(super) files: &'a dyn Fn() -> El,
    pub(super) reads: &'a dyn Fn(&[Call<'_>]) -> El,
    pub(super) gallery: &'a dyn Fn(&str, &str, &[Attachment]) -> Option<El>,
    pub(super) one_body: &'a dyn Fn(&Call<'_>) -> El,
    pub(super) one_app: &'a dyn Fn(&Call<'_>) -> Option<El>,
}

#[inline(never)]
pub(super) fn calls_in(kind: Calls, steps: &[Step], hooks: &CallsHooks<'_>) -> El {
    if kind == Calls::Files {
        return (hooks.files)();
    }
    with_step_calls(steps, |calls| {
        let Some(first) = calls.first() else {
            return col();
        };
        match kind {
            Calls::Reads => prefixed_full_col("reads-", first.id, (hooks.reads)(calls)),
            Calls::Files => col(),
            Calls::One => {
                let files = steps[0].tool_ref().map_or(std::borrow::Cow::Borrowed(&[][..]), |t| {
                    crate::images::shown_tool_files(t.name, t.payload, t.files)
                });
                let skip_files =
                    crate::tools::media::own_media(first.name, first.status, first.payload);
                let gal = if files.is_empty() || skip_files {
                    None
                } else {
                    with_key(format_args!("step-images-{}", first.id), |k| {
                        (hooks.gallery)(first.id, k, &files)
                    })
                };
                let body = (hooks.one_body)(first);
                let app = first
                    .summary()
                    .has_mcp_app()
                    .then(|| (hooks.one_app)(first))
                    .flatten();
                with_key(format_args!("step-{}", first.id), |k| {
                    col()
                        .key(k)
                        .w_full()
                        .child(body)
                        .children(gal.map(|g| g.pt(SCRIPT_CHANGE_GAP)))
                        .children(app)
                })
            }
        }
    })
}

fn with_prefixed_file_key<R>(prefix: &str, st: &Step, f: impl FnOnce(&str) -> R) -> R {
    match st {
        Step::Change {
            msg, script, index, ..
        } => with_key(format_args!("{prefix}{msg}-{script}-file-{index}"), f),
        st => {
            let id = st.tool_ref().map_or("", |t| t.id);
            with_key(format_args!("{prefix}{id}"), f)
        }
    }
}

#[inline(never)]
pub(in super::super) fn fill_script_changes<'a>(
    run: &[Step<'a>],
    out: &mut Vec<ScriptChangeItem<'a>>,
) {
    out.extend(run.iter().filter_map(|st| match st {
        Step::Change {
            msg,
            script,
            index,
            file,
            payload,
        } => Some((*msg, *script, *index, *file, *payload)),
        _ => None,
    }));
}

#[inline(never)]
pub(super) fn file_runs_in(
    steps: &[Step],
    render_changes: &dyn Fn(&[ScriptChangeItem<'_>]) -> El,
    render_calls: &dyn Fn(&[Call<'_>]) -> El,
) -> El {
    let Some(first) = steps.first() else {
        return col();
    };
    let mut out = with_prefixed_file_key("files-", first, |k| col().key(k))
        .w_full()
        .gap(crate::tools::script::CARD_GAP);
    let mut changes_buf: Vec<ScriptChangeItem<'_>> = Vec::new();
    let mut calls_buf: Vec<Call<'_>> = Vec::new();
    let mut i = 0;
    while i < steps.len() {
        let changes = script_change(&steps[i]);
        let n = steps[i..]
            .iter()
            .take_while(|st| script_change(st) == changes)
            .count();
        let run = &steps[i..i + n];
        let child = if changes {
            let el = if let [
                Step::Change {
                    msg,
                    script,
                    index,
                    file,
                    payload,
                },
            ] = run
            {
                render_changes(&[(*msg, *script, *index, *file, *payload)])
            } else {
                changes_buf.clear();
                fill_script_changes(run, &mut changes_buf);
                render_changes(&changes_buf)
            };
            with_prefixed_file_key("run-", &run[0], |k| el.key(k))
        } else {
            let el = if let [single] = run {
                match call(single) {
                    Some(c) => render_calls(&[c]),
                    None => render_calls(&[]),
                }
            } else {
                calls_buf.clear();
                calls_buf.extend(run.iter().filter_map(call));
                render_calls(&calls_buf)
            };
            with_prefixed_file_key("run-", &run[0], |k| col().key(k).w_full().child(el))
        };
        out = out.child(child);
        i += n;
    }
    out
}
