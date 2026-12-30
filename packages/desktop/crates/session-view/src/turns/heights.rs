//! Lazy backward row-height estimation for a tool group's pinned-end staged open
//! ([`crate::disclosure::press_group_lazy`], [`crate::disclosure::tail_skip_by`]).
//!
//! Every branch computes a conservative lower bound on the row's vertical stride so `tail_skip_by`
//! never over-estimates and leaves the kept tail shorter than the viewport (which would stop the
//! sticky header mid-screen and jump upward when earlier rows prepend on `SettleTail`).

use std::collections::HashSet;
use std::rc::Rc;

use opencode_kit::model::{Message, ToolStatus, Transcript};

use super::blocks::{ScriptChangeItem, fill_script_changes, is_open_in, with_key};
use super::plan::GroupPlan;
use super::view::{ROW_MIN_H, is_work, work_notice_id};
use super::{Step, call, file_like, grouped_read, named_skill, script_change};
use crate::TimelineHost;
use crate::disclosure::Disclosures;
use crate::timeline::group_hash::plan::Prepared;
use crate::timeline::{GroupLocs, Projection, RowContent, TurnRowKind};
use crate::tools::{Call, Ctx};

const CALL_H: f32 = 20.0;
const PROSE_MAX_BYTES: usize = 2048;
const PROSE_MAX_H: f32 = 320.0;

mod ops {
    use std::borrow::Cow;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;

    use opencode_kit::model::Transcript;

    use super::{
        Call, Ctx, Disclosures, GroupLocs, GroupPlan, Prepared, Projection, ScriptChangeItem, Step,
        TimelineHost,
    };
    use crate::detail::Detail;
    use crate::tools::script::ScriptOutputMeta;

