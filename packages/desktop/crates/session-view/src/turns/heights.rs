//! Lazy backward row-height estimation for a tool group's pinned-end staged open
//! ([`crate::disclosure::press_group_lazy`], [`crate::disclosure::tail_skip_by`]).
//!
//! Every branch computes a conservative lower bound on the row's vertical stride so `tail_skip_by`
//! never over-estimates and leaves the kept tail shorter than the viewport (which would stop the
//! sticky header mid-screen and jump upward when earlier rows prepend on `SettleTail`).

use super::plan::GroupPlan;
use super::view::{ROW_MIN_H, is_work, run_events, work_key};
use super::{Step, call, file_like, grouped_read, named_skill, script_change};
use crate::TimelineHost;

/// Toggles tool group `group_key` in `session` as a press on its header trigger does, walking
/// trailing row heights lazily from the cached [`crate::timeline::Projection`] only when opening
/// at the pinned end.
pub fn press_group<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx, session: &str, group_key: &str) {
    crate::disclosure::press_group_lazy(s, tx, Some(session), group_key, 0.0, |s, vh| {
        if s.active_session_id() != Some(session) {
            return None;
        }
        let detail = s.timeline_detail();
        let script_diffs = s.full_codemode(session);
        let flatten_cm = s.flatten_code_mode();
        let flat = script_diffs && !flatten_cm;
        s.with_transcript(session, |t| {
            let proj = crate::timeline::rows(s, t);
            let row = (0..proj.len()).rev().filter_map(|i| proj.get(i)).find(|r| r.key == group_key)?;
            let crate::timeline::RowContent::Turn { start, end, detail: turn_row, .. } = &row.content else {
                return None;
            };
            let (end, turn_live) = proj.turn_bounds(*start, *end, turn_row.live);
            let live = turn_live && turn_row.live;
            let visible = &t.messages[..t.visible_len(s.session_revert(session))];
            if let crate::timeline::TurnRowKind::Group { after_changes, group, fold: None } = &turn_row.kind
                && let Some(last) = group.last()
                && let Some(slice) = visible.get(*start..*start + last.entry as usize + 1)
                && let Some(prepared) = crate::timeline::group_hash::plan::resolve(s, t, group_key, *start, group, live, flat && *after_changes, true)
            {
                let plan = prepared.plan;
                let rows = plan.runs.len();
                // Only resolve rows the backward walk actually measures.
                return crate::disclosure::tail_skip_by(vh, rows, |idx| {
                    let (i, n) = plan.runs[idx];
                    if let Some(steps) = &prepared.fresh {
                        return row_height(s, session, group_key, &steps[i..i + n], live, &plan);
                    }
                    let locs = &group[i..i + n];
                    if let [loc] = locs {
                        return loc.step(slice, script_diffs).map_or(ROW_MIN_H, |step| {
                            row_height(s, session, group_key, &[step], live, &plan)
                        });
                    }
                    crate::timeline::group_hash::steps_from_locs(locs, slice, script_diffs).map_or(ROW_MIN_H, |steps| {
                        row_height(s, session, group_key, &steps, live, &plan)
                    })
                })
                .map(|skip| (skip, rows));
            }
            let slice = visible.get(*start..end.min(visible.len()))?;
            let entries = crate::timeline::entries_in(visible, slice, &detail);
            let phase = super::Phase::of(&entries, turn_live, end == visible.len() && s.is_session_stopped(session));
            let blocks = super::fold_turn((session, *start), &entries, phase, &detail, script_diffs, flatten_cm);
            let placement = super::script_output_for_blocks(&blocks, flat);
            let idx = Some(turn_row.block as usize)
                .filter(|&bi| matches!(blocks.get(bi), Some(super::Block::Group { key, .. }) if key == group_key))
                .or_else(|| blocks.iter().position(|b| matches!(b, super::Block::Group { key, .. } if key == group_key)))?;
            let Some(super::Block::Group { steps, at, .. }) = blocks.get(idx) else {
                return None;
            };
            let at = std::rc::Rc::new(crate::timeline::GroupLocs::new(at.clone()));
            let plan = GroupPlan::new(s, session, steps, at, live, &placement.after_changes, &[]);
            let rows = plan.runs.len();
            crate::disclosure::tail_skip_by(vh, rows, |idx| {
                let (i, n) = plan.runs[idx];
                row_height(s, session, group_key, &steps[i..i + n], live, &plan)
            })
            .map(|skip| (skip, rows))
        })
        .flatten()
    });
}

