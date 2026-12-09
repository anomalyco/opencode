//! Per-row memoized element builders for [`RowSpec::build`].
//!
//! Every `RowContent::Turn` variant (`Group`, `Events`, `Subagent`, `Question`, `Thought`, `Calls`)
//! reconstructs its own `Step`s directly from `loc` / `group: Rc<Vec<Loc>>` over its narrow message
//! span, eliminating whole-turn `turns::fold_with_flags` on row build, and keys its `rune::memo` on
//! its own slice rather than the growing turn's `*end`.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{self, Message, Part, Transcript};
use rune::{El, col, text};

use super::group_hash::{
    self, RowMemoContext, calls_busy, extra_after_for, has_mermaid_fence, steps_from_locs,
    steps_have_mermaid_fence, steps_may_have_math,
};
use super::row_height::{
    FLAG_FENCE, FLAG_IMG, FLAG_LINK, FLAG_MATH, FLAG_MERMAID, FLAG_SES, FLAG_TICK, FLAG_UI,
    FLAG_VIDEO, text_scan,
};
use super::{
    EAGER_ROWS, Place, Projection, ROW_BUILDS, RowContent, RowSpec, TurnRowKind, attachments,
    entries, footer_text, parts, prompt_dir, reply_hover, rhythm, settled_tail,
    turn_of, turn_tail, user_bubble,
};
use crate::TimelineHost;
use crate::detail::Category;
use crate::palette::Pal;
use crate::run_state::{LiveActivity, TurnTailState};
use crate::style::UI;
use crate::turns::{self, Block, Step};

/// Virtual-row root modifiers applied inside `rune::memo` so placeholders stay unmodified.
#[derive(Clone, Copy)]
pub(super) struct RowShell<'a> {
    pub(super) highlighted: bool,
    pub(super) marks: &'a crate::recall::Marks,
    pub(super) shaped: bool,
    pub(super) mark_id: u64,
    pub(super) focus_key: &'a str,
}

impl RowSpec {
    /// The room under what the row shows: to the row below, and over a divider's words.
    pub(crate) fn room_under<S: TimelineHost>(&self, s: &S) -> f32 {
        self.under + self.divider.map_or(0.0, |beside| crate::compaction::side(s, beside))
    }

    fn apply_shell(&self, p: &Pal, shell: Option<RowShell<'_>>, el: El) -> El {
        let Some(sh) = shell else { return el };
        let el = if sh.highlighted { el.fill(p.accent.alpha(0.12)).radius(8.0) } else { el };
        sh.marks.attach_row(&self.key, el, sh.shaped).focus_return(sh.focus_key.to_owned())
    }

    /// Memoizes a row at its own root key (`self.key`) with highlight, `marks.attach_row`, and
    /// `focus_return` applied *inside* the closure so the returned placeholder stays unmodified for
    /// Rune's `same_root_el` flattened-node reuse while preserving exact `{row_key}/{child}` paths.
    fn memo_row(&self, p: &Pal, shell: Option<RowShell<'_>>, ver: impl Hash, build: impl FnOnce() -> El) -> El {
        let sv = shell.map(|sh| (sh.highlighted, sh.shaped, sh.mark_id, sh.focus_key));
        rune::memo(self.key.as_str(), (ver, sv), || {
            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
            self.apply_shell(p, shell, build())
        })
    }