    pub(super) trait HeightsOps: 'static {
        fn active_session_id(&self) -> Option<&str>;
        fn timeline_detail(&self) -> Detail;
        fn full_codemode(&self, session: &str) -> bool;
        fn flatten_code_mode(&self) -> bool;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
        fn timeline_rows(&self, t: &Transcript) -> Rc<Projection>;
        fn session_revert(&self, session: &str) -> Option<&str>;
        fn resolve_plan<'t>(
            &self,
            t: &'t Transcript,
            key: &str,
            start: usize,
            group: &Rc<GroupLocs>,
            flags: (bool, bool),
        ) -> Option<Prepared<'t>>;
        fn is_session_stopped(&self, session: &str) -> bool;
        fn build_plan(
            &self,
            session: &str,
            steps: &[Step<'_>],
            at: Rc<GroupLocs>,
            live: bool,
            after: &HashSet<&str>,
        ) -> GroupPlan;
        fn mcp_apps_group_height(&self, session: &str, calls: &[Call<'_>]) -> f32;
        fn expanded(&self) -> &Disclosures;
        fn estimate_changes_height(
            &self,
            session: &str,
            list: &[ScriptChangeItem<'_>],
            output_after: &HashMap<String, ScriptOutputMeta>,
        ) -> f32;
        fn estimate_file_calls_height(&self, session: &str, calls: &[Call<'_>]) -> f32;
        fn shows_body_with(&self, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> bool;
        fn current_output_len(&self, c: &Call<'_>) -> usize;
        fn current_output<'a>(&'a self, c: &Call<'a>) -> Cow<'a, str>;
        fn display_open(&self, cx: Ctx<'_>, c: &Call<'_>) -> bool;
        fn shown_calls_limit(&self, id: &str) -> usize;
        fn is_execute_output_open(&self, id: &str) -> bool;
        fn estimate_flat_output_row(&self, id: &str, prefix: &str, raw_len: usize) -> f32;
    }

    const _: Option<&dyn HeightsOps> = None;

    impl<S: TimelineHost> HeightsOps for S {
        fn active_session_id(&self) -> Option<&str> { <S as TimelineHost>::active_session_id(self) }
        fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
        fn full_codemode(&self, session: &str) -> bool { <S as TimelineHost>::full_codemode(self, session) }
        fn flatten_code_mode(&self) -> bool { <S as TimelineHost>::flatten_code_mode(self) }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) { let _ = <S as TimelineHost>::with_transcript(self, session, f); }
        fn timeline_rows(&self, t: &Transcript) -> Rc<Projection> { crate::timeline::rows(self, t) }
        fn session_revert(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_revert(self, session) }
        fn resolve_plan<'t>(&self, t: &'t Transcript, key: &str, start: usize, group: &Rc<GroupLocs>, (live, after): (bool, bool)) -> Option<Prepared<'t>> {
            crate::timeline::group_hash::plan::resolve(self, t, key, start, group, live, after, true)
        }
        fn is_session_stopped(&self, session: &str) -> bool { <S as TimelineHost>::is_session_stopped(self, session) }
        fn build_plan(&self, session: &str, steps: &[Step<'_>], at: Rc<GroupLocs>, live: bool, after: &HashSet<&str>) -> GroupPlan {
            GroupPlan::new(self, session, steps, at, live, after, &[])
        }
        fn mcp_apps_group_height(&self, session: &str, calls: &[Call<'_>]) -> f32 { <S as TimelineHost>::mcp_apps_group_height(self, session, calls) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn estimate_changes_height(&self, session: &str, list: &[ScriptChangeItem<'_>], output_after: &HashMap<String, ScriptOutputMeta>) -> f32 {
            crate::tools::script::estimate_changes_height(self, session, list, output_after)
        }
        fn estimate_file_calls_height(&self, session: &str, calls: &[Call<'_>]) -> f32 {
            crate::tools::script::estimate_file_calls_height(self, session, calls)
        }
        fn shows_body_with(&self, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> bool { crate::tools::shows_body_with(self, cx, c, after_changes) }
        fn current_output_len(&self, c: &Call<'_>) -> usize { crate::tools::current_output_len(self, c) }
        fn current_output<'a>(&'a self, c: &Call<'a>) -> Cow<'a, str> { crate::tools::current_output(self, c) }
        fn display_open(&self, cx: Ctx<'_>, c: &Call<'_>) -> bool { crate::tools::Display::of(self, cx, c, true).open() }
        fn shown_calls_limit(&self, id: &str) -> usize { crate::tools::shown_calls(self, id).1 }
        fn is_execute_output_open(&self, id: &str) -> bool { crate::tools::is_execute_output_open(self, id) }
        fn estimate_flat_output_row(&self, id: &str, prefix: &str, raw_len: usize) -> f32 {
            crate::tools::script::estimate_flat_output_row(self, id, prefix, raw_len)
        }
    }
}

#[inline]
fn with_transcript<R>(
    s: &dyn ops::HeightsOps,
    session: &str,
    f: impl FnOnce(&Transcript) -> R,
) -> Option<R> {
    let mut out = None;
    let mut f = Some(f);
    s.visit_transcript(session, &mut |t| {
        if let Some(f) = f.take() {
            out = Some(f(t));
        }
    });
    out
}

struct PressGroupParams<'a> {
    session: &'a str,
    group_key: &'a str,
    vh: f32,
    detail: &'a crate::detail::Detail,
    script_diffs: bool,
    flatten_cm: bool,
}

struct PressGroupHooks<'t> {
    resolve_plan: &'t dyn Fn(usize, &Rc<GroupLocs>, bool, bool) -> Option<Prepared<'t>>,
    is_stopped: &'t dyn Fn() -> bool,
    build_plan: &'t dyn Fn(&[Step<'_>], Rc<GroupLocs>, bool, &HashSet<&str>) -> GroupPlan,
    measure: &'t dyn Fn(&[Step<'_>], bool, &GroupPlan) -> f32,
}

#[inline(never)]
fn press_group_tail_in<'t>(
    proj: &Projection,
    visible: &'t [Message],
    params: &PressGroupParams<'_>,
    hooks: &PressGroupHooks<'t>,
) -> Option<(usize, usize)> {
    let flat = params.script_diffs && !params.flatten_cm;
    let row = proj.rfind_key(params.group_key)?;
    let RowContent::Turn {
        start,
        end,
        detail: turn_row,
        ..
    } = &row.content
    else {
        return None;
    };
    let (end, turn_live) = proj.turn_bounds(*start, *end, turn_row.live);
    let live = turn_live && turn_row.live;
    if let TurnRowKind::Group {
        after_changes,
        group,
        fold: None,
    } = &turn_row.kind
        && let Some(last) = group.last()
        && let Some(slice) = visible.get(*start..*start + last.entry as usize + 1)
        && let Some(prepared) = (hooks.resolve_plan)(*start, group, live, flat && *after_changes)
    {
        let plan = prepared.plan;
        let rows = plan.runs.len();
        // Only resolve rows the backward walk actually measures.
        return crate::disclosure::tail_skip_by(params.vh, rows, |idx| {
            let (i, n) = plan.runs[idx];
            if let Some(steps) = &prepared.fresh {
                return (hooks.measure)(&steps[i..i + n], live, &plan);
            }
            let locs = &group[i..i + n];
            if let [loc] = locs {
                return loc
                    .step(slice, params.script_diffs)
                    .map_or(ROW_MIN_H, |step| (hooks.measure)(&[step], live, &plan));
            }
            crate::timeline::group_hash::steps_from_locs(locs, slice, params.script_diffs)
                .map_or(ROW_MIN_H, |steps| (hooks.measure)(&steps, live, &plan))
        })
        .map(|skip| (skip, rows));
    }
    let slice = visible.get(*start..end.min(visible.len()))?;
    let entries = crate::timeline::entries_in(visible, slice, params.detail);
    let phase = super::Phase::of(
        &entries,
        turn_live,
        end == visible.len() && (hooks.is_stopped)(),
    );
    let blocks = super::fold_turn(
        (params.session, *start),
        &entries,
        phase,
        params.detail,
        params.script_diffs,
        params.flatten_cm,
    );
    let placement = super::script_output_for_blocks(&blocks, flat);
    let idx = Some(turn_row.block as usize)
        .filter(|&bi| {
            matches!(blocks.get(bi), Some(super::Block::Group { key, .. }) if key == params.group_key)
        })
        .or_else(|| {
            blocks.iter().position(
                |b| matches!(b, super::Block::Group { key, .. } if key == params.group_key),
            )
        })?;
    let Some(super::Block::Group { steps, at, .. }) = blocks.get(idx) else {
        return None;
    };
    let at = Rc::new(GroupLocs::new(at.clone()));
    let plan = (hooks.build_plan)(steps, at, live, &placement.after_changes);
    let rows = plan.runs.len();
    crate::disclosure::tail_skip_by(params.vh, rows, |idx| {
        let (i, n) = plan.runs[idx];
        (hooks.measure)(&steps[i..i + n], live, &plan)
    })
    .map(|skip| (skip, rows))
}