/// Frames sit outside the collapsing list. Their height belongs to the outer row only.
pub(crate) fn app_height<S: TimelineHost>(s: &S, session: &str, steps: &[Step]) -> f32 {
    steps.iter().filter_map(call).filter(|c| c.summary().has_mcp_app())
        .map(|c| s.mcp_apps_height(session, &c)).sum()
}

/// Conservative lower bound on what one planned row of an open group draws.
fn row_height<S: TimelineHost>(
    s: &S,
    session: &str,
    group: &str,
    steps: &[Step],
    live: bool,
    plan: &GroupPlan,
) -> f32 {
    let Some(first) = steps.first() else { return ROW_MIN_H };
    match first {
        st if is_work(st) => {
            let key = format!("{group}:events:{}", work_key(st));
            if s.expanded().contains(&key) {
                let items = run_events(steps).iter().filter(|e| e.title.is_some()).count();
                (1 + items) as f32 * ROW_MIN_H
            } else {
                ROW_MIN_H
            }
        }
        Step::Thought { msg, index, .. } => thought_run_height(s, msg, *index, steps),
        // `grouped_notice` is a 16 pt line with 0 overhang + 16 pt `GROUP_GAP` = 32 pt (`ROW_MIN_H`).
        Step::Notice(_) => ROW_MIN_H,
        Step::Text { body } => prose_height(&body.prefix(PROSE_MAX_BYTES), PROSE_MAX_BYTES, 110.0, 16.0).max(ROW_MIN_H),
        st if grouped_read(st) || named_skill(st) => ROW_MIN_H,
        _ if file_like(first) || matches!(first, Step::Change { .. }) => {
            file_run_height(s, session, steps, &plan.output)
        }
        st if st.tool_ref().is_some() => {
            let Some(t) = st.tool_ref() else { return ROW_MIN_H };
            let c = crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload);
            let after_changes = plan.after.contains(t.id);
            let is_shell_msg = c.summary().shell_message;
            let cx = crate::tools::Ctx { session, live: live || is_shell_msg, sticky: 0.0 };
            if crate::tools::shows_body_with(s, cx, &c, after_changes) {
                ROW_MIN_H + tool_body_height(s, cx, &c, after_changes)
            } else {
                ROW_MIN_H
            }
        }
        _ => ROW_MIN_H,
    }
}

fn file_run_height<S: TimelineHost>(
    s: &S,
    session: &str,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, crate::tools::script::ScriptOutputMeta>,
) -> f32 {
    let mut i = 0;
    let mut sub_runs = 0usize;
    let mut total = 0.0f32;
    while i < steps.len() {
        if sub_runs > 0 {
            total += crate::tools::script::CARD_GAP;
        }
        sub_runs += 1;
        let is_change = script_change(&steps[i]);
        let n = steps[i..].iter().take_while(|st| script_change(st) == is_change).count();
        let run = &steps[i..i + n];
        total += if is_change {
            let list: Vec<_> = run
                .iter()
                .filter_map(|st| match st {
                    Step::Change { msg, script, index, file, payload } => Some((*msg, *script, *index, *file, *payload)),
                    _ => None,
                })
                .collect();
            crate::tools::script::estimate_changes_height(s, session, &list, output_after)
        } else {
            let calls: Vec<crate::tools::Call> = run.iter().filter_map(call).collect();
            crate::tools::script::estimate_file_calls_height(s, session, &calls)
        };
        i += n;
    }
    total.max(ROW_MIN_H)
}

