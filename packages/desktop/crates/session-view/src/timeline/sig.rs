//! Per-row structural signature and turn-tail memo hash helpers for [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;

use opencode_kit::model::{Message, ModelRef, NoticeKind, ProseText, ToolStatus, Transcript};

use super::super::group_hash::{self, BaseStamp, SubagentRowStamp};
use super::super::{Projection, RowContent, RowSpec, TurnRowKind};
use super::{
    TAG_CALLS, TAG_EVENTS, TAG_GROUP, TAG_NOTICE, TAG_QUESTION, TAG_SUBAGENT, TAG_THOUGHT,
    TAG_TURN_DIVIDER, TAG_TURN_FOOTER, TAG_TURN_TEXT, TAG_USER, TimelineRowCtx, inner,
};
use crate::TimelineHost;
use crate::disclosure::{Disclosure, Disclosures};
use crate::line_reveal::Hold;
use crate::turns::Step;

struct SpecSigHost<'a> {
    is_turn_text_settling: &'a dyn Fn(&str) -> bool,
    line_hold: &'a dyn Fn() -> &'a Hold,
    expanded: &'a dyn Fn() -> &'a Disclosures,
    session_dir: &'a dyn Fn() -> Option<&'a str>,
    user_blocked: &'a dyn Fn(&str) -> bool,
    user_status_version: &'a dyn Fn(&str) -> u64,
    prompt_footer: &'a dyn Fn(&str) -> u64,
    user_mentions_hash: &'a dyn Fn(&str, &ProseText) -> u64,
    subagent_stamp: &'a dyn Fn(&Step<'_>) -> (SubagentRowStamp, bool),
    group_header_stamp: &'a dyn Fn(&str, bool) -> (u64, u64),
    files_col_bucket: &'a dyn Fn() -> Option<u32>,
    working_sealed_footer: &'a dyn Fn(&str) -> bool,
    now_minute_ms: &'a dyn Fn() -> i64,
    model_name: &'a dyn Fn(&ModelRef) -> String,
    model_speed_switch: &'a dyn Fn(&ModelRef, &ModelRef) -> Option<Option<String>>,
}

/// Returns `true` when a subagent step is still running or awaiting user attention.
pub(in super::super) fn is_subagent_running<S: TimelineHost>(
    s: &S,
    session: &str,
    tiles: bool,
    step: &Step<'_>,
    sub: &SubagentRowStamp,
) -> bool {
    if let Some(tool) = step.tool_ref() {
        if matches!(tool.status, ToolStatus::Pending | ToolStatus::Running) {
            return true;
        }
        if tiles {
            return sub
                .3
                .is_some_and(|(tag, _, waiting)| (tag & 0x0f) == 1 || waiting);
        }
        let event = crate::activity::label::step_event(step);
        let resolved = event
            .as_ref()
            .and_then(|e| s.resolve_subagent(session, e.subagent_target()));
        return s
            .subagent_run(session, tool.id, resolved, tool.status)
            .state
            == crate::subagent_card::State::Running;
    }
    false
}

/// Content fingerprint of recorded `@` mentions and resolved session references on user prompt
/// `id` (`0` when the prompt has neither recorded mentions nor `"ses_"` tokens).
pub(in super::super) fn user_mentions_hash<S: TimelineHost>(
    s: &S,
    id: &str,
    text: &ProseText,
) -> u64 {
    let mentions = opencode_kit::mention::user_mentions(id);
    let has_ses = text.may_have_session_id();
    if mentions.is_empty() && !has_ses {
        return 0;
    }
    let mut h = DefaultHasher::new();
    mentions.len().hash(&mut h);
    for m in mentions.iter() {
        (m.range.start, m.range.end, m.kind).hash(&mut h);
    }
    if has_ses {
        s.can_open_session().hash(&mut h);
        text.with_str(|body| {
            let resolve = |sid: &str| {
                let info = s.session_ref(sid);
                let title = info
                    .as_ref()
                    .map(|i| i.title.as_str())
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_owned)
                    .or_else(|| s.session_title(sid));
                (info, title)
            };
            let mut has_md_ses = false;
            for (r, sid) in opencode_kit::mention::session_tokens(body) {
                let (_, title) = resolve(sid);
                (0u8, r.start, r.end, sid, title).hash(&mut h);
            }
            for (r, sid) in opencode_kit::mention::find_session_ids(body) {
                has_md_ses = true;
                let (info, title) = resolve(sid);
                (
                    1u8,
                    r.start,
                    r.end,
                    sid,
                    title,
                    info.as_ref()
                        .map(|i| (i.parent.as_deref(), i.busy, i.updated)),
                )
                    .hash(&mut h);
            }
            for (r, sid) in opencode_kit::mention::plain_session_ids(body) {
                let (_, title) = resolve(sid);
                (2u8, r.start, r.end, sid, title).hash(&mut h);
            }
            if has_md_ses && crate::user_markdown::active_on_prose(text) {
                s.now_minute_ms().hash(&mut h);
            }
        });
    }
    h.finish().max(1)
}