#[inline(never)]
fn measure_press_group_ops(
    s: &dyn ops::HeightsOps,
    session: &str,
    group_key: &str,
    vh: f32,
) -> Option<(usize, usize)> {
    if s.active_session_id() != Some(session) {
        return None;
    }
    let detail = s.timeline_detail();
    let script_diffs = s.full_codemode(session);
    let flatten_cm = s.flatten_code_mode();
    let params = PressGroupParams {
        session,
        group_key,
        vh,
        detail: &detail,
        script_diffs,
        flatten_cm,
    };
    with_transcript(s, session, |t| {
        let proj = s.timeline_rows(t);
        let visible = &t.messages[..t.visible_len(s.session_revert(session))];
        press_group_tail_in(
            &proj,
            visible,
            &params,
            &PressGroupHooks {
                resolve_plan: &|start, group, live, after| {
                    s.resolve_plan(t, group_key, start, group, (live, after))
                },
                is_stopped: &|| s.is_session_stopped(session),
                build_plan: &|steps, at, live, after| s.build_plan(session, steps, at, live, after),
                measure: &|steps, live, plan| row_height(s, session, group_key, steps, live, plan),
            },
        )
    })
    .flatten()
}

/// Toggles tool group `group_key` in `session` as a press on its header trigger does, walking
/// trailing row heights lazily from the cached [`crate::timeline::Projection`] only when opening
/// at the pinned end.
#[inline]
pub fn press_group<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx, session: &str, group_key: &str) {
    crate::disclosure::press_group_lazy(s, tx, Some(session), group_key, 0.0, |s, vh| {
        measure_press_group_ops(s, session, group_key, vh)
    });
}