/// Conservative lower bound on what a tool row draws under its trigger when `shows_body_with` holds.
fn tool_body_height<S: TimelineHost>(
    s: &S,
    cx: crate::tools::Ctx,
    c: &crate::tools::Call,
    after_changes: bool,
) -> f32 {
    const CALL_H: f32 = 20.0;
    if *c.status == opencode_kit::model::ToolStatus::Error
        && (c.is_script_error() || c.name != "execute")
        && !c.is_stopped()
    {
        let raw = c.summary().error().unwrap_or("");
        let cleaned = raw.trim_start().strip_prefix("Error:").unwrap_or(raw).trim_start();
        let slice = &cleaned[..cleaned.floor_char_boundary(cleaned.len().min(2048))];
        let lines = slice.trim_end().lines().take(6).count().max(1);
        return 8.0 + lines as f32 * 20.0;
    }
    match c.name {
        "shell" | "bash" => {
            let out_len = crate::tools::current_output_len(s, c);
            let open = crate::tools::Display::of(s, cx, c, true).open();
            if out_len > crate::tools::LOG_INLINE {
                // `Excerpt::Ends` card: 80 pt total while shut (`32 + 48`), ~144 pt when expanded.
                return if open { 108.0 } else { 48.0 };
            }
            if !open {
                // Collapsed composer `shell_message` with a 24 pt error card below it.
                return 24.0;
            }
            let cmd_h = if c.summary().command().is_some_and(|cmd| !cmd.is_empty()) { 40.0 } else { 0.0 };
            let out_h = if out_len == 0 {
                0.0
            } else {
                let out = crate::tools::current_output(s, c);
                let slice = &out[..out.floor_char_boundary(out.len().min(4096))];
                20.0 + slice.lines().take(11).count().max(1) as f32 * 20.0
            };
            (cmd_h + out_h).min(crate::tools::CONSOLE_MAX_H)
        }
        "execute" if s.full_codemode(cx.session) && !s.flatten_code_mode() => {
            let flat_c = crate::tools::as_flat_execute(c);
            let valid_calls = flat_c
                .summary()
                .execute()
                .filter(|e| e.has_any_tool_str)
                .map_or(0, |e| e.script.valid);
            let (_, limit) = crate::tools::shown_calls(s, flat_c.id);
            let has_err = crate::tools::execute_has_error(&flat_c);
            let call_rows = valid_calls.min(limit) + usize::from(has_err);
            let out_h = if has_err || after_changes || !crate::tools::has_script_output(&flat_c) {
                0.0
            } else if !crate::tools::is_execute_output_open(s, flat_c.id) {
                20.0
            } else {
                let raw_len = crate::tools::output_len(&flat_c);
                if raw_len > crate::tools::LOG_INLINE {
                    120.0
                } else {
                    let prefix = crate::tools::flat_output_prefix(&flat_c, 4096);
                    crate::tools::script::estimate_flat_output_row(s, flat_c.id, &prefix, raw_len)
                }
            };
            call_rows as f32 * CALL_H + out_h
        }
        "execute" if c.script_failed() => CALL_H,
        "edit" | "multiedit" | "write" | "patch" | "apply_patch" => {
            (crate::tools::script::estimate_file_calls_height(s, cx.session, &[*c]) - ROW_MIN_H).max(0.0)
        }
        "websearch" => {
            if crate::tools::output_len(c) > 8192 {
                let slice = crate::tools::output_prefix(c, 2048);
                return (slice.lines().take(6).count().max(1) as f32 * 20.0).min(116.0);
            }
            let out = crate::tools::output(c);
            let mut seen: Vec<&str> = Vec::new();
            for r in crate::tools::plain::urls(&out) {
                let u = &out[r];
                if !seen.contains(&u) {
                    seen.push(u);
                    if seen.len() == 10 {
                        break;
                    }
                }
            }
            seen.len().max(1) as f32 * 20.0
        }
        name if crate::turns::codemode::split_tool_namespace(name).is_some() => {
            let args = c.summary().input.custom().map_or(1, |ci| ci.arg_count.clamp(1, 8));
            16.0 + args as f32 * 16.0
        }
        _ => 0.0,
    }
}

const PROSE_MAX_BYTES: usize = 2048;
const PROSE_MAX_H: f32 = 320.0;

fn thought_run_height<S: TimelineHost>(s: &S, msg: &str, index: usize, steps: &[Step]) -> f32 {
    let key = format!("r-{msg}-{index}");
    let default = s.timeline_detail().expanded(crate::detail::Category::Thinking);
    if !crate::disclosure::is_open(s, &key, default) {
        return ROW_MIN_H;
    }
    let mut rem = PROSE_MAX_BYTES;
    let mut non_empty = 0usize;
    let mut body_h = 0.0f32;
    for st in steps.iter().take(16) {
        let Step::Thought { body, .. } = st else { continue };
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
    if non_empty == 0 { ROW_MIN_H } else { ROW_MIN_H + body_h.min(PROSE_MAX_H) }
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
    trimmed.starts_with(['|', '#']) || ["- ", "* ", "+ ", "> "].iter().any(|p| trimmed.starts_with(p))
        || (trimmed.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && trimmed.bytes().find(|b| !b.is_ascii_digit()).is_some_and(|b| b == b'.' || b == b')'))
}

/// Conservative lower bound on rendered Markdown prose height over a bounded `max_bytes` prefix,
/// joining CommonMark soft-wrapped lines and stripping raw `](url)` destinations.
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
        if (line.starts_with('[') && line.contains("]:")) || (line.starts_with("<!--") && line.ends_with("-->")) {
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