#[inline]
fn msg_id(id: &str, i: usize) -> Result<&str, usize> {
    if id.is_empty() { Err(i) } else { Ok(id) }
}

#[inline]
fn msg_key(t: &Transcript, i: usize) -> Option<Result<&str, usize>> {
    Some(msg_id(t.messages.get(i)?.id(), i))
}

#[inline]
fn opt_msg_key(t: &Transcript, i: Option<u32>) -> Option<Option<Result<&str, usize>>> {
    match i {
        Some(idx) => Some(Some(msg_key(t, idx as usize)?)),
        None => Some(None),
    }
}

fn hash_notice_spec(
    t: &Transcript,
    host: &SpecSigHost<'_>,
    spec: (u32, Option<u32>, Option<u32>, crate::compaction::Run, f32),
    h: &mut DefaultHasher,
) -> Option<()> {
    let (message, alongside, from, run, pt) = spec;
    let Some(Message::Notice(n)) = t.messages.get(message as usize) else {
        return None;
    };
    if (host.expanded)().get_prefixed("ev-", &n.id).is_some() {
        return None;
    }
    let msg_k = msg_id(&n.id, message as usize);
    let along_k = opt_msg_key(t, alongside)?;
    let from_k = opt_msg_key(t, from)?;
    match &n.kind {
        NoticeKind::Finished(_)
        | NoticeKind::Job {
            script: Some(_), ..
        } => return None,
        NoticeKind::Agent { .. } | NoticeKind::Model { .. } => {
            let notice_at = |j: u32| match t.messages.get(j as usize) {
                Some(Message::Notice(x)) => Some(x),
                _ => None,
            };
            let pair = [Some(n), alongside.and_then(notice_at)];
            let agent = pair.iter().flatten().find_map(|x| match &x.kind {
                NoticeKind::Agent { agent, .. } => Some(agent.as_str()),
                _ => None,
            });
            let model = pair.iter().flatten().find_map(|x| match &x.kind {
                NoticeKind::Model { model, previous } => {
                    Some((model.as_ref(), previous.as_deref()))
                }
                _ => None,
            });
            let model_key = model.map(|(m, own_prev)| {
                let prev = from
                    .and_then(notice_at)
                    .and_then(|f| match &f.kind {
                        NoticeKind::Model { previous, .. } => previous.as_deref(),
                        _ => None,
                    })
                    .or(own_prev);
                let speed = if agent.is_none()
                    && !prev.is_some_and(|x| x.provider == m.provider && x.id == m.id)
                {
                    prev.and_then(|pr| (host.model_speed_switch)(m, pr))
                } else {
                    None
                };
                ((host.model_name)(m), speed)
            });
            (TAG_NOTICE, msg_k, along_k, from_k, run, pt.to_bits(), model_key).hash(h);
        }
        NoticeKind::Idle(_)
        | NoticeKind::Moved { .. }
        | NoticeKind::Instructions { .. }
        | NoticeKind::Restart
        | NoticeKind::Job { script: None, .. }
        | NoticeKind::Text(_) => {
            (TAG_NOTICE, msg_k, along_k, from_k, run, pt.to_bits()).hash(h);
        }
    }
    Some(())
}