    /// A reply's text part (part `part` of message `mi`), its words held back for Grow, then
    /// show (`line_reveal`). The text a turn's footer copies shares its tail's hover
    /// (`reply_hover`), the tail being a row of its own under it.
    #[allow(clippy::too_many_arguments)]
    fn text_row<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, mi: usize, part: usize, body: &str, fade: f32, live: bool, pt: f32, footer: bool) -> El {
        let message = t.messages[mi].id();
        let prompt = prompt_dir(t, mi);
        let paced = s.line_hold().paced(&t.session, message, part);
        let body = paced.filter(|&n| body.is_char_boundary(n)).map_or(body, |n| &body[..n]);
        let reveal = if live || paced.is_some() { fade } else { 0.0 };
        let trim_bottom = rhythm::prose_bottom_trim(body);
        let (md_el, max_w, pl) = super::markdown_view_top(s, p, &self.key, body, reveal, live, Some(message), prompt);
        let md_el = if trim_bottom > 0.0 { md_el.mb(-trim_bottom) } else { md_el };
        let row = self.wrap_at(s, max_w, pl, col().w_full().pt(pt).child(md_el));
        match reply_hover(t, mi, part, live, footer) {
            Some(group) => row.hover_group_shared(group).hover_motion(crate::style::INSTANT, crate::style::INSTANT),
            None => row,
        }
    }

    pub fn build<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        self.build_with(s, p, t, proj, fade, latest_copy, None)
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) fn build_with<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>, shell: Option<RowShell<'_>>) -> El {
        let eager = EAGER_ROWS.get();
        let k = s.knobs();
        let cx = RowMemoContext::new(self, s, p, t);
        if !eager {
            match &self.content {
                RowContent::TurnText { message, part, live, pt } => {
                    if let Message::Assistant(a) = &t.messages[*message]
                        && let Some(Part::Text { text: body }) = a.parts.get(*part)
                    {
                        let scan = text_scan(a.part_gen(*part), body, *live);
                        let may_ui = scan.has(FLAG_UI)
                            || (*live && !body.ends_with('\n') && {
                                let tail = body.rfind('\n').map_or(0, |i| i + 1);
                                crate::genui::may_have_ui(&body[tail..], true)
                            });
                        let ui_on = may_ui && s.code_block_lang("ui");
                        let dw = if ui_on { crate::genui::width(s).to_bits() } else if scan.has(FLAG_MERMAID) { crate::genui::diagram_width(s).to_bits() } else { 0 };
                        let line = (
                            crate::experiments::version_key(k),
                            s.line_hold().paced(&t.session, &a.id, *part),
                        );
                        let has_fence = scan.has(FLAG_FENCE);
                        let copied = has_fence.then(|| crate::copied::stamp(s));
                        let wrap = has_fence.then(|| (s.wrap_code_blocks(), group_hash::code_wrap_stamp(s.code_wrap_overrides(), &self.key)));
                        let has_math = scan.has(FLAG_MATH);
                        if has_math && let Some(m) = s.math_client() {
                            m.hold();
                        }
                        let math_gen = has_math.then(|| rune_kit::math::version(&self.key));
                        let footer = footer_text(t, *message, *part);
                        let favicons = footer
                            && k.get(&crate::knobs::SOURCES_ENABLED) > 0.5
                            && k.get(&crate::knobs::SOURCES_ICONS) > 0.5;
                        let pictures = (scan.has(FLAG_IMG) || scan.has(FLAG_LINK) || favicons).then(|| {
                            let m = s.media_store();
                            let directory = s.active_session_id().and_then(|id| s.session_directory(id));
                            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str()), directory, favicons)
                        });
                        let own = parts::has_reply_hover(t, *message, *part, *live, footer).then(|| t.messages[*message].id());
                        let chips = scan.has(FLAG_SES).then(|| crate::session_chips::version(s, body));
                        let code = (!*live && scan.has(FLAG_TICK)).then(|| s.code_links_version());
                        let videos = (!*live && scan.has(FLAG_VIDEO)).then(|| {
                            (
                                s.media_store().videos.version(),
                                s.active_session_id().and_then(|id| s.session_directory(id)),
                            )
                        });
                        let reveal = if *live || line.1.is_some() { fade } else { 0.0 };
                        let ver = (
                            cx.base,
                            (scan.hash, body.len()),
                            [*live, ui_on],
                            [pt.to_bits(), reveal.to_bits()],
                            dw,
                            s.diagrams().hidden_in(body),
                            line,
                            (copied, wrap, math_gen, pictures, footer, chips, own, (code, videos)),
                        );
                        return self.memo_row(p, shell, ver, || {
                            if has_math {
                                rune_kit::math::collect(&self.key, || self.text_row(s, p, t, *message, *part, body, reveal, *live, *pt, footer))
                            } else {
                                self.text_row(s, p, t, *message, *part, body, reveal, *live, *pt, footer)
                            }
                        });
                    }
                }
                RowContent::Turn { start, end, block, kind, live, shimmers, pt, loc, group, .. } => {
                    let (end, live) = proj.turn_bounds(*start, *end, *live);
                    let shimmers = *shimmers && live;
                    let detail = s.timeline_detail();
                    let script_diffs = s.full_codemode(&t.session);
                    let flatten_cm = s.flatten_code_mode();
                    let flat_exec = script_diffs && !flatten_cm;
                    let turn_cx = cx.turn(s, detail, script_diffs, flatten_cm);
                    match kind {
                        TurnRowKind::Group { after_changes } if !shimmers => {
                            let disclosure = self.disclosure();
                            let open = crate::disclosure::is_open(s, &disclosure, disclosure.starts_with("r-") && detail.expanded(Category::Thinking));
                            let shutting = !open && crate::disclosure::is_shutting(s, &disclosure);
                            let after = flat_exec && *after_changes;
                            let range = group
                                .as_ref()
                                .and_then(|at| at.first().zip(at.last()))
                                .map_or(*start..end, |(first, last)| {
                                    *start + first.entry as usize..*start + last.entry as usize + 1
                                });
                            let mut can_memo = true;
                            let mut cached_steps = None;
                            let open_aux = if open || shutting {
                                match group.as_ref().and_then(|at| steps_from_locs(at, &t.messages[*start..range.end], script_diffs)) {
                                    Some(steps) => {
                                        let has_math = steps_may_have_math(&steps);
                                        if has_math && let Some(m) = s.math_client() {
                                            m.hold();
                                        }
                                        if calls_busy(&steps, live) {
                                            can_memo = false;
                                            None
                                        } else {
                                            let async_ver = (
                                                has_math.then(super::row_height::math_version_tracked),
                                                steps_have_mermaid_fence(&steps).then(|| s.diagrams().open_id()),
                                            );
                                            let aux = (cx.tools_aux(s, Some(&self.key), &steps), async_ver);
                                            cached_steps = Some(steps);
                                            Some(aux)
                                        }
                                    }
                                    None => {
                                        can_memo = false;
                                        None
                                    }
                                }
                            } else {
                                None
                            };
                            if can_memo {
                                let slice_hash = if open || shutting {
                                    group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm)
                                } else {
                                    group_hash::of(s, t, range.clone(), group.is_some(), &detail, script_diffs, flatten_cm)
                                };
                                let tile_ver = group
                                    .as_ref()
                                    .filter(|_| disclosure.contains(":events:"))
                                    .and_then(|at| group_hash::events_tile_stamp(s, at, &t.messages[*start..range.end], script_diffs));
                                let ver = (
                                    turn_cx,
                                    slice_hash,
                                    (open || shutting).then_some((*start, range.end)),
                                    (group.is_none().then_some(*block), group),
                                    ([live, open, shutting, after], s.expanded().opening_tail_skip(&disclosure)),
                                    [pt.to_bits(), fade.to_bits()],
                                    (open_aux, tile_ver),
                                );
                                return self.memo_row(p, shell, ver, || {
                                    if let Some(at) = group
                                        && let Some(steps) = cached_steps.or_else(|| steps_from_locs(at, &t.messages[*start..range.end], script_diffs))
                                    {
                                        let extra_after = extra_after_for(&steps, after);
                                        return self.wrap(s, turns::group(s, p, &t.session, &self.key, &steps, at, *start..range.end, live, fade, &extra_after).pt(*pt));
                                    }
                                    let blocks = turns::fold_with_flags((&t.session, *start), &entries(&t.messages[*start..end], &detail), live, &detail, script_diffs, flatten_cm);
                                    self.wrap_block(s, &t.session, &blocks, *block, live, flat_exec, turns::block_row(s, p, &t.session, &blocks, *block, *start..end, live, fade, *pt, flat_exec))
                                });
                            }
                        }
                        TurnRowKind::Events => {
                            if let Some(at) = group
                                && let Some((first, last)) = at.first().zip(at.last())
                            {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                let open = s.expanded().contains(&self.key);
                                let shutting = !open && crate::disclosure::is_shutting(s, &self.key);
                                let tile_ver = group_hash::events_tile_stamp(s, at, &t.messages[*start..range.end], script_diffs);
                                let ver = (
                                    turn_cx,
                                    group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm),
                                    group,
                                    pt.to_bits(),
                                    ([open, shutting], tile_ver),
                                );
                                return self.memo_row(p, shell, ver, || {
                                    let Some(steps) = steps_from_locs(at, &t.messages[*start..range.end], script_diffs) else { return self.wrap(s, col()) };
                                    self.wrap(s, turns::events_row(s, p, &t.session, &self.key, &steps).pt(*pt))
                                });
                            }
                        }
                        TurnRowKind::Subagent => {
                            if let Some(at) = loc {
                                let mi = *start + at.entry as usize;
                                if let Some(step) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) {
                                    let sub_ver = group_hash::subagent_row_stamp(s, &t.session, &step);
                                    let ver = (
                                        turn_cx,
                                        group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm),
                                        *at,
                                        sub_ver,
                                        pt.to_bits(),
                                    );
                                    return self.memo_row(p, shell, ver, || {
                                        self.wrap(s, turns::subagent_row(s, p, &t.session, &step).pt(*pt))
                                    });
                                }
                            }
                        }
                        TurnRowKind::Question => {
                            if let Some(at) = loc {
                                let mi = *start + at.entry as usize;
                                if let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) {
                                    let expanded = s.expanded();
                                    let qstate = expanded.get_prefixed("question-", id);
                                    let open = qstate.is_none_or(|d| d == crate::disclosure::Disclosure::Open);
                                    let shutting = matches!(qstate, Some(crate::disclosure::Disclosure::Shutting { .. }));
                                    let err_stamp = expanded.stamp_parts("tool:", id, "");
                                    let ver = (
                                        turn_cx,
                                        group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm),
                                        *at,
                                        ([open, shutting], err_stamp),
                                        pt.to_bits(),
                                        (s.tool_row_action_version(id), s.session_directory(&t.session), crate::copied::stamp(s)),
                                    );
                                    return self.memo_row(p, shell, ver, || {
                                        self.wrap_question(s, id, status, payload, crate::question_row::view(s, p, &t.session, id, status, payload).pt(*pt))
                                    });
                                }
                            }
                        }
                        TurnRowKind::Thought { thinking } if !shimmers => {
                            if let Some(at) = group
                                && let Some((first, last)) = at.first().zip(at.last())
                            {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                let slice = &t.messages[*start..range.end];
                                let default_open = detail.expanded(Category::Thinking);
                                let first_step = first.step(slice, script_diffs);
                                let (open, shutting) = match first_step {
                                    Some(Step::Thought { msg, index, .. }) => {
                                        if s.expanded().none_touched() {
                                            (default_open, false)
                                        } else {
                                            let rkey = format!("r-{msg}-{index}");
                                            let o = crate::disclosure::is_open(s, &rkey, default_open);
                                            (o, !o && crate::disclosure::is_shutting(s, &rkey))
                                        }
                                    }
                                    _ => (false, false),
                                };
                                let mut cached_steps = None;
                                let mut has_math = false;
                                let mut has_mermaid = false;
                                let mut can_memo = first_step.is_some();
                                if can_memo && (open || shutting) {
                                    match steps_from_locs(at, slice, script_diffs) {
                                        Some(steps) => {
                                            has_math = steps_may_have_math(&steps);
                                            if has_math && let Some(m) = s.math_client() { m.hold(); }
                                            has_mermaid = steps_have_mermaid_fence(&steps);
                                            cached_steps = Some(steps);
                                        }
                                        None => can_memo = false,
                                    }
                                }
                                if can_memo {
                                    let copied = (open || shutting).then(|| crate::copied::stamp(s));
                                    let async_ver = (has_math.then(|| super::row_height::math_row_version_tracked(&self.key)), has_mermaid.then(|| s.diagrams().open_id()));
                                    let ver = (turn_cx, group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm), group, [live, *thinking, open, shutting], [pt.to_bits(), fade.to_bits()], copied, async_ver);
                                    return self.memo_row(p, shell, ver, || {
                                        let Some(steps) = cached_steps.or_else(|| steps_from_locs(at, slice, script_diffs)) else { return self.wrap(s, col()) };
                                        let build = || self.wrap(s, turns::thought_row(s, p, &steps, live, *thinking, fade, *pt));
                                        if has_math { rune_kit::math::collect(&self.key, build) } else { build() }
                                    });
                                }
                            }
                        }
                        TurnRowKind::Calls { kind: ckind, after_changes, script_loc } => {
                            if let Some(at) = group
                                && let Some((first, last)) = at.first().zip(at.last())
                            {
                                let lo_entry = script_loc.map_or(first.entry, |sl| sl.entry.min(first.entry));
                                let hi_entry = script_loc.map_or(last.entry, |sl| sl.entry.max(last.entry));
                                let range = *start + lo_entry as usize..*start + hi_entry as usize + 1;
                                let slice = &t.messages[*start..range.end];
                                if let Some(steps) = steps_from_locs(at, slice, script_diffs)
                                    && !calls_busy(&steps, live)
                                {
                                    let after = flat_exec && *after_changes;
                                    let eff_script = script_loc.filter(|_| flat_exec);
                                    let aux = cx.tools_aux(s, None, &steps);
                                    let ver = (
                                        turn_cx,
                                        group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm),
                                        (group, *ckind, after, eff_script),
                                        live,
                                        pt.to_bits(),
                                        aux,
                                    );
                                    return self.memo_row(p, shell, ver, || {
                                        let script_step = eff_script.and_then(|sl| sl.step(slice, script_diffs));
                                        let out_after = match &script_step {
                                            Some(st) => turns::output_after_from_script(st, &steps),
                                            None => HashMap::new(),
                                        };
                                        self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, &out_after, *pt))
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
                RowContent::User { message, above, below, top } => {
                    if let Message::User { id, text, .. } = &t.messages[*message]
                        && s.user_glow_at(id).is_none()
                        && !s.user_menu_open_on(id)
                        && model::user_comments(id).is_empty()
                        && opencode_kit::mention::user_mentions(id).is_empty()
                        && !text.contains("ses_")
                    {
                        let expanded = s.expanded();
                        let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
                        let open = prompt_state == Some(crate::disclosure::Disclosure::Open);
                        let fold_user = s.fold_user_messages();
                        let past = fold_user && open && crate::fold::is_past(&t.session, id);
                        let viewport = if fold_user && crate::fold::needs_viewport(text) {
                            crate::fold::viewport_for(s, &t.session, text)
                        } else {
                            crate::fold::default_viewport()
                        };
                        let resolved_fold = crate::fold::Fold { viewport, past };
                        let shutting = matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
                        let quotes = expanded.stamp_parts("quote-open:", id, ":");
                        let (turn, more) = if s.assistive() {
                            (turn_of(t, *message), s.more_above(&t.session))
                        } else {
                            ((0, 0), false)
                        };
                        let ver = (
                            cx.base,
                            id.as_str(),
                            text.as_str(),
                            [*above, *below, past, fold_user, open, shutting, s.smooth_timeline(), s.assistive()],
                            quotes,
                            [viewport.to_bits(), top.to_bits()],
                            s.user_status_version(id),
                            (turn, more),
                        );
                        return self.memo_row(p, shell, ver, || {
                            let run = Place { above: *above, below: *below, top: *top, fold: resolved_fold };
                            self.wrap_turn(s, turn, more, text, user_bubble(s, p, &t.session, id, text, run, 0.0, None, None, &[]))
                        });
                    }
                }
                RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
                    let keep_copy = reply.is_some() && latest_copy == *reply;
                    let meta = reply.map(|i| parts::reply_meta_stamp(s, t, i));
                    let chip = reply.filter(|_| *sources && !*interrupted).and_then(|i| parts::sources_of(s, t, i));
                    let favicons = (chip.is_some() && k.get(&crate::knobs::SOURCES_ICONS) > 0.5)
                        .then(|| s.media_store().markdown.version());
                    let footer_ver = s.message_footer_version();
                    let footer_info = (footer_ver != 0)
                        .then(|| super::tail::turn_footer_info(t, reply.unwrap_or(*anchor), true))
                        .flatten();
                    let ids = (t.messages[*anchor].id(), reply.map(|i| t.messages[i].id()));
                    let ver = (
                        cx.base,
                        ids,
                        [*interrupted, *sources, keep_copy],
                        crate::copied::stamp(s),
                        (meta, chip),
                        (favicons, footer_ver, footer_info),
                    );
                    return self.memo_row(p, shell, ver, || {
                        self.wrap(s, settled_tail(s, p, t, *reply, *anchor, *interrupted, *sources, keep_copy))
                    });
                }
                RowContent::TurnTail { run, reply, anchor, busy, tail } => {
                    let session = t.session.as_str();
                    let anchor_msg = &t.messages[*anchor];
                    let has_text = reply.is_some();
                    let copy_id = t.messages[reply.unwrap_or(*anchor)].id();
                    let is_active = s.active_session_id() == Some(session);
                    let tk = format!("{session}\u{0}{run}");
                    let draining = reply.is_some_and(|i| s.line_hold().is_draining(session, t.messages[i].id()));
                    let settling = s.working_state().is_settling(session, run);
                    let raw_busy = *busy || draining;
                    let eff_busy = raw_busy || settling;
                    let run_st = s.run_state(session);
                    let tail_state = if settling && !raw_busy {
                        TurnTailState::Live(s.working_state().settling_activity(session).unwrap_or(LiveActivity::Working))
                    } else {
                        TurnTailState::of(run_st, eff_busy, anchor_msg)
                    };
                    let shown = !eff_busy && has_text;
                    let interrupted = matches!(tail_state, TurnTailState::Interrupted);
                    let detail = s.timeline_detail();
                    let compacting = super::tail::live_compaction(t, s.session_revert(session));
                    let fades_mask = super::tail::sync_fades(s, session, &tk, tail_state, &detail, compacting, shown, interrupted, has_text);
                    let footer_vis = fades_mask.is_some_and(|m| m[2]);
                    let words = crate::working::status(s, run_st);
                    let is_thinking = matches!(tail_state, TurnTailState::Live(LiveActivity::Thinking));
                    let live_thought_ver = (is_thinking
                        && detail.placement(Category::Thinking) == crate::detail::Placement::Grouped)
                        .then(|| {
                            let revert = s.session_revert(session);
                            let lt = crate::working::live_thoughts(&t.messages[..t.visible_len(revert)], &detail);
                            let default_open = detail.expanded(Category::Thinking);
                            let open = lt.as_ref().is_some_and(|lt| lt.has_details && crate::disclosure::is_open(s, &lt.key, default_open));
                            let heading = super::tail::thought_heading(s, session, lt.as_ref(), open);
                            let details = lt.map(|lt| {
                                let closing = lt.has_details && !open && crate::disclosure::is_shutting(s, &lt.key);
                                let async_ver = (open || closing).then(|| {
                                    let has_math = lt.parts.iter().any(|pt| rune_kit::math::may_have_math(pt.body));
                                    if has_math && let Some(m) = s.math_client() { m.hold(); }
                                    (has_math.then(super::row_height::math_version_tracked), lt.parts.iter().any(|pt| has_mermaid_fence(pt.body)).then(|| s.diagrams().open_id()))
                                });
                                let body_hash = (open || closing).then(|| {
                                    let mut h = std::hash::DefaultHasher::new();
                                    fade.to_bits().hash(&mut h);
                                    for part in &lt.parts { (part.body, part.streaming).hash(&mut h); }
                                    h.finish()
                                });
                                (lt.key, lt.has_details, open, closing, body_hash, async_ver)
                            });
                            (heading, details)
                        });
                    {
                        let launch_ver = is_active.then(|| {
                            let f = &s.working_state().fades;
                            (self.key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn)), f.launches())
                        });
                        let retry_stamp = matches!(tail_state, TurnTailState::Live(LiveActivity::Retrying))
                            .then(|| {
                                crate::run_state::open_retry(t, s.session_revert(session))
                                    .map(|r| crate::turn_errors::retry_copy_for(s, r))
                            })
                            .flatten();
                        let sources_on = k.get(&crate::knobs::SOURCES_ENABLED) > 0.5;
                        let sources = (sources_on && !interrupted)
                            .then(|| reply.and_then(|i| parts::sources_of(s, t, i)))
                            .flatten();
                        let favicons = (sources.is_some() && k.get(&crate::knobs::SOURCES_ICONS) > 0.5)
                            .then(|| s.media_store().markdown.version());
                        let last_text = reply.and_then(|i| parts::last_reply_text(&t.messages[i]));
                        let copy_y = parts::footer_top(last_text, sources.is_some());
                        let footer = super::tail::lane_footer(last_text, has_text, interrupted, sources.is_some());
                        let meta = reply.filter(|_| shown || interrupted || footer_vis).map(|i| parts::reply_meta_stamp(s, t, i));
                        let copied = crate::copied::is_copied_prefixed(s, "copy-", copy_id);
                        let footer_ver = s.message_footer_version();
                        let footer_info = (footer_ver != 0)
                            .then(|| super::tail::turn_footer_info(t, reply.unwrap_or(*anchor), !*busy))
                            .flatten();
                        let tail_geom = (
                            [
                                tail.to_bits(),
                                copy_y.to_bits(),
                                footer.to_bits(),
                                crate::knobs::actions_tail(k).duration.to_bits(),
                            ],
                            crate::knobs::working_knobs_stamp(k),
                        );
                        let working_ver = (
                            s.working_state().since(session).map(f64::to_bits),
                            s.working_state().label(),
                            is_active.then(|| s.working_state().transition_gen()),
                        );
                        let ver = (
                            cx.turn(s, detail, s.full_codemode(session), s.flatten_code_mode()),
                            run.as_str(),
                            copy_id,
                            [*busy, draining, settling, has_text, is_active, copied, compacting],
                            (run_st, tail_state, words, fades_mask, working_ver),
                            tail_geom,
                            (live_thought_ver, launch_ver, retry_stamp, sources, favicons, meta),
                            (s.turn_tail_extra_version(session), footer_ver, footer_info, (footer_ver != 0).then_some(eff_busy)),
                        );
                        return self.memo_row(p, shell, ver, || {
                            let (el, fold) = turn_tail(s, p, t, &self.key, run, *reply, *anchor, *busy, *tail, fade);
                            self.wrap_tail(s, el, fold)
                        });
                    }
                }
                RowContent::TurnDiff { idle, from, files, pt } => {
                    let id = t.messages[*idle].id();
                    let state = s.turn_diff(&t.session, from);
                    let expanded = s.expanded();
                    let show_state = expanded.get_prefixed("turn-diff:", id);
                    let open = show_state == Some(crate::disclosure::Disclosure::Open);
                    let shutting = matches!(show_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
                    let fold = [crate::style::sticky_top().to_bits(), crate::disclosure::fold(k).duration.to_bits(), k.get(&crate::disclosure::FOLD_FEATHER).to_bits()];
                    let ver = (
                        cx.base,
                        (id, from.as_str(), files.as_slice(), pt.to_bits()),
                        (fold, [open, shutting], expanded.stamp_parts("tool:turn-diff-", id, "/"), s.session_directory(&t.session)),
                        crate::turn_diff::state_stamp(&state, open || shutting),
                    );
                    return self.memo_row(p, shell, ver, || {
                        self.wrap(s, crate::turn_diff::view_state(s, p, &t.session, id, from, files, *pt, state))
                    });
                }
                RowContent::TurnDivider(run) => {
                    let ver = (cx.base, *run, k.get(&crate::compaction::DIVIDER_GAP).to_bits());
                    return self.memo_row(p, shell, ver, || {
                        self.wrap(s, crate::compaction::divider_of(s, p, text(opencode_i18n::t!("ui.message.interrupted")).key("label").font(UI).color(p.faint), *run))
                    });
                }
                RowContent::Compaction { message, piece, run } => {
                    if let Message::Compaction(c) = &t.messages[*message]
                        && c.status != model::CompactionStatus::Running
                    {
                        let stamp = crate::compaction::memo_stamp(s, c, *piece, *run);
                        return self.memo_row(p, shell, (cx.base, stamp), || self.wrap(s, crate::compaction::view(s, p, c, *piece, *run)));
                    }
                }
                _ => {}
            }
        }
        let el = self.build_unmemoized(s, p, t, proj, fade, latest_copy);
        self.apply_shell(p, shell, el)
    }

    #[allow(clippy::too_many_lines)]
    fn build_unmemoized<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        let k = s.knobs();
        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
        let el = match &self.content {
            RowContent::User { message, above, below, top } => match &t.messages[*message] {
                Message::User { id, text, .. } => {
                    let glow = s.user_glow_at(id).map_or(0.0, |at| crate::knobs::glow(k, s.clock() - at));
                    let fold_user = s.fold_user_messages();
                    let past = fold_user
                        && s.expanded().contains(&crate::fold::key(id))
                        && crate::fold::is_past(&t.session, id);
                    let viewport = if fold_user && (!opencode_kit::mention::user_mentions(id).is_empty() || text.contains("ses_")) {
                        0.0 // deferred to `user_bubble` against badge-expanded `shown`
                    } else if fold_user && crate::fold::needs_viewport(text) {
                        crate::fold::viewport_for(s, &t.session, text)
                    } else {
                        crate::fold::default_viewport()
                    };
                    let run = Place { above: *above, below: *below, top: *top, fold: crate::fold::Fold { viewport, past } };
                    let bubble = user_bubble(
                        s,
                        p,
                        &t.session,
                        id,
                        text,
                        run,
                        glow,
                        None,
                        crate::user_parts::quotes_on_message(s, p, &t.session, id, text, false),
                        &[],
                    );
                    if !s.assistive() {
                        return self.wrap(s, bubble);
                    }
                    return self.wrap_turn(s, turn_of(t, *message), s.more_above(&t.session), text, bubble);
                }
                _ => unreachable!(),
            },
            RowContent::Pending { id, pending_key, above, below, top } => {
                let item = s.inbox_for(&t.session).and_then(|i| i.items.iter().find(|i| &i.id == id));
                match item {
                    Some(item) => {
                        let cards = crate::user_parts::quotes_on_message(s, p, &t.session, id, &item.text, true);
                        let label = if cards.is_some() { item.text.clone() } else { s.pending_steer_label(item) };
                        let fold_user = s.fold_user_messages();
                        let past = fold_user
                            && s.expanded().contains(&crate::fold::key(id))
                            && crate::fold::is_past(&t.session, id);
                        let viewport = if fold_user && (!opencode_kit::mention::user_mentions(id).is_empty() || label.contains("ses_")) {
                            0.0 // deferred to `user_bubble` against badge-expanded `shown`
                        } else if fold_user && crate::fold::needs_viewport(&label) {
                            crate::fold::viewport_for(s, &t.session, &label)
                        } else {
                            crate::fold::default_viewport()
                        };
                        let run = Place { above: *above, below: *below, top: *top, fold: crate::fold::Fold { viewport, past } };
                        user_bubble(s, p, &t.session, id, &label, run, 0.0, Some(pending_key), cards, &[])
                    }
                    None => col(),
                }
            }
            RowContent::Notice { message, alongside, from, run, pt } => match &t.messages[*message] {
                Message::Notice(n) => {
                    let notice_at = |j| match &t.messages[j] {
                        Message::Notice(x) => Some(x),
                        _ => None,
                    };
                    let top = if crate::turn_errors::is_divider(n) { 0.0 } else { *pt };
                    col().w_full().pt(top).child(crate::turn_errors::notice_with(s, p, n, alongside.and_then(notice_at), from.and_then(notice_at), *run))
                }
                _ => unreachable!(),
            },
            RowContent::PendingNotice(id, _, pt) => {
                match s.inbox_for(&t.session).and_then(|i| i.waiting_notices().find(|n| n.id == *id)) {
                    Some(n) => col().w_full().pt(*pt).child(crate::turn_errors::notice(s, p, n, crate::compaction::Run::default())),
                    None => col(),
                }
            }
            RowContent::Error { message, pt } => match &t.messages[*message] {
                Message::Assistant(a) => crate::turn_errors::error(s, p, a).pt(*pt),
                _ => unreachable!(),
            },
            RowContent::Compaction { message, piece, run } => match &t.messages[*message] {
                Message::Compaction(c) => crate::compaction::view(s, p, c, *piece, *run),
                _ => unreachable!(),
            },
            RowContent::PendingFooter => parts::pending_footer_row(s, p),
            RowContent::CompactionQueued(run) => crate::compaction::queued(s, p, *run),
            RowContent::TurnDivider(run) => crate::compaction::divider_of(
                s,
                p,
                text(opencode_i18n::t!("ui.message.interrupted")).key("label").font(UI).color(p.faint),
                *run,
            ),
            RowContent::TurnDiff { idle, from, files, pt } => {
                crate::turn_diff::view(s, p, &t.session, t.messages[*idle].id(), from, files, *pt)
            }
            RowContent::TurnTail { run, reply, anchor, busy, tail } => {
                let (el, fold) = turn_tail(s, p, t, &self.key, run, *reply, *anchor, *busy, *tail, fade);
                return self.wrap_tail(s, el, fold);
            }
            RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
                settled_tail(s, p, t, *reply, *anchor, *interrupted, *sources, reply.is_some() && latest_copy == *reply)
            }
            RowContent::UserImages { id, pt } => attachments::view(s, p, id).map_or_else(col, |a| col().w_full().child(a)).pt(*pt),
            RowContent::ToolImages { start, end, tools } => {
                let (end, _) = proj.turn_bounds(*start, *end, false);
                attachments::tool_images(s, p, &t.messages[*start..end], tools)
            }
            RowContent::TurnText { message, part, live, pt } => match &t.messages[*message] {
                Message::Assistant(a) => match &a.parts[*part] {
                    Part::Text { text: body } => {
                        return self.text_row(s, p, t, *message, *part, body, fade, *live, *pt, footer_text(t, *message, *part));
                    }
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            },
            RowContent::Turn { start, end, block, kind, live, pt, loc, group, .. } => {
                let (end, live) = proj.turn_bounds(*start, *end, *live);
                let detail = s.timeline_detail();
                let script_diffs = s.full_codemode(&t.session);
                let flatten_cm = s.flatten_code_mode();
                let flat_exec = script_diffs && !flatten_cm;
                match kind {
                    TurnRowKind::Group { after_changes } => {
                        if let Some(at) = group
                            && let Some(last) = at.last()
                            && let Some(steps) = steps_from_locs(at, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            let grp_end = *start + last.entry as usize + 1;
                            let extra_after = extra_after_for(&steps, flat_exec && *after_changes);
                            return self.wrap(
                                s,
                                turns::group(s, p, &t.session, &self.key, &steps, at, *start..grp_end, live, fade, &extra_after).pt(*pt),
                            );
                        }
                    }
                    TurnRowKind::Events => {
                        if let Some(at) = group
                            && let Some(last) = at.last()
                            && let Some(steps) = steps_from_locs(at, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            return self.wrap(s, turns::events_row(s, p, &t.session, &self.key, &steps).pt(*pt));
                        }
                    }
                    TurnRowKind::Subagent => {
                        if let Some(at) = loc
                            && let Some(step) = at.step(&t.messages[*start..end], script_diffs)
                        {
                            return self.wrap(s, turns::subagent_row(s, p, &t.session, &step).pt(*pt));
                        }
                    }
                    TurnRowKind::Question => {
                        if let Some(at) = loc
                            && let Some(Step::Tool { id, status, payload, .. }) = at.step(&t.messages[*start..end], script_diffs)
                        {
                            return self.wrap_question(s, id, status, payload, crate::question_row::view(s, p, &t.session, id, status, payload).pt(*pt));
                        }
                    }
                    TurnRowKind::Thought { thinking } => {
                        if let Some(at) = group
                            && let Some(last) = at.last()
                            && let Some(steps) = steps_from_locs(at, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            return self.wrap(s, turns::thought_row(s, p, &steps, live, *thinking, fade, *pt));
                        }
                    }
                    TurnRowKind::Calls { kind: ckind, after_changes, script_loc } => {
                        if let Some(at) = group
                            && let Some(last) = at.last()
                        {
                            let slice = &t.messages[*start..*start + last.entry as usize + 1];
                            if let Some(steps) = steps_from_locs(at, slice, script_diffs) {
                                let after = flat_exec && *after_changes;
                                let script_step = script_loc.filter(|_| flat_exec).and_then(|sl| sl.step(slice, script_diffs));
                                let out_after = match &script_step {
                                    Some(st) => turns::output_after_from_script(st, &steps),
                                    None => HashMap::new(),
                                };
                                return self.wrap_calls(s, &t.session, *ckind, &steps, live, after, turns::calls_row(s, p, &t.session, *ckind, &steps, live, after, &out_after, *pt));
                            }
                        }
                    }
                    TurnRowKind::Fallback => {}
                }
                let blocks = turns::fold_with_flags((&t.session, *start), &entries(&t.messages[*start..end], &detail), live, &detail, script_diffs, flatten_cm);
                return match blocks.get(*block) {
                    Some(Block::Text { body, live, msg, part, .. }) => {
                        let mi = start + msg;
                        self.text_row(s, p, t, mi, *part, body, fade, *live, *pt, footer_text(t, mi, *part))
                    }
                    _ => self.wrap_block(s, &t.session, &blocks, *block, live, flat_exec, turns::block_row(s, p, &t.session, &blocks, *block, *start..end, live, fade, *pt, flat_exec)),
                };
            }
        };
        self.wrap(s, el)
    }
}
