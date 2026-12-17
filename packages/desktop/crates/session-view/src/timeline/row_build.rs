//! Per-row memoized element builders for [`RowSpec::build`].
//!
//! Every `RowContent::Turn` variant (`Group`, `Events`, `Subagent`, `Question`, `Thought`, `Calls`)
//! reconstructs its own `Step`s directly from `loc` / `group: Rc<Vec<Loc>>` over its narrow message
//! span, eliminating whole-turn `turns::fold_with_flags` on row build, and keys its `rune::memo` on
//! its own slice rather than the growing turn's `*end`.

mod pending;
mod stream_key;
mod turn;
mod turn_text;
pub(super) use stream_key::stack_turn_key;
pub(super) use turn_text::scan_may_have_ui;

use std::hash::Hash;

use opencode_kit::model::{self, Message, Transcript};
use rune::{El, col, text};

use super::group_hash::RowMemoContext;
use super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::{
    EAGER_ROWS, Projection, ROW_BUILDS, RowContent, RowSpec, attachments, parts, tail::sealed_row,
    turn_tail,
};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::UI;

fn interrupted_divider<S: TimelineHost>(s: &S, p: &Pal, run: crate::compaction::Run) -> El {
    crate::compaction::divider_of(s, p, text(opencode_i18n::t!("ui.message.interrupted")).key("label").font(UI).color(p.faint), run)
}

pub(super) fn hold_math_if<S: TimelineHost>(s: &S, has_math: bool) {
    if has_math && let Some(m) = s.math_client() {
        m.hold();
    }
}

use super::notice_hash::{notice_at, notice_memo_ver};

/// Virtual-row root modifiers applied inside `rune::memo` so placeholders stay unmodified.
#[derive(Clone, Copy)]
pub(super) struct RowShell<'a> {
    pub(super) highlighted: bool,
    pub(super) marks: &'a crate::recall::Marks,
    pub(super) shaped: bool,
    pub(super) mark_id: u64,
    pub(super) focus_key: &'a str,
}

fn last_message_ms(messages: &[Message]) -> Option<i64> {
    messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => {
            let at = a.completed.unwrap_or(a.created);
            (at > 0).then_some(at)
        }
        Message::Note { step, .. } => {
            let at = step.completed.unwrap_or(step.created);
            (at > 0).then_some(at)
        }
        Message::Compaction(c) => (c.created > 0).then_some(c.created),
        Message::User { id, .. } => opencode_kit::mention::user_created(id)
            .or_else(|| opencode_kit::model::user_created(id))
            .filter(|&at| at > 0),
        Message::Notice(_) => None,
    })
}

impl RowSpec {
    /// Shared by the fast settled stamp lookup and the ordinary row memo, including closed groups.
    pub(super) fn host_version<S: TimelineHost>(&self, s: &S, session: &str) -> u64 {
        use std::hash::{DefaultHasher, Hasher};
        let find = s.find_row_version(&self.key);
        if !matches!(&self.content, RowContent::Turn { detail, .. } if detail.has_mcp_app) {
            return find;
        }
        let mut h = DefaultHasher::new();
        let enabled = s.mcp_apps_enabled(session);
        (find, enabled, enabled.then(|| s.mcp_apps_stamp(session))).hash(&mut h);
        h.finish()
    }

    /// An inter-turn gap's drawn height: its own space plus the seam divider beside it.
    pub(super) fn gap_height<S: TimelineHost>(s: &S, height: f32, divider: Option<crate::compaction::Beside>) -> f32 {
        (height + divider.map_or(0.0, |beside| crate::compaction::side(s, beside))).max(0.0).round()
    }

    fn gap_el<S: TimelineHost>(s: &S, height: f32, divider: Option<crate::compaction::Beside>) -> El {
        let glide = if s.software_decorative_reduced() { rune::Spring::NONE } else { opencode_ui::roll::SLIDE };
        rune::el().w_full().h(Self::gap_height(s, height, divider)).inert().a11y_hidden().no_scroll_anchor().fold_glide(glide).fold_feather(0.0)
    }

    pub(super) fn apply_shell(&self, p: &Pal, shell: Option<RowShell<'_>>, el: El) -> El {
        let Some(sh) = shell else { return el };
        let el = if sh.highlighted { el.fill(p.accent.alpha(0.12)).radius(8.0) } else { el };
        sh.marks.attach_row(&self.key, el, sh.shaped).focus_return(sh.focus_key)
    }