#[inline(never)]
fn app_height_in(s: &dyn ops::HeightsOps, session: &str, steps: &[Step]) -> f32 {
    let calls: Vec<Call<'_>> = steps
        .iter()
        .filter_map(call)
        .filter(|c| c.summary().has_mcp_app())
        .collect();
    if calls.is_empty() {
        return 0.0;
    }
    s.mcp_apps_group_height(session, &calls)
}

/// Frames sit outside the collapsing list. Their height belongs to the outer row only.
#[inline]
pub(crate) fn app_height<S: TimelineHost>(s: &S, session: &str, steps: &[Step]) -> f32 {
    app_height_in(s, session, steps)
}

struct RowHeightHooks<'a> {
    thinking_default: &'a dyn Fn() -> bool,
    est_changes: &'a dyn Fn(&[ScriptChangeItem<'_>]) -> f32,
    est_calls: &'a dyn Fn(&[Call<'_>]) -> f32,
    tool_row: &'a dyn Fn(&Call<'_>, bool, bool) -> f32,
}

#[inline(never)]
fn row_height_in(
    expanded: &Disclosures,
    group: &str,
    steps: &[Step],
    live: bool,
    plan: &GroupPlan,
    hooks: &RowHeightHooks<'_>,
) -> f32 {
    let Some(first) = steps.first() else {
        return ROW_MIN_H;
    };
    match first {
        st if is_work(st) => {
            let nid = work_notice_id(st);
            if with_key(format_args!("{group}:events:work-{nid}"), |k| {
                expanded.contains(k)
            }) {
                let items = steps
                    .iter()
                    .filter_map(crate::activity::label::step_event)
                    .filter(|e| e.title.is_some())
                    .count();
                (1 + items) as f32 * ROW_MIN_H
            } else {
                ROW_MIN_H
            }
        }
        Step::Thought { msg, index, .. } => {
            thought_run_height_in(expanded, (hooks.thinking_default)(), msg, *index, steps)
        }
        // `grouped_notice` is a 16 pt line with 0 overhang + 16 pt `GROUP_GAP` = 32 pt (`ROW_MIN_H`).
        Step::Notice(_) => ROW_MIN_H,
        Step::Text { body } => {
            prose_height(&body.prefix(PROSE_MAX_BYTES), PROSE_MAX_BYTES, 110.0, 16.0).max(ROW_MIN_H)
        }
        st if grouped_read(st) || named_skill(st) => ROW_MIN_H,
        _ if file_like(first) || matches!(first, Step::Change { .. }) => {
            file_run_height_in(steps, hooks.est_changes, hooks.est_calls)
        }
        st if st.tool_ref().is_some() => {
            let Some(t) = st.tool_ref() else {
                return ROW_MIN_H;
            };
            let c = Call::from_payload(t.id, t.name, t.status, t.payload);
            let after_changes = plan.after.contains(t.id);
            let is_shell_msg = c.summary().shell_message;
            (hooks.tool_row)(&c, live || is_shell_msg, after_changes)
        }
        _ => ROW_MIN_H,
    }
}