#[inline]
fn disc_open(expanded: &Disclosures, key: &str, default: bool) -> bool {
    expanded.get(key).map_or(default, Disclosure::is_open)
}

#[inline]
fn disc_shutting(expanded: &Disclosures, key: &str) -> bool {
    expanded.has_timed() && matches!(expanded.get(key), Some(Disclosure::Shutting { .. }))
}

/// Formats `"-{n}"` into `buf` (at most 21 ASCII bytes for 64-bit `usize::MAX`).
#[inline]
fn fmt_dash_usize(mut n: usize, buf: &mut [u8; 24]) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    i -= 1;
    buf[i] = b'-';
    std::str::from_utf8(&buf[i..]).unwrap_or("")
}

#[inline]
fn step_has_diag(st: &Step<'_>) -> bool {
    st.tool_ref().is_some_and(|tp| !tp.summary().diagnostics().is_empty())
}

fn script_output_split(
    steps: &[Step<'_>], script: Option<&Step<'_>>, expanded: &Disclosures,
) -> (bool, Option<usize>) {
    let Some(Step::Tool { id, name: "execute", status, payload, .. }) = script else { return (false, None) };
    let call = crate::tools::Call::from_payload(id, "execute", status, payload);
    let after = crate::tools::has_script_output(&call).then(|| {
        steps.iter().take_while(|st| matches!(st, Step::Change { script: sc, .. } if *sc == *id))
            .count().checked_sub(1)
    }).flatten();
    let open = after.is_some()
        && expanded.get_parts("tool:", id, "/output")
            .is_some_and(|d| d.open() || matches!(d, Disclosure::Shutting { .. }));
    (open, after)
}

/// Whether any rendered file accordion, attached script output, or diagnostic in a `Calls::Files`
/// row is effectively open or visible, matching `tools/files.rs`'s `default_open` + override rules.
pub(in super::super) fn files_steps_wrap(
    steps: &[Step<'_>], script: Option<&Step<'_>>, expanded: &Disclosures,
    default_open: bool, session_dir: Option<&str>,
) -> bool {
    if steps.iter().any(step_has_diag) { return true; }
    let touched = !expanded.none_touched();
    if !default_open && !touched { return false; }
    let split_after = if touched {
        let (out_open, after) = script_output_split(steps, script, expanded);
        if out_open { return true; }
        after
    } else { None };
    let (mut key_buf, mut seen, mut i) = (String::new(), Vec::new(), 0);
    while i < steps.len() {
        let is_change = matches!(steps[i], Step::Change { .. });
        let n = steps[i..].iter().take_while(|st| matches!(st, Step::Change { .. }) == is_change).count();
        if is_change {
            if !touched { return true; }
            seen.clear();
            for (off, st) in steps[i..i + n].iter().enumerate() {
                if let Step::Change { msg, script: sc, index, file, .. } = st {
                    let path: &str = &file.file;
                    let patchless_del = !file.is_card()
                        && file.status == Some(opencode_kit::model::FileChangeStatus::Deleted);
                    if patchless_del || !seen.contains(&path) {
                        if !patchless_del { seen.push(path); }
                        let shown = crate::tools::relative(path, session_dir);
                        let key = crate::tools::write_script_file_disclosure_key(&mut key_buf, msg, sc, *index, shown);
                        if disc_open(expanded, key, default_open) { return true; }
                    }
                }
                if split_after == Some(i + off) { seen.clear(); }
            }
        } else if let Some(first_id) = steps[i..i + n].iter().find_map(|st| st.tool_ref().map(|t| t.id)) {
            for st in &steps[i..i + n] {
                let Some(tp) = st.tool_ref() else { continue };
                let sum = tp.summary();
                let mut check = |path: &str| {
                    if !touched { return default_open; }
                    let shown = crate::tools::relative(path, session_dir);
                    let key = crate::tools::write_file_disclosure_key(&mut key_buf, first_id, shown);
                    disc_open(expanded, key, default_open)
                };
                if sum.files_len().is_some_and(|len| len > 0) {
                    if sum.files().iter().any(|f| f.patch_card && check(&f.file)) { return true; }
                } else if sum.input.input_draws_card && let Some(path) = sum.input.path()
                    && ((tp.name == "write" && sum.input.write_lines().is_some())
                        || matches!(tp.name, "edit" | "multiedit"))
                    && check(path)
                { return true; }
            }
        }
        i += n;
    }
    false
}

fn files_wrap_sensitive(
    t: &Transcript, start: usize, script_loc: Option<crate::turns::Loc>,
    group: &[crate::turns::Loc], ctx: &TimelineRowCtx, host: &SpecSigHost<'_>,
) -> Option<bool> {
    let default_open = ctx.detail.expanded(crate::detail::Category::Edit);
    let expanded = (host.expanded)();
    let eff = script_loc.filter(|_| ctx.script_diffs && !ctx.flatten_cm);
    let hi = eff.map_or(0, |sl| sl.entry).max(group.last()?.entry);
    let slice = t.messages.get(start..(start + hi as usize + 1).min(t.messages.len()))?;
    if !default_open && expanded.none_touched() {
        return group.iter().try_fold(false, |acc, l| Some(acc || step_has_diag(&l.step(slice, ctx.script_diffs)?)));
    }
    let script = match eff { Some(sl) => Some(sl.step(slice, ctx.script_diffs)?), None => None };
    let steps = group_hash::steps_from_locs(group, slice, ctx.script_diffs)?;
    let session_dir = (!expanded.none_touched()).then(|| (host.session_dir)()).flatten();
    Some(files_steps_wrap(&steps, script.as_ref(), expanded, default_open, session_dir))
}

#[allow(clippy::too_many_lines)]
#[inline(never)]
fn spec_sig_inner(
    t: &Transcript,
    r: &RowSpec,
    proj: &Projection,
    ctx: &TimelineRowCtx,
    host: &SpecSigHost<'_>,
) -> Option<u64> {
    let mut h = DefaultHasher::new();
    // Other rows still validate the full host fingerprint. Its changes are local
    // misses, not a wholesale eviction of unrelated settled groups, subagents, or dividers.
    let skips_dynamic = matches!(
        &r.content,
        RowContent::Turn { detail, .. }
            if matches!(detail.kind, TurnRowKind::Group { .. } | TurnRowKind::Subagent { .. })
    ) || matches!(
        &r.content,
        RowContent::TurnDivider(_) | RowContent::Notice { .. }
    );
    if !skips_dynamic {
        ctx.dynamic_hash.hash(&mut h);
    }
    match &r.content {
        RowContent::TurnText {
            message,
            part,
            live: false,
            pt,
        } => {
            if (host.is_turn_text_settling)(&r.key) {
                return None;
            }
            let Message::Assistant(a) = t.messages.get(*message)? else {
                return None;
            };
            let part_gen: NonZeroU64 = a.part_gen(*part)?;
            let hold = (host.line_hold)();
            if !hold.is_empty() && hold.paced(&t.session, &a.id, *part).is_some() {
                return None;
            }
            (
                TAG_TURN_TEXT,
                msg_id(&a.id, *message),
                *part,
                pt.to_bits(),
                part_gen,
                ctx.last_text_part == Some((*message, *part)),
                (host.expanded)().stamp(&r.key),
            )
                .hash(&mut h);
        }
        RowContent::User {
            message,
            above,
            below,
            top,
        } => {
            if ctx.assistive {
                return None;
            }
            let Message::User { id, text, .. } = t.messages.get(*message)? else {
                return None;
            };
            if (host.user_blocked)(id)
                || !opencode_kit::model::user_comments(id).is_empty()
                || (ctx.fold_user
                    && text.may_have_session_id()
                    && !crate::user_markdown::active_on_prose(text))
            {
                return None;
            }
            let expanded = (host.expanded)();
            let p_state = expanded
                .get_prefixed(crate::fold::KEY_PREFIX, id)
                .map(|d| std::mem::discriminant(&d));
            let quotes = expanded.stamp_parts("quote-open:", id, ":");
            let may_fold = ctx.fold_user
                && (text.may_have_session_id()
                    || text.len() > 80
                    || crate::user_markdown::scan_prose(text).has_newline());
            (
                TAG_USER,
                msg_id(id, *message),
                *above,
                *below,
                top.to_bits(),
                (host.user_status_version)(id),
                (host.prompt_footer)(id),
                p_state,
                quotes,
                (p_state.is_some() || quotes != 0 || may_fold).then_some(ctx.springing),
                (host.user_mentions_hash)(id, text),
            )
                .hash(&mut h);
        }
        RowContent::Turn {
            start,
            end,
            pt,
            detail: row,
        } => {
            let turn_live = proj.turn_bounds(*start, *end, row.live).1;
            if turn_live && (row.live || row.shimmers) {
                return None;
            }
            let start_key = msg_key(t, *start)?;
            match &row.kind {
                TurnRowKind::Group {
                    after_changes,
                    group,
                    ..
                } if !group.is_empty() => {
                    let disc = r.disclosure();
                    if ctx.tiles() && disc.contains(":events:") {
                        return None;
                    }
                    let expanded = (host.expanded)();
                    if expanded.is_settling_tail(&disc) {
                        return None;
                    }
                    let open = disc_open(
                        expanded,
                        &disc,
                        disc.starts_with("r-")
                            && ctx.detail.expanded(crate::detail::Category::Thinking),
                    );
                    let shutting = !open && disc_shutting(expanded, &disc);
                    let hdr_stamp = (host.group_header_stamp)(&disc, open || shutting);
                    (
                        TAG_GROUP,
                        start_key,
                        pt.to_bits(),
                        *after_changes,
                        group.digest,
                        &disc,
                        [open, shutting],
                        (open || shutting).then_some(ctx.springing),
                        hdr_stamp,
                        expanded.opening_tail_skip(&disc),
                        expanded.opening_tail_until(&disc).map(f64::to_bits),
                    )
                        .hash(&mut h);
                }
                TurnRowKind::Thought { thinking, group } if !group.is_empty() => {
                    let default_open = ctx.detail.expanded(crate::detail::Category::Thinking);
                    let expanded = (host.expanded)();
                    let (open, shutting) = if expanded.none_touched() {
                        (default_open, false)
                    } else {
                        let first = group[0];
                        let hi = (*start + first.entry as usize + 1).min(t.messages.len());
                        let Some(Step::Thought { msg, index, .. }) =
                            first.step(t.messages.get(*start..hi)?, ctx.script_diffs)
                        else {
                            return None;
                        };
                        let mut idx_buf = [0u8; 24];
                        let idx_s = fmt_dash_usize(index, &mut idx_buf);
                        match expanded.get_parts("r-", msg, idx_s) {
                            None => (default_open, false),
                            Some(Disclosure::Shutting { .. }) => (false, true),
                            Some(d) => (d.is_open(), false),
                        }
                    };
                    (
                        TAG_THOUGHT,
                        start_key,
                        pt.to_bits(),
                        *thinking,
                        group.as_ref(),
                        [open, shutting],
                        (open || shutting).then_some(ctx.springing),
                    )
                        .hash(&mut h);
                }
                TurnRowKind::Calls {
                    kind,
                    after_changes,
                    script_loc,
                    group,
                } if !group.is_empty() => {
                    let files_geom = (*kind == crate::turns::Calls::Files).then(|| {
                        let w = files_wrap_sensitive(t, *start, *script_loc, group.as_ref(), ctx, host).unwrap_or(true);
                        (w.then(|| (host.files_col_bucket)()).flatten(), rune::text::font_epoch())
                    });
                    (
                        TAG_CALLS,
                        start_key,
                        pt.to_bits(),
                        *kind,
                        *after_changes,
                        *script_loc,
                        group.as_ref(),
                        files_geom,
                        ctx.springing,
                    )
                        .hash(&mut h);
                }
                TurnRowKind::Question { loc } => {
                    let hi = (*start + loc.entry as usize + 1).min(t.messages.len());
                    let Some(Step::Tool { id, .. }) =
                        loc.step(t.messages.get(*start..hi)?, ctx.script_diffs)
                    else {
                        return None;
                    };
                    let expanded = (host.expanded)();
                    let open_shutting = expanded.open_and_shutting_prefixed("question-", id, true);
                    (
                        TAG_QUESTION,
                        start_key,
                        pt.to_bits(),
                        *loc,
                        open_shutting,
                        (open_shutting.0 || open_shutting.1).then_some(ctx.springing),
                        expanded.stamp_parts("tool:", id, ""),
                    )
                        .hash(&mut h);
                }
                TurnRowKind::Events { group } if !ctx.tiles() && !group.is_empty() => {
                    let expanded = (host.expanded)();
                    let open = expanded.contains(&r.key);
                    let shutting = !open && disc_shutting(expanded, &r.key);
                    (
                        TAG_EVENTS,
                        start_key,
                        pt.to_bits(),
                        group.as_ref(),
                        [open, shutting],
                        (open || shutting).then_some(ctx.springing),
                    )
                        .hash(&mut h);
                }
                TurnRowKind::Subagent { loc } if !turn_live => {
                    let hi = (*start + loc.entry as usize + 1).min(t.messages.len());
                    let step = loc.step(t.messages.get(*start..hi)?, ctx.script_diffs)?;
                    let (sub_stamp, running) = (host.subagent_stamp)(&step);
                    if running {
                        return None;
                    }
                    (
                        TAG_SUBAGENT,
                        start_key,
                        pt.to_bits(),
                        *loc,
                        row.block,
                        sub_stamp,
                    )
                        .hash(&mut h);
                }
                _ => return None,
            }
        }
        RowContent::TurnFooter {
            reply,
            anchor,
            interrupted,
            sources,
            extra,
        } => {
            if ctx.assistive {
                return None;
            }
            let keep_copy = reply.is_some() && ctx.latest_copy == reply.map(|i| i as usize);
            if reply.is_some_and(|i| {
                (host.line_hold)().is_draining(&t.session, t.messages[i as usize].id())
            }) {
                return None;
            }
            if (host.working_sealed_footer)(&r.key) {
                return None;
            }
            let reply_key = opt_msg_key(t, *reply)?;
            let anchor_key = msg_key(t, *anchor as usize)?;
            (
                TAG_TURN_FOOTER,
                reply_key,
                anchor_key,
                *interrupted,
                *sources,
                keep_copy,
                extra.to_bits(),
            )
                .hash(&mut h);
            if let Some(ri) = reply.map(|i| i as usize) {
                (host.now_minute_ms)().hash(&mut h);
                let (started, model) = inner::footer_reply_model(t, ri, ctx.narrow);
                started.hash(&mut h);
                if !ctx.narrow {
                    if let Some(m) = model {
                        (true, (host.model_name)(m), &m.variant).hash(&mut h);
                    } else {
                        false.hash(&mut h);
                    }
                }
            }
        }
        RowContent::TurnDivider(run) => {
            (TAG_TURN_DIVIDER, *run).hash(&mut h);
        }
        RowContent::Notice {
            message,
            alongside,
            from,
            run,
            pt,
        } => {
            hash_notice_spec(t, host, (*message, *alongside, *from, *run, *pt), &mut h)?;
        }
        _ => return None,
    }
    Some(h.finish())
}

/// Computes the fast per-row structural signature for settled-row cache validation.
/// Returns `None` for row kinds that bypass the settled cache (live rows, running subagents,
/// diffs, etc.).
pub(in super::super) fn spec_sig<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    r: &RowSpec,
    proj: &Projection,
    ctx: &TimelineRowCtx,
) -> Option<u64> {
    spec_sig_inner(
        t,
        r,
        proj,
        ctx,
        &SpecSigHost {
            is_turn_text_settling: &|key| {
                super::super::row_height::is_turn_text_settling(s, &t.session, key)
            },
            line_hold: &|| s.line_hold(),
            expanded: &|| s.expanded(),
            session_dir: &|| s.session_directory(&t.session),
            user_blocked: &|id| s.user_glow_at(id).is_some() || s.user_menu_open_on(id),
            user_status_version: &|id| s.user_status_version(id),
            prompt_footer: &|id| super::super::parts::footer_stamp(s, t, id),
            user_mentions_hash: &|id, text| user_mentions_hash(s, id, text),
            subagent_stamp: &|step| {
                let sub = group_hash::subagent_row_stamp(s, &t.session, step);
                let running = is_subagent_running(s, &t.session, ctx.tiles(), step, &sub);
                (sub, running)
            },
            group_header_stamp: &|disc, mounted| {
                s.ends()
                    .recall
                    .marks(&t.session)
                    .group_header_stamp(disc, mounted)
            },
            files_col_bucket: &|| super::super::row_height::files_col_bucket(s),
            working_sealed_footer: &|key| {
                s.working_state().sealed_footer(&t.session, key).is_some()
            },
            now_minute_ms: &|| s.now_minute_ms(),
            model_name: &|m| s.model_name(m),
            model_speed_switch: &|m, pr| s.model_speed_switch(m, pr),
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn turn_tail_ver_hash<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    ctx: &TimelineRowCtx,
    base: BaseStamp<'_>,
    row_key: &str,
    reply: Option<usize>,
    anchor: usize,
    tail_detail: &super::super::TurnTailDetail,
) -> u64 {
    let run = &tail_detail.run;
    let session = t.session.as_str();
    let copy_id = t.messages[reply.unwrap_or(anchor)].id();
    let is_active = s.active_session_id() == Some(session);
    let (mut tk_buf, mut tk_owned) = ([0u8; 160], String::new());
    let tk = super::super::row_build::stack_turn_key(&mut tk_buf, &mut tk_owned, session, run);
    let lane = super::super::tail::lane_state(s, t, tk, reply, anchor, tail_detail);
    let interrupted = lane.state == crate::run_state::TurnTailState::Interrupted;
    let shown = lane.copy;
    let footer_vis = lane.mask.is_some_and(|m| m[1] || m[2]);
    let w = s.working_state();
    let fade_ver = lane.mask.map(|[drawn, _, _]| {
        let f = &w.fades;
        let landing = row_key
            .strip_prefix("tail-")
            .is_some_and(|turn| f.launched(turn));
        let status = super::super::tail::live_tracks(s, session, f, lane.working || drawn, landing);
        let footer =
            super::super::tail::live_tracks(s, session, f, lane.state.status().is_some(), landing);
        (
            landing,
            status,
            footer,
            f.working.id(),
            f.interrupted.id(),
            f.footer.id(),
        )
    });
    let hint = super::super::tail::extra_stamp(s, session, row_key);
    let sources = (ctx.sources_enabled && !interrupted)
        .then(|| reply.and_then(|i| super::super::parts::sources_of(s, t, i)))
        .flatten();
    let favicons =
        (sources.is_some() && ctx.sources_icons).then(|| s.media_store().markdown.version());
    let meta = reply
        .filter(|_| shown || interrupted || footer_vis)
        .map(|i| super::super::parts::reply_meta_stamp(s, t, i));
    let copied = crate::copied::is_copied_prefixed(s, "copy-", copy_id);
    let footer_ver = s.message_footer_version();
    let turn_media_ver = (shown && !interrupted && s.transcript_media()).then(|| {
        crate::media::turn::turn_media_stamp(
            s,
            t,
            reply.unwrap_or(anchor),
            ctx.media_cfg,
            ctx.detail,
        )
    });
    super::inner::hash_turn_tail_ver(
        t,
        super::inner::TurnTailHashInputs {
            ctx,
            base,
            run,
            copy_id,
            tail_detail,
            reply,
            anchor,
            is_active,
            copied,
            lane,
            fade_ver,
            sources,
            favicons,
            meta,
            hint,
            footer_ver,
            turn_media_ver,
            working: w,
            knobs: s.knobs(),
        },
    )
}