    fn notice_el<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, n: &model::Notice, meta: (Option<u32>, Option<u32>, crate::compaction::Run, f32)) -> El {
        let (alongside, from, run, pt) = meta;
        let top = if crate::turn_errors::is_divider(n) { 0.0 } else { pt };
        col().w_full().pt(top).child(crate::turn_errors::notice_in_row(s, p, &self.key, n, alongside.and_then(|j| notice_at(t, j)), from.and_then(|j| notice_at(t, j)), run))
    }

    /// Memoizes a row at its own root key (`self.key`) with highlight, `marks.attach_row`, and
    /// `focus_return` applied *inside* the closure so the returned placeholder stays unmodified for
    /// Rune's `same_root_el` flattened-node reuse while preserving exact `{row_key}/{child}` paths.
    fn memo_row(&self, p: &Pal, shell: Option<RowShell<'_>>, tag: u8, ver: impl Hash, build: impl FnOnce() -> El) -> El {
        let ver_hash = stamp_cache::hash_content_ver(tag, ver);
        self.memo_row_hashed(p, shell, ver_hash, build)
    }

    fn memo_row_hashed(&self, p: &Pal, shell: Option<RowShell<'_>>, ver_hash: u64, build: impl FnOnce() -> El) -> El {
        let combined = stamp_cache::combine_shell_ver(ver_hash, shell);
        rune::memo(self.key.as_str(), combined, || {
            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
            self.apply_shell(p, shell, build())
        })
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn memo_user_mentions_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>,
        shell: Option<RowShell<'_>>,
        cache: Option<CacheWrite>,
        (message, layout): (usize, pending::PromptLayout),
    ) -> Option<El> {
        let pending::PromptLayout { above, below, top } = layout;
        let Message::User { id, text, .. } = &t.messages[message] else {
            return None;
        };
        if s.user_glow_at(id).is_some()
            || s.user_menu_open_on(id)
            || !model::user_comments(id).is_empty()
        {
            return None;
        }
        let scan = crate::user_markdown::scan_prose(text);
        if ctx.fold_user && !scan.is_active() && text.may_have_session_id() {
            // Badge expansion of `@session:ses_…` in plain bubbles defers viewport sizing into
            // `user_bubble`; fall back to unmemoized so window-height changes stay exact.
            return None;
        }
        let mentions_h = stamp_cache::user_mentions_hash(s, id, text);
        let expanded = s.expanded();
        let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
        let prompt_present = prompt_state.is_some();
        let open = prompt_state == Some(crate::disclosure::Disclosure::Open);
        let shutting = matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
        let fold_user = ctx.fold_user;
        let needs_vp = fold_user && crate::fold::needs_viewport_scan(scan, text.len());
        let viewport = if needs_vp {
            crate::fold::viewport_for_prose(s, &t.session, text, scan)
        } else {
            crate::fold::default_viewport()
        };
        let fold = crate::fold::Fold { viewport };
        let quotes = expanded.stamp_parts("quote-open:", id, ":");
        let fold_spring = (fold_user || prompt_present || quotes != 0)
            .then_some([ctx.fold[1], ctx.fold_bounce_bits]);
        let md_aux = crate::user_markdown::memo_aux_prose(s, &t.session, &self.key, text, scan);
        let has_math = md_aux != 0 && scan.has_math();
        hold_math_if(s, has_math);
        let (turn, more) = if ctx.assistive {
            (super::turn_of(t, message), ctx.has_more_above)
        } else {
            ((0, 0), false)
        };
        let ver = (
            cx.base,
            id.as_str(),
            text,
            mentions_h,
            (
                [above, below, ctx.smooth_timeline, ctx.assistive],
                [fold_user, prompt_present, open, shutting, ctx.springing],
            ),
            (quotes, fold_spring),
            [fold.viewport.to_bits(), top.to_bits()],
            (s.user_status_version(id), md_aux, super::parts::footer_stamp(s, t, id)),
            (turn, more),
        );
        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_USER, ver);
        if let Some(w) = cache
            && !ctx.assistive
            && !open
            && !shutting
            && !needs_vp
        {
            stamp_cache::store(
                s,
                t,
                self,
                proj,
                ctx,
                w,
                ver_hash,
                message + 1,
                has_math,
                false,
                None,
                Box::new([]),
            );
        }
        Some(self.memo_row_hashed(p, shell, ver_hash, || {
            let text_cow = text.as_cow();
            let run = super::Place { above, below, top, fold };
            self.wrap_turn(
                s,
                turn,
                more,
                &text_cow,
                super::user_bubble(
                    s,
                    p,
                    &t.session,
                    id,
                    &text_cow,
                    run,
                    0.0,
                    super::PromptPosition::Delivered,
                    None,
                ),
            )
        }))
    }

    pub fn build<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        let ctx = TimelineRowCtx::new(s, p, &t.session, Some(t), crate::style::sticky_top(), 0, fade, latest_copy);
        self.build_with(s, p, t, proj, &ctx, None, None)
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) fn build_with<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, ctx: &TimelineRowCtx, shell: Option<RowShell<'_>>, cache: Option<CacheWrite>) -> El {
        let eager = EAGER_ROWS.get();
        if let RowContent::Gap { height, divider } = &self.content {
            let h_bits = Self::gap_height(s, *height, *divider).to_bits();
            if !eager {
                return rune::memo(self.key.as_str(), (h_bits, ctx.reduced_motion, ctx.software_decorative_reduced), || {
                    ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                    Self::gap_el(s, *height, *divider)
                });
            }
            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
            return Self::gap_el(s, *height, *divider);
        }
        let fade = ctx.fade;
        let find_ver = cache.map_or_else(|| self.host_version(s, &t.session), |c| c.find_ver);
        let cx = RowMemoContext { base: ctx.base(&t.session, find_ver, self.streaming) };
        if !eager {
            match &self.content {
                RowContent::TurnText { message, part, live, pt } => {
                    if let Some(el) = self.memo_turn_text_row(s, p, t, proj, ctx, &cx, shell, cache, (*message, *part, *live, *pt)) {
                        return el;
                    }
                }
                RowContent::Turn { start, end, pt, detail: row } => {
                    let span = turn::TurnSpan { start: *start, end: *end, pt: *pt };
                    if let Some(el) = self.memo_turn_row(s, p, t, proj, ctx, &cx, shell, cache, span, row) {
                        return el;
                    }
                }
                RowContent::User { message, above, below, top } => {
                    let layout = pending::PromptLayout { above: *above, below: *below, top: *top };
                    if let Some(el) = self.memo_user_row(s, p, t, proj, ctx, &cx, shell, cache, (*message, layout))
                        .or_else(|| self.memo_user_mentions_row(s, p, t, proj, ctx, &cx, shell, cache, (*message, layout)))
                    {
                        return el;
                    }
                }
                RowContent::Pending { id, above, below, top } => {
                    let layout = pending::PromptLayout { above: *above, below: *below, top: *top };
                    if let Some(el) = self.memo_pending_row(s, p, t, ctx, &cx, shell, (id, layout, pending::position(proj, id))) {
                        return el;
                    }
                }
                RowContent::PendingFooter => {
                    return self.memo_pending_footer_row(s, p, ctx, &cx, shell, parts::pending_tail(proj));
                }
                RowContent::TurnFooter { reply, anchor, interrupted, sources, extra } => {
                    let (reply, anchor) = (reply.map(|i| i as usize), *anchor as usize);
                    let keep_copy = reply.is_some() && ctx.latest_copy == reply;
                    let meta = reply.map(|i| parts::reply_meta_stamp(s, t, i));
                    let chip = reply.filter(|_| *sources && !*interrupted).and_then(|i| parts::sources_of(s, t, i));
                    let favicons = (chip.is_some() && ctx.sources_icons)
                        .then(|| s.media_store().markdown.version());
                    let footer_ver = s.message_footer_version();
                    let footer_info = (footer_ver != 0)
                        .then(|| super::tail::turn_footer_info(t, reply.unwrap_or(anchor), true))
                        .flatten();
                    let ids = (t.messages[anchor].id(), reply.map(|i| t.messages[i].id()));
                    let turn_media_ver = (!*interrupted && reply.is_some() && s.transcript_media())
                        .then(|| crate::media::turn::turn_media_stamp(s, t, reply.unwrap_or(anchor), ctx.media_cfg, ctx.detail));
                    let sealing = s.working_state().sealed_footer_id(&t.session, &self.key)
                        .map(|id| (id, super::tail::extra_stamp(s, &t.session, &self.key)));
                    let draining = ids.1.is_some_and(|id| s.line_hold().is_draining(&t.session, id));
                    let ver = (
                        cx.base,
                        ids,
                        ([*interrupted, *sources, keep_copy, draining], sealing, extra.to_bits()),
                        crate::copied::stamp(s),
                        (meta, chip),
                        (favicons, footer_ver, footer_info, turn_media_ver),
                    );
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_FOOTER, ver);
                    if let Some(w) = cache && sealing.is_none() && !draining {
                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, stamp_cache::turn_dep_end(t, reply.unwrap_or(anchor)), false, false, None, Box::new([]));
                    }
                    return self.memo_row_hashed(p, shell, ver_hash, || {
                        self.wrap(s, sealed_row(s, p, t, &self.key, reply, anchor, *interrupted, *sources, keep_copy, *extra))
                    });
                }
                RowContent::TurnTail { reply, anchor, detail: tail_detail } => {
                    let (reply, anchor) = (reply.map(|i| i as usize), *anchor as usize);
                    let ver_hash = stamp_cache::turn_tail_ver_hash(s, t, ctx, cx.base, &self.key, reply, anchor, tail_detail);
                    return self.memo_row_hashed(p, shell, ver_hash, || {
                        let (el, fold) = turn_tail(s, p, t, &self.key, tail_detail, reply, anchor);
                        self.wrap_tail(s, el, fold)
                    });
                }
                RowContent::TurnDiff { from, detail: diff } => {
                    let id = t.messages[diff.idle as usize].id();
                    let state = s.turn_diff(&t.session, from);
                    let expanded = s.expanded();
                    let (open, shutting) = expanded.open_and_shutting_prefixed("turn-diff:", id, false);
                    let ver = (
                        cx.base,
                        (id, &**from, &*diff.files, diff.pt.to_bits()),
                        (ctx.fold, [open, shutting], expanded.stamp_parts("tool:turn-diff-", id, "/"), crate::turn_diff::gap_stamp(expanded, &t.session, id), s.session_directory(&t.session)),
                        crate::turn_diff::state_stamp(&state, open || shutting),
                    );
                    return self.memo_row(p, shell, stamp_cache::TAG_TURN_DIFF, ver, || {
                        self.wrap(s, crate::turn_diff::view_state(s, p, &t.session, id, from, &diff.files, diff.pt, state))
                    });
                }
                RowContent::TurnDivider(run) => {
                    let ver = (cx.base, *run);
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_DIVIDER, ver);
                    if let Some(w) = cache {
                        stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, 0, false, false, None, Box::new([]));
                    }
                    return self.memo_row_hashed(p, shell, ver_hash, || {
                        self.wrap(s, interrupted_divider(s, p, *run))
                    });
                }
                RowContent::ForkOrigin(run) => {
                    let source = s.fork_source(&t.session);
                    let ver = (cx.base, *run, s.can_open_session(), &source);
                    return self.memo_row(p, shell, stamp_cache::TAG_FORK_ORIGIN, ver, || {
                        self.wrap(s, super::fork_origin::view(s, p, source.as_ref(), *run))
                    });
                }
                RowContent::Compaction { message, piece, run } => {
                    if let Message::Compaction(c) = &t.messages[*message as usize]
                        && c.status != model::CompactionStatus::Running
                    {
                        let stamp = crate::compaction::memo_stamp(s, c, *piece, *run);
                        return self.memo_row(p, shell, stamp_cache::TAG_COMPACTION, (cx.base, stamp), || self.wrap(s, crate::compaction::view(s, p, c, *piece, *run)));
                    }
                }
                RowContent::Notice { message, alongside, from, run, pt } => {
                    let meta = (*alongside, *from, *run, *pt);
                    if let Message::Notice(n) = &t.messages[*message as usize]
                        && let Some(ver_hash) = notice_memo_ver(s, t, ctx, cx.base, n, meta)
                    {
                        if let Some(w) = cache {
                            let dep_end = (*message as usize)
                                .max(alongside.map_or(0, |j| j as usize))
                                .max(from.map_or(0, |j| j as usize))
                                + 1;
                            stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, dep_end, false, false, None, Box::new([]));
                        }
                        return self.memo_row_hashed(p, shell, ver_hash, || self.wrap(s, self.notice_el(s, p, t, n, meta)));
                    }
                }
                _ => {}
            }
        }
        let el = self.build_unmemoized(s, p, t, proj, fade, ctx.latest_copy);
        self.apply_shell(p, shell, el)
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn build_unmemoized<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
        let el = match &self.content {
            RowContent::Gap { height, divider } => return Self::gap_el(s, *height, *divider),
            RowContent::User { message, above, below, top } => {
                return self.build_user_unmemoized(s, p, t, *message, pending::PromptLayout { above: *above, below: *below, top: *top });
            }
            RowContent::Pending { id, above, below, top } => {
                return self.build_pending_unmemoized(s, p, t, id, pending::position(proj, id), pending::PromptLayout { above: *above, below: *below, top: *top });
            }
            RowContent::Notice { message, alongside, from, run, pt } => match &t.messages[*message as usize] {
                Message::Notice(n) => self.notice_el(s, p, t, n, (*alongside, *from, *run, *pt)),
                _ => unreachable!(),
            },
            RowContent::PendingNotice(id, subagent, pt) => {
                match s.inbox_for(&t.session).and_then(|i| i.waiting_notices().find(|n| n.id == **id)) {
                    // Keep the delivered row's path so its title doesn't exit over a second copy.
                    Some(n) if *subagent => crate::turns::subagent_row(s, p, &t.session, &crate::turns::Step::Notice(n), 0).pt(*pt),
                    Some(n) => col().w_full().pt(*pt).child(crate::turn_errors::notice_in_row(s, p, &self.key, n, None, None, crate::compaction::Run::default())),
                    None => col(),
                }
            }
            RowContent::Error { message, pt } => match &t.messages[*message] {
                Message::Assistant(a) => crate::turn_errors::error(s, p, a).pt(*pt),
                Message::Notice(n) => {
                    let base_ms = n
                        .idle_error()
                        .filter(|e| e.kind == "provider.go-limit")
                        .and_then(|_| last_message_ms(&t.messages[..*message]))
                        .unwrap_or(0);
                    crate::turn_errors::step_error(s, p, n.idle_error(), "", base_ms).pt(*pt)
                }
                _ => unreachable!(),
            },
            RowContent::Compaction { message, piece, run } => match &t.messages[*message as usize] {
                Message::Compaction(c) => crate::compaction::view(s, p, c, *piece, *run),
                _ => unreachable!(),
            },
            RowContent::PendingFooter => parts::pending_footer_row(s, p, parts::pending_tail(proj)),
            RowContent::CompactionQueued(run) => crate::compaction::queued(s, p, *run),
            RowContent::TurnDivider(run) => interrupted_divider(s, p, *run),
            RowContent::ForkOrigin(run) => {
                let source = s.fork_source(&t.session);
                super::fork_origin::view(s, p, source.as_ref(), *run)
            }
            RowContent::TurnDiff { from, detail: diff } => {
                crate::turn_diff::view(s, p, &t.session, t.messages[diff.idle as usize].id(), from, &diff.files, diff.pt)
            }
            RowContent::TurnTail { reply, anchor, detail: tail } => {
                let (el, fold) = turn_tail(s, p, t, &self.key, tail, reply.map(|i| i as usize), *anchor as usize);
                return self.wrap_tail(s, el, fold);
            }
            RowContent::TurnFooter { reply, anchor, interrupted, sources, extra } => {
                let reply = reply.map(|i| i as usize);
                sealed_row(s, p, t, &self.key, reply, *anchor as usize, *interrupted, *sources, reply.is_some() && latest_copy == reply, *extra)
            }
            RowContent::UserImages { id, pt } => {
                let images = attachments::view(s, p, id).map_or_else(col, |a| col().w_full().child(a)).pt(*pt);
                // A file-only prompt has no bubble for its actions, including after
                // rejection moves it from the inbox into the transcript.
                let has_words = || match t.hot_index_of(id).and_then(|i| t.messages.get(i)) {
                    Some(Message::User { text, .. }) => !text.is_blank(),
                    _ => s.inbox_for(&t.session).is_some_and(|inbox| {
                        inbox.steering().any(|item| item.id == *id && !item.text.trim().is_empty())
                    }),
                };
                if let Some(status) = s.user_status(p, id)
                    && parts::pending_tail(proj) != Some(id)
                    && model::user_comments(id).is_empty()
                    && !has_words()
                {
                    images.child(rune::row().key("actions").w_full().h(20.0).mt(8.0).justify_end().child(status))
                } else { images }
            }
            RowContent::ToolImages { start, end, tools } => {
                let (start, end) = (*start as usize, proj.turn_bounds(*start as usize, *end as usize, false).0);
                attachments::tool_images(s, p, &t.messages[start..end], tools)
            }
            RowContent::TurnText { message, part, live, pt } => {
                return self.build_turn_text_unmemoized(s, p, t, proj, fade, (*message, *part, *live, *pt));
            }
            RowContent::Turn { start, end, pt, detail: row } => {
                let span = turn::TurnSpan { start: *start, end: *end, pt: *pt };
                return self.build_turn_unmemoized(s, p, t, proj, fade, span, row);
            }
        };
        self.wrap(s, el)
    }
}