/// Conservative lower bound on what one planned row of an open group draws.
#[inline(never)]
fn row_height(
    s: &dyn ops::HeightsOps,
    session: &str,
    group: &str,
    steps: &[Step<'_>],
    live: bool,
    plan: &GroupPlan,
) -> f32 {
    row_height_in(
        s.expanded(),
        group,
        steps,
        live,
        plan,
        &RowHeightHooks {
            thinking_default: &|| {
                s.timeline_detail()
                    .expanded(crate::detail::Category::Thinking)
            },
            est_changes: &|list| s.estimate_changes_height(session, list, &plan.output),
            est_calls: &|calls| s.estimate_file_calls_height(session, calls),
            tool_row: &|c, row_live, after_changes| {
                let cx = Ctx {
                    session,
                    live: row_live,
                    sticky: 0.0,
                };
                if s.shows_body_with(cx, c, after_changes) {
                    ROW_MIN_H + tool_body_height(s, cx, c, after_changes)
                } else {
                    ROW_MIN_H
                }
            },
        },
    )
}

#[inline(never)]
fn file_run_height_in(
    steps: &[Step],
    est_changes: &dyn Fn(&[ScriptChangeItem<'_>]) -> f32,
    est_calls: &dyn Fn(&[Call<'_>]) -> f32,
) -> f32 {
    let mut changes: Vec<ScriptChangeItem<'_>> = Vec::new();
    let mut calls: Vec<Call<'_>> = Vec::new();
    let mut i = 0;
    let mut sub_runs = 0usize;
    let mut total = 0.0f32;
    while i < steps.len() {
        if sub_runs > 0 {
            total += crate::tools::script::CARD_GAP;
        }
        sub_runs += 1;
        let is_change = script_change(&steps[i]);
        let n = steps[i..]
            .iter()
            .take_while(|st| script_change(st) == is_change)
            .count();
        let run = &steps[i..i + n];
        total += if is_change {
            if let [
                Step::Change {
                    msg,
                    script,
                    index,
                    file,
                    payload,
                },
            ] = run
            {
                est_changes(&[(*msg, *script, *index, *file, *payload)])
            } else {
                changes.clear();
                fill_script_changes(run, &mut changes);
                est_changes(&changes)
            }
        } else if let [single] = run {
            match call(single) {
                Some(c) => est_calls(&[c]),
                None => est_calls(&[]),
            }
        } else {
            calls.clear();
            calls.extend(run.iter().filter_map(call));
            est_calls(&calls)
        };
        i += n;
    }
    total.max(ROW_MIN_H)
}

#[inline(never)]
fn error_body_height(c: &Call) -> Option<f32> {
    (*c.status == ToolStatus::Error
        && (c.is_script_error() || c.name != "execute")
        && !c.is_stopped())
    .then(|| {
        let raw = c.summary().error().unwrap_or("");
        let cleaned = raw
            .trim_start()
            .strip_prefix("Error:")
            .unwrap_or(raw)
            .trim_start();
        let slice = &cleaned[..cleaned.floor_char_boundary(cleaned.len().min(2048))];
        let lines = slice.trim_end().lines().take(6).count().max(1);
        8.0 + lines as f32 * 20.0
    })
}

#[inline(never)]
fn shell_open_body_height(c: &Call, out: &str) -> f32 {
    let cmd_h = if c.summary().command().is_some_and(|cmd| !cmd.is_empty()) {
        40.0
    } else {
        0.0
    };
    let out_h = if out.is_empty() {
        0.0
    } else {
        let slice = &out[..out.floor_char_boundary(out.len().min(4096))];
        20.0 + slice.lines().take(11).count().max(1) as f32 * 20.0
    };
    (cmd_h + out_h).min(crate::tools::CONSOLE_MAX_H)
}

#[inline(never)]
fn flat_execute_body_height(
    c: &Call,
    after_changes: bool,
    shown_limit: &dyn Fn(&str) -> usize,
    output_open: &dyn Fn(&str) -> bool,
    est_flat_output: &dyn Fn(&str, &str, usize) -> f32,
) -> f32 {
    let flat_c = crate::tools::as_flat_execute(c);
    let valid_calls = flat_c
        .summary()
        .execute()
        .filter(|e| e.has_any_tool_str)
        .map_or(0, |e| e.script.valid);
    let limit = shown_limit(flat_c.id);
    let has_err = crate::tools::execute_has_error(&flat_c);
    let call_rows = valid_calls.min(limit) + usize::from(has_err);
    let out_h = if has_err || after_changes || !crate::tools::has_script_output(&flat_c) {
        0.0
    } else if !output_open(flat_c.id) {
        20.0
    } else {
        let raw_len = crate::tools::output_len(&flat_c);
        if raw_len > crate::tools::LOG_INLINE {
            120.0
        } else {
            let prefix = crate::tools::flat_output_prefix(&flat_c, 4096);
            est_flat_output(flat_c.id, &prefix, raw_len)
        }
    };
    call_rows as f32 * CALL_H + out_h
}

#[inline(never)]
fn websearch_body_height(c: &Call) -> f32 {
    if crate::tools::output_len(c) > 8192 {
        let slice = crate::tools::output_prefix(c, 2048);
        return (slice.lines().take(6).count().max(1) as f32 * 20.0).min(116.0);
    }
    let out = crate::tools::output(c);
    let mut seen = [""; 10];
    let mut len = 0usize;
    for r in crate::tools::plain::urls(&out) {
        let u = &out[r];
        if !seen[..len].contains(&u) {
            seen[len] = u;
            len += 1;
            if len == seen.len() {
                break;
            }
        }
    }
    len.max(1) as f32 * 20.0
}

#[inline(never)]
fn custom_tool_body_height(c: &Call) -> f32 {
    let args = c
        .summary()
        .input
        .custom()
        .map_or(1, |ci| ci.arg_count.clamp(1, 8));
    16.0 + args as f32 * 16.0
}

/// Conservative lower bound on what a tool row draws under its trigger when `shows_body_with` holds.
#[inline(never)]
fn tool_body_height(s: &dyn ops::HeightsOps, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> f32 {
    if let Some(h) = error_body_height(c) {
        return h;
    }
    match c.name {
        "shell" | "bash" => {
            let out_len = s.current_output_len(c);
            let open = s.display_open(cx, c);
            if out_len > crate::tools::LOG_INLINE {
                // `Excerpt::Ends` card: 80 pt total while shut (`32 + 48`), ~144 pt when expanded.
                if open { 108.0 } else { 48.0 }
            } else if !open {
                // Collapsed composer `shell_message` with a 24 pt error card below it.
                24.0
            } else if out_len == 0 {
                shell_open_body_height(c, "")
            } else {
                let out = s.current_output(c);
                shell_open_body_height(c, &out)
            }
        }
        "execute" if s.full_codemode(cx.session) && !s.flatten_code_mode() => {
            flat_execute_body_height(
                c,
                after_changes,
                &|id| s.shown_calls_limit(id),
                &|id| s.is_execute_output_open(id),
                &|id, prefix, raw_len| s.estimate_flat_output_row(id, prefix, raw_len),
            )
        }
        "execute" if c.script_failed() => CALL_H,
        "edit" | "multiedit" | "write" | "patch" | "apply_patch" => {
            (s.estimate_file_calls_height(cx.session, &[*c]) - ROW_MIN_H).max(0.0)
        }
        "websearch" => websearch_body_height(c),
        name if crate::turns::codemode::split_tool_namespace(name).is_some() => {
            custom_tool_body_height(c)
        }
        _ => 0.0,
    }
}

#[inline(never)]
fn thought_run_height_in(
    expanded: &Disclosures,
    default: bool,
    msg: &str,
    index: usize,
    steps: &[Step],
) -> f32 {
    if !with_key(format_args!("r-{msg}-{index}"), |key| {
        is_open_in(expanded, key, default)
    }) {
        return ROW_MIN_H;
    }
    let mut rem = PROSE_MAX_BYTES;
    let mut non_empty = 0usize;
    let mut body_h = 0.0f32;
    for st in steps.iter().take(16) {
        let Step::Thought { body, .. } = st else {
            continue;
        };
        if body.is_blank() {
            continue;
        }
        if non_empty > 0 {
            body_h += 8.0;
        }
        non_empty += 1;
        if rem == 0 || body_h >= PROSE_MAX_H {
            break;
        }
        let prefix = body.prefix(rem.saturating_add(64));
        let trimmed = prefix.trim_start();
        let take = trimmed.floor_char_boundary(trimmed.len().min(rem));
        rem -= take;
        body_h += prose_height(&trimmed[..take], take, 110.0, 16.0);
    }
    if non_empty == 0 {
        ROW_MIN_H
    } else {
        ROW_MIN_H + body_h.min(PROSE_MAX_H)
    }
}

fn visible_markdown_chars(line: &str) -> usize {
    let bytes = line.as_bytes();
    let (mut i, mut chars) = (0usize, 0usize);
    while i < bytes.len() {
        if bytes[i] == b']' && bytes.get(i + 1) == Some(&b'(') {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'\\' => i += 1,
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            continue;
        }
        if !matches!(bytes[i], b'*' | b'_' | b'`' | b'#') && (bytes[i] & 0xC0) != 0x80 {
            chars += 1;
        }
        i += 1;
    }
    chars
}

fn is_hard_markdown_line(trimmed: &str) -> bool {
    trimmed.starts_with(['|', '#'])
        || ["- ", "* ", "+ ", "> "]
            .iter()
            .any(|p| trimmed.starts_with(p))
        || (trimmed.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && trimmed
                .bytes()
                .find(|b| !b.is_ascii_digit())
                .is_some_and(|b| b == b'.' || b == b')'))
}

/// Conservative lower bound on rendered Markdown prose height over a bounded `max_bytes` prefix,
/// joining CommonMark soft-wrapped lines and stripping raw `](url)` destinations.
#[inline(never)]
fn prose_height(body: &str, max_bytes: usize, chars_per_line: f32, line_h: f32) -> f32 {
    let trimmed = body.trim_start();
    let slice = trimmed[..trimmed.floor_char_boundary(trimmed.len().min(max_bytes))].trim_end();
    if slice.is_empty() {
        return 0.0;
    }
    let (mut h, mut paras, mut para_chars, mut in_fence) = (0.0f32, 0usize, 0usize, false);
    let flush = |para_chars: &mut usize, paras: &mut usize, h: &mut f32| {
        if *para_chars > 0 {
            if *paras > 0 {
                *h += 8.0;
            }
            *paras += 1;
            *h += (*para_chars as f32 / chars_per_line).ceil() * line_h;
            *para_chars = 0;
        }
    };
    for raw_line in slice.lines() {
        let line = raw_line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            flush(&mut para_chars, &mut paras, &mut h);
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            h += line_h;
            continue;
        }
        if line.is_empty() {
            flush(&mut para_chars, &mut paras, &mut h);
            continue;
        }
        if (line.starts_with('[') && line.contains("]:"))
            || (line.starts_with("<!--") && line.ends_with("-->"))
        {
            continue;
        }
        if is_hard_markdown_line(line) {
            flush(&mut para_chars, &mut paras, &mut h);
            let c = visible_markdown_chars(line);
            if c > 0 {
                if paras > 0 && line.starts_with('#') {
                    h += 8.0;
                }
                paras += 1;
                h += (c as f32 / chars_per_line).ceil() * line_h;
            }
        } else {
            let c = visible_markdown_chars(line);
            if c > 0 {
                if para_chars > 0 {
                    para_chars += 1;
                }
                para_chars += c;
            }
            if raw_line.ends_with("  ") || raw_line.ends_with('\\') {
                flush(&mut para_chars, &mut paras, &mut h);
            }
        }
        if h >= PROSE_MAX_H {
            return PROSE_MAX_H;
        }
    }
    flush(&mut para_chars, &mut paras, &mut h);
    h.min(PROSE_MAX_H)
}
