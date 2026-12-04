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
    self, calls_aux_stamp, calls_busy, has_async_markdown, steps_from_locs, thought_has_async_content,
};
use super::{
    EAGER_ROWS, Place, RowContent, RowSpec, TurnRowKind, attachments, entries, footer_text,
    parts, prompt_dir, prompt_meta, reply_hover, rhythm, settled_tail, turn_of,
    ROW_BUILDS, turn_tail, user_bubble,
};
use crate::TimelineHost;
use crate::activity::label::step_event;
use crate::detail::Category;
use crate::palette::Pal;
use crate::run_state::{LiveActivity, TurnTailState};
use crate::style::UI;
use crate::turns::{self, Block, Step};

impl RowSpec {
    /// The room under what the row shows: to the row below, and over a divider's words.
    pub(crate) fn room_under<S: TimelineHost>(&self, s: &S) -> f32 {
        self.under + self.divider.map_or(0.0, |beside| crate::compaction::side(s, beside))
    }

    /// A reply's text part (part `part` of message `mi`), its words held back for Grow, then
    /// show (`line_reveal`). The text a turn's footer copies shares its tail's hover
    /// (`reply_hover`), the tail being a row of its own under it.
    #[allow(clippy::too_many_arguments)]
    fn text_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        mi: usize,
        part: usize,
        body: &str,
        fade: f32,
        live: bool,
        pt: f32,
        footer: bool,
    ) -> El {
        let message = t.messages[mi].id();
        let prompt = prompt_dir(t, mi);
        let body = s
            .line_hold()
            .paced(&t.session, message, part)
            .filter(|&n| body.is_char_boundary(n))
            .map_or(body, |n| &body[..n]);
        let trim_bottom = rhythm::prose_bottom_trim(body);
        let md_el = super::markdown_view_find(s, p, &self.key, body, fade, live, Some(message), prompt);
        let md_el = if trim_bottom > 0.0 { md_el.mb(-trim_bottom) } else { md_el };
        let words = col().w_full().pt(pt).child(md_el);
        let row = self.wrap(s, words);
        match reply_hover(t, mi, part, live, footer) {
            Some(group) => row.hover_group_shared(group).hover_motion(crate::style::INSTANT, crate::style::INSTANT),
            None => row,
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn build<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        fade: f32,
        latest_copy: Option<usize>,
    ) -> El {
        let eager = EAGER_ROWS.get();
        let find_ver = s.find_row_version(&self.key);
        let k = s.knobs();
        let look = (
            p.theme,
            p.generation,
            p.dark,
            p.readable,
            opencode_ui::readability::stamp(),
            opencode_i18n::locale().id(),
            crate::style::hover_none(),
            s.transcript_source_id(),
        );
        if !eager {
            match &self.content {
                RowContent::TurnText { message, part, live, pt } => {
                    if let Message::Assistant(a) = &t.messages[*message]
                        && let Some(Part::Text { text: body }) = a.parts.get(*part)
                    {
                        let dw = if body.contains("mermaid") { crate::genui::width(s).to_bits() } else { 0 };
                        let line = (
                            crate::experiments::version_key(k),
                            s.line_hold().paced(&t.session, &a.id, *part),
                        );
                        let has_fence = body.contains("```") || body.contains("~~~");
                        let copied = has_fence.then(|| crate::copied::current(s));
                        let wrap = has_fence.then(|| {
                            let default = s.wrap_code_blocks();
                            let overrides = s
                                .code_wrap_overrides()
                                .filter(|m| !m.is_empty())
                                .map(|m| {
                                    let mut v: Vec<(String, bool)> = m
                                        .iter()
                                        .filter(|(k, _)| {
                                            k.strip_prefix(self.key.as_str()).is_some_and(|rest| {
                                                rest.starts_with(':') || rest.starts_with("-md-") || rest.starts_with("-v-")
                                            })
                                        })
                                        .map(|(k, &on)| (k.clone(), on))
                                        .collect();
                                    v.sort();
                                    v
                                })
                                .unwrap_or_default();
                            (default, overrides)
                        });
                        let has_math = rune_kit::math::may_have_math(body);
                        if has_math && let Some(m) = s.math_client() {
                            m.hold();
                        }
                        let math_gen = has_math.then(|| rune_kit::math::version(&self.key));
                        let footer = footer_text(t, *message, *part);
                        let favicons = footer
                            && k.get(&crate::knobs::SOURCES_ENABLED) > 0.5
                            && k.get(&crate::knobs::SOURCES_ICONS) > 0.5;
                        let pictures = (body.contains("![") || body.contains("://") || favicons).then(|| {
                            let m = s.media_store();
                            let directory = s.active_session_id().and_then(|id| s.session_directory(id));
                            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.clone()), directory, favicons)
                        });
                        let own = reply_hover(t, *message, *part, *live, footer);
                        let chips = body.contains("ses_").then(|| crate::session_chips::version(s, body));
                        let code = (!*live && body.contains('`')).then(|| s.code_links_version());
                        let videos = (!*live && opencode_kit::path::mentions_video(body)).then(|| {
                            (
                                s.media_store().videos.version(),
                                s.active_session_id().and_then(|id| s.session_directory(id)),
                            )
                        });
                        let scale_bits = crate::scroller::device_scale().to_bits();
                        let ver = (
                            &t.session,
                            body.as_str(),
                            *live,
                            [pt.to_bits(), self.room_under(s).to_bits()],
                            fade.to_bits(),
                            look,
                            self.streaming,
                            find_ver,
                            dw,
                            s.diagrams().hidden_in(body),
                            line,
                            (
                                copied,
                                wrap,
                                math_gen,
                                pictures,
                                footer,
                                crate::style::content_w().to_bits(),
                                scale_bits,
                                chips,
                                own,
                                (code, videos),
                            ),
                        );
                        return rune::memo(self.key.clone(), ver, || {
                            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                            if has_math {
                                return rune_kit::math::collect(&self.key, || {
                                    self.text_row(s, p, t, *message, *part, body, fade, *live, *pt, footer)
                                });
                            }
                            self.text_row(s, p, t, *message, *part, body, fade, *live, *pt, footer)
                        });
                    }
                }
                RowContent::Turn { start, end, block, kind, live, shimmers, pt, loc, group, .. } => {
                    let detail = s.timeline_detail();
                    let script_diffs = s.full_codemode(&t.session);
                    let flatten_cm = s.flatten_code_mode();
                    let flat_exec = script_diffs && !flatten_cm;
                    let fold = crate::disclosure::fold(k).duration.to_bits();
                    let feather = k.get(&crate::disclosure::FOLD_FEATHER).to_bits();
                    let common = (
                        fold,
                        feather,
                        crate::style::content_w().to_bits(),
                        crate::scroller::device_scale().to_bits(),
                        detail,
                        (script_diffs, flatten_cm),
                        crate::style::sticky_top().to_bits(),
                        s.reduced_motion(),
                        s.smooth_timeline(),
                    );
                    match kind {
                        TurnRowKind::Group if !*shimmers => {
                            let disclosure = self.disclosure();
                            let open = s.expanded().contains(&disclosure);
                            let shutting = !open && crate::disclosure::is_shutting(s, &disclosure);
                            let thoughts = s.expanded().stamp("r-");
                            let tools_exp = (open || shutting).then(|| {
                                (
                                    s.expanded().stamp("tool:"),
                                    s.expanded().stamp(&format!("{}:events:", self.key)),
                                    s.expanded().stamp("execute-details:"),
                                    s.shell_output_version(),
                                )
                            });
                            let range = group
                                .as_ref()
                                .and_then(|at| at.first().zip(at.last()))
                                .map_or(*start..*end, |(first, last)| {
                                    *start + first.entry as usize..*start + last.entry as usize + 1
                                });
                            let slice_hash = if open || shutting {
                                group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm)
                            } else {
                                group_hash::of(s, t, range.clone(), group.is_some(), &detail, script_diffs, flatten_cm)
                            };
                            let ver = (
                                &t.session,
                                slice_hash,
                                (open || shutting).then_some((*start, range.end)),
                                (group.is_none().then_some(*block), group),
                                *live,
                                [pt.to_bits(), self.room_under(s).to_bits(), fade.to_bits()],
                                look,
                                (self.streaming, open, shutting, thoughts, tools_exp),
                                common,
                            );
                            return rune::memo(self.key.clone(), ver, || {
                                ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                                if let Some(at) = group
                                    && let Some(steps) = steps_from_locs(at, &t.messages[*start..range.end], script_diffs)
                                {
                                    return self.wrap(
                                        s,
                                        turns::group(s, p, &t.session, &self.key, &steps, at, *start..range.end, *live, fade, &Default::default()).pt(*pt),
                                    );
                                }
                                let blocks = turns::fold_with_flags(&entries(&t.messages[*start..*end], &detail), *live, &detail, script_diffs, flatten_cm);
                                self.wrap(s, turns::block_row(s, p, &t.session, &blocks, *block, *start..*end, *live, fade, *pt, flat_exec))
                            });
                        }
                        TurnRowKind::Events => {
                            if let Some(at) = group
                                && let Some((first, last)) = at.first().zip(at.last())
                            {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                let open = s.expanded().contains(&self.key);
                                let shutting = !open && crate::disclosure::is_shutting(s, &self.key);
                                let ver = (
                                    &t.session,
                                    group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm),
                                    group,
                                    [pt.to_bits(), self.room_under(s).to_bits()],
                                    look,
                                    (open, shutting, self.streaming),
                                    common,
                                );
                                return rune::memo(self.key.clone(), ver, || {
                                    ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                                    let Some(steps) = steps_from_locs(at, &t.messages[*start..range.end], script_diffs) else {
                                        return self.wrap(s, col());
                                    };
                                    self.wrap(s, turns::events_row(s, p, &t.session, &self.key, &steps).pt(*pt))
                                });
                            }
                        }
                        TurnRowKind::Subagent => {
                            if let Some(at) = loc {
                                let mi = *start + at.entry as usize;
                                if let Some(step) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) {
                                    let resolved = step_event(&step).and_then(|e| {
                                        let title = e.title.as_deref().unwrap_or("");
                                        s.resolve_subagent(&t.session, e.session.as_deref(), title)
                                            .map(str::to_owned)
                                            .filter(|_| s.can_open_subagent())
                                    });
                                    let ver = (
                                        &t.session,
                                        group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm),
                                        *at,
                                        resolved,
                                        (s.can_open_subagent(), self.streaming),
                                        [pt.to_bits(), self.room_under(s).to_bits()],
                                        look,
                                        common,
                                    );
                                    return rune::memo(self.key.clone(), ver, || {
                                        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                                        let Some(step) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) else {
                                            return self.wrap(s, col());
                                        };
                                        self.wrap(s, turns::subagent_row(s, p, &t.session, &step).pt(*pt))
                                    });
                                }
                            }
                        }
                        TurnRowKind::Question => {
                            if let Some(at) = loc {
                                let mi = *start + at.entry as usize;
                                if let Some(Step::Tool { id, .. }) = at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs) {
                                    let qkey = format!("question-{id}");
                                    let open = crate::disclosure::is_open(s, &qkey, true);
                                    let shutting = crate::disclosure::is_shutting(s, &qkey);
                                    let err_stamp = s.expanded().stamp(&crate::tools::key(id));
                                    let ver = (
                                        &t.session,
                                        group_hash::detail_of(s, t, mi..mi + 1, &detail, script_diffs, flatten_cm),
                                        *at,
                                        ([open, shutting, self.streaming], err_stamp),
                                        [pt.to_bits(), self.room_under(s).to_bits()],
                                        look,
                                        (s.tool_row_action_version(id), s.session_directory(&t.session), crate::copied::current(s)),
                                        common,
                                    );
                                    return rune::memo(self.key.clone(), ver, || {
                                        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                                        let Some(Step::Tool { id, status, input, metadata, .. }) =
                                            at.step(&t.messages[*start..(mi + 1).min(t.messages.len())], script_diffs)
                                        else {
                                            return self.wrap(s, col());
                                        };
                                        self.wrap(s, crate::question_row::view(s, p, &t.session, id, status, input, metadata).pt(*pt))
                                    });
                                }
                            }
                        }
                        TurnRowKind::Thought { thinking } if !*shimmers => {
                            if let Some(at) = group
                                && let Some((first, last)) = at.first().zip(at.last())
                            {
                                let range = *start + first.entry as usize..*start + last.entry as usize + 1;
                                if let Some(steps) = steps_from_locs(at, &t.messages[*start..range.end], script_diffs) {
                                    let rkey = match steps.first() {
                                        Some(Step::Thought { msg, index, .. }) => format!("r-{msg}-{index}"),
                                        _ => String::new(),
                                    };
                                    let open = !rkey.is_empty()
                                        && crate::disclosure::is_open(s, &rkey, *live && *thinking && detail.expanded(Category::Thinking));
                                    let shutting = !rkey.is_empty() && crate::disclosure::is_shutting(s, &rkey);
                                    if !(open || shutting) || !thought_has_async_content(&steps) {
                                        let ver = (
                                            &t.session,
                                            group_hash::of(s, t, range.clone(), true, &detail, script_diffs, flatten_cm),
                                            group,
                                            [*live, *thinking, open, shutting, self.streaming],
                                            [pt.to_bits(), self.room_under(s).to_bits(), fade.to_bits()],
                                            look,
                                            common,
                                        );
                                        return rune::memo(self.key.clone(), ver, || {
                                            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                                            let Some(steps) = steps_from_locs(at, &t.messages[*start..range.end], script_diffs) else {
                                                return self.wrap(s, col());
                                            };
                                            self.wrap(s, turns::thought_row(s, p, &steps, *live, *thinking, fade, *pt))
                                        });
                                    }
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
                                if let Some(steps) = steps_from_locs(at, &t.messages[*start..range.end], script_diffs)
                                    && !calls_busy(&steps, *live)
                                {
                                    let after = flat_exec && *after_changes;
                                    let eff_script = script_loc.filter(|_| flat_exec);
                                    let aux = calls_aux_stamp(s, &steps);
                                    let ver = (
                                        &t.session,
                                        group_hash::detail_of(s, t, range.clone(), &detail, script_diffs, flatten_cm),
                                        (group, *ckind, after, eff_script),
                                        *live,
                                        [pt.to_bits(), self.room_under(s).to_bits()],
                                        look,
                                        (
                                            self.streaming,
                                            s.session_directory(&t.session),
                                            s.expanded().stamp("tool:"),
                                            s.expanded().stamp("execute-details:"),
                                            crate::copied::current(s),
                                            aux,
                                        ),
                                        common,
                                    );
                                    return rune::memo(self.key.clone(), ver, || {
                                        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                                        let slice = &t.messages[*start..range.end];
                                        let Some(steps) = steps_from_locs(at, slice, script_diffs) else {
                                            return self.wrap(s, col());
                                        };
                                        let script_step = eff_script.and_then(|sl| sl.step(slice, script_diffs));
                                        let out_after = match &script_step {
                                            Some(st) => turns::output_after_from_script(st, &steps),
                                            None => HashMap::new(),
                                        };
                                        self.wrap(s, turns::calls_row(s, p, &t.session, *ckind, &steps, *live, after, &out_after, *pt))
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
                RowContent::User { message, above, below, top, fold } => {
                    if let Message::User { id, text, .. } = &t.messages[*message]
                        && s.user_glow_at(id).is_none()
                        && !s.user_menu_open_on(id)
                        && model::user_comments(id).is_empty()
                        && opencode_kit::mention::user_mentions(id).is_empty()
                        && !text.contains("ses_")
                    {
                        let prompt = crate::fold::key(id);
                        let open = s.expanded().contains(&prompt);
                        let fold_user = s.fold_user_messages();
                        let past = fold_user && open && crate::fold::is_past(&t.session, id);
                        let resolved_fold = crate::fold::Fold { viewport: fold.viewport, past };
                        let shutting = crate::disclosure::is_shutting(s, &prompt);
                        let quotes = s.expanded().stamp(&format!("quote-open:{id}:"));
                        let meta = prompt_meta(s, t, Some(*message));
                        let (turn, more) = if s.assistive() {
                            (turn_of(t, *message), s.more_above(&t.session))
                        } else {
                            ((0, 0), false)
                        };
                        let ver = (
                            &t.session,
                            id.as_str(),
                            text.as_str(),
                            [*above, *below, past, fold_user, open, shutting, self.streaming, s.smooth_timeline()],
                            quotes,
                            (look, fold.viewport.to_bits(), [top.to_bits(), self.room_under(s).to_bits()], crate::scroller::device_scale().to_bits()),
                            find_ver,
                            s.user_status_version(id),
                            &meta,
                            (crate::style::content_w().to_bits(), turn, more, s.assistive()),
                        );
                        return rune::memo(self.key.clone(), ver, || {
                            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                            let run = Place { above: *above, below: *below, top: *top, fold: resolved_fold };
                            self.wrap_turn(s, turn, more, text, user_bubble(s, p, &t.session, id, text, run, 0.0, None, None, &meta))
                        });
                    }
                }
                RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
                    let keep_copy = reply.is_some() && latest_copy == *reply;
                    let meta = reply.map(|i| parts::reply_meta(s, t, i));
                    let favicons = (*sources && k.get(&crate::knobs::SOURCES_ICONS) > 0.5)
                        .then(|| s.media_store().markdown.version());
                    let ids = (t.messages[*anchor].id(), reply.map(|i| t.messages[i].id()));
                    let ver = (
                        &t.session,
                        ids,
                        [*interrupted, *sources, keep_copy],
                        crate::copied::current(s),
                        meta,
                        look,
                        (
                            favicons,
                            crate::style::content_w().to_bits(),
                            self.room_under(s).to_bits(),
                            crate::scroller::device_scale().to_bits(),
                            find_ver,
                            s.message_footer_version(),
                        ),
                    );
                    return rune::memo(self.key.clone(), ver, || {
                        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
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
                    let words = crate::working::status(s, session, run_st);
                    let is_thinking = matches!(tail_state, TurnTailState::Live(LiveActivity::Thinking));
                    let mut live_thought_async = false;
                    let live_thought_ver = (is_thinking
                        && detail.placement(Category::Thinking) == crate::detail::Placement::Grouped)
                        .then(|| {
                            let revert = s.session_revert(session);
                            let lt = crate::working::live_thoughts(&t.messages[..t.visible_len(revert)], &detail)?;
                            let default_open = detail.expanded(Category::Thinking);
                            let open = lt.has_details && crate::disclosure::is_open(s, &lt.key, default_open);
                            let closing = lt.has_details && !open && crate::disclosure::is_shutting(s, &lt.key);
                            if open || closing {
                                live_thought_async = lt.parts.iter().any(|pt| has_async_markdown(pt.body));
                            }
                            let body_hash = (open || closing).then(|| {
                                let mut h = std::hash::DefaultHasher::new();
                                fade.to_bits().hash(&mut h);
                                for part in &lt.parts {
                                    (part.body, part.streaming).hash(&mut h);
                                }
                                h.finish()
                            });
                            Some((lt.key, lt.heading, lt.has_details, open, closing, body_hash))
                        })
                        .flatten();
                    if !live_thought_async {
                        let launch_ver = is_active.then(|| {
                            let f = &s.working_state().fades;
                            (self.key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn)), f.launches())
                        });
                        let retry_stamp = matches!(tail_state, TurnTailState::Live(LiveActivity::Retrying))
                            .then(|| {
                                crate::run_state::open_retry(t, s.session_revert(session))
                                    .map(|r| crate::turn_errors::retry_copy(r, s.now_second_ms()))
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
                        let meta = reply.filter(|_| shown || interrupted).map(|i| parts::reply_meta(s, t, i));
                        let fades_mask = is_active.then(|| s.working_state().fades.visible_mask(&tk));
                        let copied = crate::copied::is_copied(s, &format!("copy-{copy_id}"));
                        let footer_ver = s.message_footer_version();
                        let geom = [
                            crate::style::content_w().to_bits(),
                            crate::style::sticky_top().to_bits(),
                            crate::scroller::device_scale().to_bits(),
                            crate::disclosure::fold(k).duration.to_bits(),
                            k.get(&crate::disclosure::FOLD_FEATHER).to_bits(),
                            tail.to_bits(),
                            self.room_under(s).to_bits(),
                            copy_y.to_bits(),
                            footer.to_bits(),
                            k.get(&crate::knobs::WORKING_INTENSITY).to_bits(),
                            crate::knobs::actions_tail(k).duration.to_bits(),
                        ];
                        let ver = (
                            &t.session,
                            run.as_str(),
                            copy_id,
                            [*busy, draining, settling, has_text, is_active, copied, self.streaming, s.reduced_motion(), s.smooth_timeline()],
                            (run_st, tail_state, words, fades_mask, s.working_state().transition_gen(), s.expanded().stamp("r-")),
                            geom,
                            (detail, live_thought_ver, launch_ver, retry_stamp, sources, favicons, meta),
                            (s.turn_tail_extra_version(session), footer_ver, (footer_ver != 0).then_some((t.messages.len(), eff_busy))),
                            look,
                        );
                        return rune::memo(self.key.clone(), ver, || {
                            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                            self.wrap(s, turn_tail(s, p, t, &self.key, run, *reply, *anchor, *busy, *tail, fade))
                        });
                    }
                }
                _ => {}
            }
        }
        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
        let el = match &self.content {
            RowContent::User { message, above, below, top, fold } => match &t.messages[*message] {
                Message::User { id, text, .. } => {
                    let glow = s.user_glow_at(id).map_or(0.0, |at| crate::knobs::glow(k, s.clock() - at));
                    let past = s.fold_user_messages()
                        && s.expanded().contains(&crate::fold::key(id))
                        && crate::fold::is_past(&t.session, id);
                    let run = Place { above: *above, below: *below, top: *top, fold: crate::fold::Fold { viewport: fold.viewport, past } };
                    let bubble = user_bubble(
                        s,
                        p,
                        &t.session,
                        id,
                        text,
                        run,
                        glow,
                        None,
                        crate::user_parts::quotes_on_message(s, p, id, text, false),
                        &prompt_meta(s, t, Some(*message)),
                    );
                    if !s.assistive() {
                        return self.wrap(s, bubble);
                    }
                    return self.wrap_turn(s, turn_of(t, *message), s.more_above(&t.session), text, bubble);
                }
                _ => unreachable!(),
            },
            RowContent::Pending { id, pending_key, above, below, top, fold } => {
                let item = s.inbox_for(&t.session).and_then(|i| i.items.iter().find(|i| &i.id == id));
                match item {
                    Some(item) => {
                        let cards = crate::user_parts::quotes_on_message(s, p, id, &item.text, true);
                        let label = if cards.is_some() { item.text.clone() } else { s.pending_steer_label(item) };
                        let past = s.fold_user_messages()
                            && s.expanded().contains(&crate::fold::key(id))
                            && crate::fold::is_past(&t.session, id);
                        let run = Place { above: *above, below: *below, top: *top, fold: crate::fold::Fold { viewport: fold.viewport, past } };
                        user_bubble(s, p, &t.session, id, &label, run, 0.0, Some(pending_key), cards, &prompt_meta(s, t, None))
                    }
                    None => col(),
                }
            }
            RowContent::Notice { message, alongside, from, run, pt } => match &t.messages[*message] {
                Message::Notice(n) => {
                    let along_n = alongside.and_then(|j| match &t.messages[j] {
                        Message::Notice(x) => Some(x),
                        _ => None,
                    });
                    let from_n = from.and_then(|j| match &t.messages[j] {
                        Message::Notice(x) => Some(x),
                        _ => None,
                    });
                    col().w_full().pt(*pt).child(crate::turn_errors::notice_with(s, p, n, along_n, from_n, *run))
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
            RowContent::TurnTail { run, reply, anchor, busy, tail } => turn_tail(s, p, t, &self.key, run, *reply, *anchor, *busy, *tail, fade),
            RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
                settled_tail(s, p, t, *reply, *anchor, *interrupted, *sources, reply.is_some() && latest_copy == *reply)
            }
            RowContent::UserImages { id, pt } => attachments::view(s, p, id).map_or_else(col, |a| col().w_full().child(a)).pt(*pt),
            RowContent::ToolImages { start, end, tools } => attachments::tool_images(s, p, &t.messages[*start..*end], tools),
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
                let detail = s.timeline_detail();
                let script_diffs = s.full_codemode(&t.session);
                let flatten_cm = s.flatten_code_mode();
                let flat_exec = script_diffs && !flatten_cm;
                match kind {
                    TurnRowKind::Group => {
                        if let Some(at) = group
                            && let Some(last) = at.last()
                            && let Some(steps) = steps_from_locs(at, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            let grp_end = *start + last.entry as usize + 1;
                            return self.wrap(
                                s,
                                turns::group(s, p, &t.session, &self.key, &steps, at, *start..grp_end, *live, fade, &Default::default()).pt(*pt),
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
                            && let Some(step) = at.step(&t.messages[*start..*end], script_diffs)
                        {
                            return self.wrap(s, turns::subagent_row(s, p, &t.session, &step).pt(*pt));
                        }
                    }
                    TurnRowKind::Question => {
                        if let Some(at) = loc
                            && let Some(Step::Tool { id, status, input, metadata, .. }) = at.step(&t.messages[*start..*end], script_diffs)
                        {
                            return self.wrap(s, crate::question_row::view(s, p, &t.session, id, status, input, metadata).pt(*pt));
                        }
                    }
                    TurnRowKind::Thought { thinking } => {
                        if let Some(at) = group
                            && let Some(last) = at.last()
                            && let Some(steps) = steps_from_locs(at, &t.messages[*start..*start + last.entry as usize + 1], script_diffs)
                        {
                            return self.wrap(s, turns::thought_row(s, p, &steps, *live, *thinking, fade, *pt));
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
                                return self.wrap(s, turns::calls_row(s, p, &t.session, *ckind, &steps, *live, after, &out_after, *pt));
                            }
                        }
                    }
                    TurnRowKind::Fallback => {}
                }
                let blocks = turns::fold_with_flags(&entries(&t.messages[*start..*end], &detail), *live, &detail, script_diffs, flatten_cm);
                match blocks.get(*block) {
                    Some(Block::Text { body, live, msg, part, .. }) => {
                        let mi = start + msg;
                        return self.text_row(s, p, t, mi, *part, body, fade, *live, *pt, footer_text(t, mi, *part));
                    }
                    _ => turns::block_row(s, p, &t.session, &blocks, *block, *start..*end, *live, fade, *pt, flat_exec),
                }
            }
        };
        self.wrap(s, el)
    }
}