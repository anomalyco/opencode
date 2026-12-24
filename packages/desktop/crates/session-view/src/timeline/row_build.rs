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
pub(super) use turn::fold_span;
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

/// True when `message` is the newest error row with no later user or assistant row (trailing
/// notices such as a model switch keep the failed turn's retry button visible).
fn is_latest_error(proj: &Projection, message: usize) -> bool {
    proj.iter().rev().find_map(|r| match &r.content {
        RowContent::Error { message: m, .. } => Some(*m == message),
        RowContent::User { .. } | RowContent::Turn { .. } | RowContent::TurnText { .. } => Some(false),
        _ => None,
    }) == Some(true)
}

fn interrupted_divider<S: TimelineHost>(s: &S, p: &Pal, run: crate::compaction::Run) -> El {
    crate::compaction::divider_of(s, p, text(opencode_i18n::t!("ui.message.interrupted")).key("label").font(UI).color(p.faint), run)
}

pub(super) fn hold_math_if<S: TimelineHost>(s: &S, has_math: bool) {
    if has_math && let Some(m) = s.math_client() {
        m.hold();
    }
}

use super::notice_hash::{notice_at, notice_memo_ver};

fn tool_images_slice<'a>(t: &'a Transcript, proj: &Projection, start: u32, end: u32) -> &'a [Message] {
    let (start, end) = (start as usize, proj.turn_bounds(start as usize, end as usize, false).0);
    &t.messages[start..end]
}

fn user_images_has_words(s: &dyn ops::RowBuildOps, t: &Transcript, id: &str) -> bool {
    match t.hot_index_of(id).and_then(|i| t.messages.get(i)) {
        Some(Message::User { text, .. }) => !text.is_blank(),
        _ => s.inbox_for(&t.session).is_some_and(|inbox| {
            inbox.steering().any(|item| item.id == id && !item.text.trim().is_empty())
        }),
    }
}

fn build_user_images(s: &dyn ops::RowBuildOps, p: &Pal, t: &Transcript, proj: &Projection, id: &str, pt: f32) -> El {
    let images = s.attachments_view(p, id).map_or_else(col, |a| col().w_full().child(a)).pt(pt);
    if let Some(status) = s.user_status(p, id)
        && parts::pending_tail(proj) != Some(id)
        && model::user_comments(id).is_empty()
        && !user_images_has_words(s, t, id)
    {
        images.child(rune::row().key("actions").w_full().h(20.0).mt(8.0).justify_end().child(status))
    } else {
        images
    }
}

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

    #[inline(never)]
    fn memo_user_mentions_row(
        &self, s: &dyn ops::RowBuildOps, p: &Pal, a: &MemoCall<'_>,
        message: usize, layout: pending::PromptLayout,
    ) -> Option<El> {
        let (t, proj, ctx, cx, shell, cache) = (a.t, a.proj, a.ctx, a.cx, a.shell, a.cache);
        let pending::PromptLayout { above, below, top } = layout;
        let Message::User { id, text, .. } = &t.messages[message] else { return None };
        if s.user_glow_or_menu(id) || !model::user_comments(id).is_empty() { return None; }
        let scan = crate::user_markdown::scan_prose(text);
        if ctx.fold_user && !scan.is_active() && text.len() <= crate::user_markdown::MAX_USER_MARKDOWN_BYTES && text.may_have_session_id() { return None; }
        let mentions_h = s.user_mentions_hash(id, text);
        let expanded = s.expanded();
        let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
        let prompt_present = prompt_state.is_some();
        let open = prompt_state == Some(crate::disclosure::Disclosure::Open);
        let shutting = matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
        let fold_user = ctx.fold_user;
        let needs_vp = fold_user && crate::fold::needs_viewport_scan(scan, text.len());
        let viewport = if needs_vp { s.viewport_for_prose(&t.session, text, scan) } else { crate::fold::default_viewport() };
        let fold = crate::fold::Fold { viewport };
        let quotes = expanded.stamp_parts("quote-open:", id, ":");
        let fold_spring = (fold_user || prompt_present || quotes != 0).then_some([ctx.fold[1], ctx.fold_bounce_bits]);
        let md_aux = s.memo_aux_prose(&t.session, &self.key, text, scan);
        let has_math = md_aux != 0 && scan.has_math();
        s.hold_math_if(has_math);
        let (turn, more) = if ctx.assistive { (super::turn_of(t, message), ctx.has_more_above) } else { ((0, 0), false) };
        let ver = (
            cx.base,
            id.as_str(),
            text,
            mentions_h,
            ([above, below, ctx.smooth_timeline, ctx.assistive], [fold_user, prompt_present, open, shutting, ctx.springing]),
            (quotes, fold_spring),
            [fold.viewport.to_bits(), top.to_bits()],
            (s.user_status_version(id), md_aux, s.footer_stamp(t, id)),
            (turn, more),
        );
        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_USER, ver);
        if let Some(w) = cache && !ctx.assistive && !open && !shutting && !needs_vp && !scan.needs_block_width() {
            s.store_cache(StoreRowArgs { t, r: self, proj, ctx, write: w, ver_hash, dep_end: message + 1, hold_math: has_math });
        }
        Some(self.memo_row_hashed(p, shell, ver_hash, || {
            let text_cow = text.as_cow();
            let run = super::Place { above, below, top, fold };
            s.build_wrapped_user(p, WrappedUserArgs { spec: self, session: &t.session, id, text: &text_cow, run, turn, more })
        }))
    }

    pub fn build<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        let ctx = TimelineRowCtx::new(s, p, &t.session, Some(t), crate::style::sticky_top(), 0, fade, latest_copy);
        self.build_with(s, p, t, proj, &ctx, None, None)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_with<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, ctx: &TimelineRowCtx, shell: Option<RowShell<'_>>, cache: Option<CacheWrite>) -> El {
        s.enter_code_blocks(Some(&t.session), || self.build_with_inner(s, p, BuildWithArgs { t, proj, ctx, shell, cache }))
    }

    #[inline(never)]
    fn build_with_inner(&self, s: &dyn ops::RowBuildOps, p: &Pal, a: BuildWithArgs<'_>) -> El {
        let BuildWithArgs { t, proj, ctx, shell, cache } = a;
        let eager = EAGER_ROWS.get();
        if let RowContent::Gap { height, divider } = &self.content {
            let h_bits = s.gap_height(*height, *divider).to_bits();
            if !eager {
                return rune::memo(self.key.as_str(), (h_bits, ctx.reduced_motion, ctx.software_decorative_reduced), || {
                    ROW_BUILDS.set(ROW_BUILDS.get() + 1);
                    s.gap_el(*height, *divider)
                });
            }
            ROW_BUILDS.set(ROW_BUILDS.get() + 1);
            return s.gap_el(*height, *divider);
        }
        let fade = ctx.fade;
        let find_ver = cache.map_or_else(|| s.host_version(self, &t.session), |c| c.find_ver);
        let cx = RowMemoContext { base: ctx.base(&t.session, find_ver, self.streaming, self.is_reply_head()) };
        let mc = MemoCall { spec: self, t, proj, ctx, cx: &cx, shell, cache };
        if !eager {
            match &self.content {
                RowContent::TurnText { message, part, live, pt, .. } => {
                    if let Some(el) = s.memo_turn_text(p, &mc, (*message, *part, *live, *pt)) { return el; }
                }
                RowContent::Turn { start, end, pt, detail: row } => {
                    if let Some(el) = s.memo_turn(p, &mc, turn::TurnSpan { start: *start, end: *end, pt: *pt }, row) { return el; }
                }
                RowContent::User { message, above, below, top } => {
                    let layout = pending::PromptLayout { above: *above, below: *below, top: *top };
                    if let Some(el) = s.memo_user(p, &mc, *message, layout)
                        .or_else(|| self.memo_user_mentions_row(s, p, &mc, *message, layout))
                    {
                        return el;
                    }
                }
                RowContent::Pending { id, above, below, top } => {
                    let layout = pending::PromptLayout { above: *above, below: *below, top: *top };
                    if let Some(el) = s.memo_pending(p, &mc, id, layout, pending::position(proj, id)) { return el; }
                }
                RowContent::PendingFooter => return s.memo_pending_footer(p, &mc, parts::pending_tail(proj)),
                RowContent::UserImages { id, pt } => {
                    let fades = &s.working_state().fades;
                    if ctx.reduced_motion || !fades.has_active_file_delivery(id, || s.clock()) {
                        let store = s.media_store();
                        let ver = (
                            cx.base,
                            id.as_str(),
                            pt.to_bits(),
                            (
                                s.user_status_version(id),
                                parts::pending_tail(proj) == Some(id.as_str()),
                                user_images_has_words(s, t, id),
                            ),
                            model::prompt_extras_generation(),
                            (store.media.version(), store.viewing.as_ref().map(|v| v.id.as_str()), s.knobs().get(&crate::knobs::IMAGE_FLIGHT).to_bits()),
                            fades.launched_epoch(id),
                        );
                        return self.memo_row(p, shell, stamp_cache::TAG_USER_IMAGES, ver, || {
                            s.wrap(self, build_user_images(s, p, t, proj, id, *pt))
                        });
                    }
                }
                RowContent::ToolImages { start, end, tools } => {
                    let slice = tool_images_slice(t, proj, *start, *end);
                    let store = s.media_store();
                    let transcript_media = s.transcript_media();
                    let media_ver = transcript_media.then(|| {
                        (slice.len(), crate::media::turn::tool_media_stamp(t, *start as usize, ctx.media_cfg))
                    });
                    let ver = (
                        cx.base,
                        (*start, *end),
                        &**tools,
                        (store.media.version(), store.viewing.as_ref().map(|v| v.id.as_str()), s.knobs().get(&crate::knobs::IMAGE_FLIGHT).to_bits()),
                        (transcript_media, media_ver, attachments::tool_images_stamp(slice, tools)),
                    );
                    return self.memo_row(p, shell, stamp_cache::TAG_TOOL_IMAGES, ver, || {
                        s.wrap(self, s.tool_images(p, slice, tools))
                    });
                }
                RowContent::TurnFooter { reply, anchor, interrupted, sources, extra } => {
                    let (reply, anchor) = (reply.map(|i| i as usize), *anchor as usize);
                    let keep_copy = reply.is_some() && ctx.latest_copy == reply;
                    let meta = reply.map(|i| s.reply_meta_stamp(t, i));
                    let chip = reply.filter(|_| *sources && !*interrupted).and_then(|i| s.sources_of(t, i));
                    let favicons = (chip.is_some() && ctx.sources_icons).then(|| s.media_store().markdown.version());
                    let footer_ver = s.message_footer_version();
                    let footer_info = (footer_ver != 0).then(|| super::tail::turn_footer_info(t, reply.unwrap_or(anchor), true)).flatten();
                    let ids = (t.messages[anchor].id(), reply.map(|i| t.messages[i].id()));
                    let turn_media_ver = (!*interrupted && reply.is_some() && s.transcript_media())
                        .then(|| s.turn_media_stamp(t, reply.unwrap_or(anchor), ctx.media_cfg, ctx.detail));
                    let sealing = s.working_state().sealed_footer_id(&t.session, &self.key)
                        .map(|id| (id, s.extra_stamp(&t.session, &self.key)));
                    let draining = ids.1.is_some_and(|id| s.line_hold().is_draining(&t.session, id));
                    let turn = ctx.assistive.then(|| reply.map(|i| super::turn_of::message_turn(t, i))).flatten();
                    let ver = (
                        cx.base, ids,
                        ([*interrupted, *sources, keep_copy, draining], sealing, extra.to_bits(), turn),
                        s.copied_stamp(), (meta, chip), (favicons, footer_ver, footer_info, turn_media_ver),
                    );
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_FOOTER, ver);
                    if let Some(w) = cache && !ctx.assistive && sealing.is_none() && !draining {
                        s.store_cache(StoreRowArgs { t, r: self, proj, ctx, write: w, ver_hash, dep_end: stamp_cache::turn_dep_end(t, reply.unwrap_or(anchor)), hold_math: false });
                    }
                    let fa = SealedRowArgs { reply, anchor, interrupted: *interrupted, sources: *sources, keep_copy, extra: *extra };
                    return self.memo_row_hashed(p, shell, ver_hash, || s.wrap(self, s.sealed_row(p, t, &self.key, fa)));
                }
                RowContent::TurnTail { reply, anchor, detail: tail_detail } => {
                    let (reply, anchor) = (reply.map(|i| i as usize), *anchor as usize);
                    let ver_hash = s.turn_tail_ver_hash(&mc, reply, anchor, tail_detail);
                    return self.memo_row_hashed(p, shell, ver_hash, || s.build_wrapped_turn_tail(self, p, t, tail_detail, (reply, anchor)));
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
                        s.wrap(self, s.turn_diff_view_state(p, TurnDiffArgs { session: &t.session, id, from, files: &diff.files, pt: diff.pt }, state))
                    });
                }
                RowContent::TurnDivider(run) => {
                    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_TURN_DIVIDER, (cx.base, *run));
                    if let Some(w) = cache {
                        s.store_cache(StoreRowArgs { t, r: self, proj, ctx, write: w, ver_hash, dep_end: 0, hold_math: false });
                    }
                    return self.memo_row_hashed(p, shell, ver_hash, || s.wrap(self, s.interrupted_divider(p, *run)));
                }
                RowContent::ForkOrigin(run) => {
                    let source = s.fork_source(&t.session);
                    let ver = (cx.base, *run, s.can_open_session(), &source);
                    return self.memo_row(p, shell, stamp_cache::TAG_FORK_ORIGIN, ver, || s.wrap(self, s.fork_origin_view(p, source.as_ref(), *run)));
                }
                RowContent::Compaction { message, piece, run } => {
                    if let Message::Compaction(c) = &t.messages[*message as usize]
                        && c.status != model::CompactionStatus::Running
                    {
                        let stamp = s.compaction_memo_stamp(c, *piece, *run);
                        return self.memo_row(p, shell, stamp_cache::TAG_COMPACTION, (cx.base, stamp), || s.wrap(self, s.compaction_view(p, c, *piece, *run)));
                    }
                }
                RowContent::Notice { message, alongside, from, run, pt } => {
                    let meta = (*alongside, *from, *run, *pt);
                    if let Message::Notice(n) = &t.messages[*message as usize]
                        && let Some(ver_hash) = s.notice_memo_ver(t, ctx, cx.base, n, meta)
                    {
                        if let Some(w) = cache {
                            let dep_end = (*message as usize).max(alongside.map_or(0, |j| j as usize)).max(from.map_or(0, |j| j as usize)) + 1;
                            s.store_cache(StoreRowArgs { t, r: self, proj, ctx, write: w, ver_hash, dep_end, hold_math: false });
                        }
                        return self.memo_row_hashed(p, shell, ver_hash, || s.wrap(self, s.notice_el(self, p, t, n, meta)));
                    }
                }
                _ => {}
            }
        }
        let el = self.build_unmemoized_inner(s, p, t, proj, (fade, ctx.latest_copy));
        self.apply_shell(p, shell, el)
    }

    #[inline]
    pub(super) fn build_unmemoized<S: TimelineHost>(&self, s: &S, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, latest_copy: Option<usize>) -> El {
        s.enter_code_blocks(Some(&t.session), || self.build_unmemoized_inner(s, p, t, proj, (fade, latest_copy)))
    }

    #[inline(never)]
    fn build_unmemoized_inner(&self, s: &dyn ops::RowBuildOps, p: &Pal, t: &Transcript, proj: &Projection, (fade, latest_copy): (f32, Option<usize>)) -> El {
        ROW_BUILDS.set(ROW_BUILDS.get() + 1);
        let el = match &self.content {
            RowContent::Gap { height, divider } => return s.gap_el(*height, *divider),
            RowContent::User { message, above, below, top } => {
                return s.build_user_unmemoized(self, p, t, *message, pending::PromptLayout { above: *above, below: *below, top: *top });
            }
            RowContent::Pending { id, above, below, top } => {
                return s.build_pending_unmemoized(self, p, t, id, (pending::position(proj, id), pending::PromptLayout { above: *above, below: *below, top: *top }));
            }
            RowContent::Notice { message, alongside, from, run, pt } => match &t.messages[*message as usize] {
                Message::Notice(n) => s.notice_el(self, p, t, n, (*alongside, *from, *run, *pt)),
                _ => unreachable!(),
            },
            RowContent::PendingNotice(id, subagent, pt) => s.pending_notice_el(p, &t.session, &self.key, id, (*subagent, *pt)),
            RowContent::Error { message, pt, .. } => {
                let latest = is_latest_error(proj, *message);
                match &t.messages[*message] {
                    Message::Assistant(a) => s.turn_error(p, &t.session, a, latest).pt(*pt),
                    Message::Notice(n) => s.step_error(p, &t.session, n.idle_error(), "", n.idle_created_ms(), latest).pt(*pt),
                    _ => unreachable!(),
                }
            }
            RowContent::Compaction { message, piece, run } => match &t.messages[*message as usize] {
                Message::Compaction(c) => s.compaction_view(p, c, *piece, *run),
                _ => unreachable!(),
            },
            RowContent::PendingFooter => s.pending_footer_row(p, parts::pending_tail(proj)),
            RowContent::CompactionQueued(run) => s.compaction_queued(p, *run),
            RowContent::TurnDivider(run) => s.interrupted_divider(p, *run),
            RowContent::ForkOrigin(run) => {
                let source = s.fork_source(&t.session);
                s.fork_origin_view(p, source.as_ref(), *run)
            }
            RowContent::TurnDiff { from, detail: diff } => {
                s.turn_diff_view(p, TurnDiffArgs { session: &t.session, id: t.messages[diff.idle as usize].id(), from, files: &diff.files, pt: diff.pt })
            }
            RowContent::TurnTail { reply, anchor, detail: tail } => {
                return s.build_wrapped_turn_tail(self, p, t, tail, (reply.map(|i| i as usize), *anchor as usize));
            }
            RowContent::TurnFooter { reply, anchor, interrupted, sources, extra } => {
                let reply = reply.map(|i| i as usize);
                s.sealed_row(p, t, &self.key, SealedRowArgs { reply, anchor: *anchor as usize, interrupted: *interrupted, sources: *sources, keep_copy: reply.is_some() && latest_copy == reply, extra: *extra })
            }
            RowContent::UserImages { id, pt } => build_user_images(s, p, t, proj, id, *pt),
            RowContent::ToolImages { start, end, tools } => {
                s.tool_images(p, tool_images_slice(t, proj, *start, *end), tools)
            }
            RowContent::TurnText { message, part, live, pt, .. } => {
                return s.build_turn_text_unmemoized(self, p, t, proj, fade, (*message, *part, *live, *pt));
            }
            RowContent::Turn { start, end, pt, detail: row } => {
                return s.build_turn_unmemoized(self, p, t, proj, fade, (turn::TurnSpan { start: *start, end: *end, pt: *pt }, row));
            }
        };
        s.wrap(self, el)
    }
}

type NoticeMeta = (Option<u32>, Option<u32>, crate::compaction::Run, f32);

struct BuildWithArgs<'a> { t: &'a Transcript, proj: &'a Projection, ctx: &'a TimelineRowCtx, shell: Option<RowShell<'a>>, cache: Option<CacheWrite> }
struct MemoCall<'a> { spec: &'a RowSpec, t: &'a Transcript, proj: &'a Projection, ctx: &'a TimelineRowCtx, cx: &'a RowMemoContext<'a>, shell: Option<RowShell<'a>>, cache: Option<CacheWrite> }
struct StoreRowArgs<'a> { t: &'a Transcript, r: &'a RowSpec, proj: &'a Projection, ctx: &'a TimelineRowCtx, write: CacheWrite, ver_hash: u64, dep_end: usize, hold_math: bool }
struct WrappedUserArgs<'a> { spec: &'a RowSpec, session: &'a str, id: &'a str, text: &'a str, run: super::Place, turn: (usize, usize), more: bool }
struct SealedRowArgs { reply: Option<usize>, anchor: usize, interrupted: bool, sources: bool, keep_copy: bool, extra: f32 }
struct TurnDiffArgs<'a> { session: &'a str, id: &'a str, from: &'a str, files: &'a [String], pt: f32 }

mod ops {
    use opencode_kit::model::{Assistant, Compaction, Inbox, Message, Notice, ProseText, StepError, Transcript};
    use rune::{El, col};
    use super::{
        MemoCall, NoticeMeta, Projection, RowSpec, SealedRowArgs, StoreRowArgs, TimelineRowCtx,
        TurnDiffArgs, WrappedUserArgs, attachments, hold_math_if, interrupted_divider,
        notice_memo_ver, parts, pending, sealed_row, stamp_cache, turn, turn_tail,
    };
    use super::super::{ForkSource, PromptPosition, TurnRow, TurnTailDetail};
    use super::super::group_hash::BaseStamp;
    use crate::TimelineHost;
    use crate::compaction::{Beside, Piece, Run};
    use crate::detail::Detail;
    use crate::disclosure::Disclosures;
    use crate::images::MediaStore;
    use crate::line_reveal::Hold;
    use crate::palette::Pal;
    use crate::sources_chip::Chip;
    use crate::turn_diff::State;
    use crate::user_markdown::UserMarkdownScan;
    use crate::working::Working;

    pub(super) trait RowBuildOps: 'static {
        fn user_glow_or_menu(&self, id: &str) -> bool;
        fn user_mentions_hash(&self, id: &str, text: &ProseText) -> u64;
        fn expanded(&self) -> &Disclosures;
        fn viewport_for_prose(&self, session: &str, text: &ProseText, scan: UserMarkdownScan) -> f32;
        fn memo_aux_prose(&self, session: &str, key: &str, text: &ProseText, scan: UserMarkdownScan) -> u64;
        fn hold_math_if(&self, has_math: bool);
        fn user_status_version(&self, id: &str) -> u64;
        fn footer_stamp(&self, t: &Transcript, id: &str) -> u64;
        fn store_cache(&self, a: StoreRowArgs<'_>);
        fn build_wrapped_user(&self, p: &Pal, a: WrappedUserArgs<'_>) -> El;
        fn gap_height(&self, height: f32, divider: Option<Beside>) -> f32;
        fn gap_el(&self, height: f32, divider: Option<Beside>) -> El;
        fn host_version(&self, spec: &RowSpec, session: &str) -> u64;
        fn memo_turn_text(&self, p: &Pal, mc: &MemoCall<'_>, info: (usize, usize, bool, f32)) -> Option<El>;
        fn memo_turn(&self, p: &Pal, mc: &MemoCall<'_>, span: turn::TurnSpan, row: &TurnRow) -> Option<El>;
        fn memo_user(&self, p: &Pal, mc: &MemoCall<'_>, message: usize, layout: pending::PromptLayout) -> Option<El>;
        fn memo_pending(&self, p: &Pal, mc: &MemoCall<'_>, id: &str, layout: pending::PromptLayout, pos: PromptPosition) -> Option<El>;
        fn memo_pending_footer(&self, p: &Pal, mc: &MemoCall<'_>, id: Option<&str>) -> El;
        fn reply_meta_stamp(&self, t: &Transcript, i: usize) -> u64;
        fn sources_of(&self, t: &Transcript, i: usize) -> Option<Chip>;
        fn media_store(&self) -> &MediaStore;
        fn message_footer_version(&self) -> u64;
        fn transcript_media(&self) -> bool;
        fn turn_media_stamp(&self, t: &Transcript, idx: usize, media_cfg: u64, detail: Detail) -> u64;
        fn clock(&self) -> f64;
        fn knobs(&self) -> &rune_knobs::Knobs;
        fn working_state(&self) -> &Working;
        fn extra_stamp(&self, session: &str, key: &str) -> u64;
        fn line_hold(&self) -> &Hold;
        fn copied_stamp(&self) -> u64;
        fn sealed_row(&self, p: &Pal, t: &Transcript, key: &str, a: SealedRowArgs) -> El;
        fn wrap(&self, spec: &RowSpec, el: El) -> El;
        fn turn_tail_ver_hash(&self, mc: &MemoCall<'_>, reply: Option<usize>, anchor: usize, d: &TurnTailDetail) -> u64;
        fn build_wrapped_turn_tail(&self, spec: &RowSpec, p: &Pal, t: &Transcript, d: &TurnTailDetail, idx: (Option<usize>, usize)) -> El;
        fn turn_diff(&self, session: &str, from: &str) -> State<'_>;
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn turn_diff_view_state(&self, p: &Pal, a: TurnDiffArgs<'_>, state: State<'_>) -> El;
        fn turn_diff_view(&self, p: &Pal, a: TurnDiffArgs<'_>) -> El;
        fn interrupted_divider(&self, p: &Pal, run: Run) -> El;
        fn fork_source(&self, session: &str) -> Option<ForkSource>;
        fn can_open_session(&self) -> bool;
        fn fork_origin_view(&self, p: &Pal, source: Option<&ForkSource>, run: Run) -> El;
        fn compaction_memo_stamp(&self, c: &Compaction, piece: Piece, run: Run) -> u64;
        fn compaction_view(&self, p: &Pal, c: &Compaction, piece: Piece, run: Run) -> El;
        fn compaction_queued(&self, p: &Pal, run: Run) -> El;
        fn notice_memo_ver(&self, t: &Transcript, ctx: &TimelineRowCtx, base: BaseStamp<'_>, n: &Notice, meta: NoticeMeta) -> Option<u64>;
        fn notice_el(&self, spec: &RowSpec, p: &Pal, t: &Transcript, n: &Notice, meta: NoticeMeta) -> El;
        fn build_user_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, msg: usize, layout: pending::PromptLayout) -> El;
        fn build_pending_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, id: &str, lp: (PromptPosition, pending::PromptLayout)) -> El;
        fn pending_notice_el(&self, p: &Pal, session: &str, key: &str, id: &str, opts: (bool, f32)) -> El;
        fn turn_error(&self, p: &Pal, session: &str, a: &Assistant, latest: bool) -> El;
        fn step_error(&self, p: &Pal, session: &str, err: Option<&StepError>, fallback: &str, ms: i64, latest: bool) -> El;
        fn pending_footer_row(&self, p: &Pal, id: Option<&str>) -> El;
        fn attachments_view(&self, p: &Pal, id: &str) -> Option<El>;
        fn inbox_for(&self, session: &str) -> Option<&Inbox>;
        fn user_status(&self, p: &Pal, id: &str) -> Option<El>;
        fn tool_images(&self, p: &Pal, messages: &[Message], tools: &[String]) -> El;
        fn build_turn_text_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, info: (usize, usize, bool, f32)) -> El;
        fn build_turn_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, sr: (turn::TurnSpan, &TurnRow)) -> El;
    }

    const _: Option<&dyn RowBuildOps> = None;

    impl<S: TimelineHost> RowBuildOps for S {
        fn user_glow_or_menu(&self, id: &str) -> bool { <S as TimelineHost>::user_glow_at(self, id).is_some() || <S as TimelineHost>::user_menu_open_on(self, id) }
        fn user_mentions_hash(&self, id: &str, text: &ProseText) -> u64 { stamp_cache::user_mentions_hash(self, id, text) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn viewport_for_prose(&self, session: &str, text: &ProseText, scan: UserMarkdownScan) -> f32 { crate::fold::viewport_for_prose(self, session, text, scan) }
        fn memo_aux_prose(&self, session: &str, key: &str, text: &ProseText, scan: UserMarkdownScan) -> u64 { crate::user_markdown::memo_aux_prose(self, session, key, text, scan) }
        fn hold_math_if(&self, has_math: bool) { hold_math_if(self, has_math); }
        fn user_status_version(&self, id: &str) -> u64 { <S as TimelineHost>::user_status_version(self, id) }
        fn footer_stamp(&self, t: &Transcript, id: &str) -> u64 { parts::footer_stamp(self, t, id) }
        fn store_cache(&self, a: StoreRowArgs<'_>) { stamp_cache::store(self, a.t, a.r, a.proj, a.ctx, a.write, a.ver_hash, a.dep_end, a.hold_math, false, None, Box::new([])); }
        fn build_wrapped_user(&self, p: &Pal, a: WrappedUserArgs<'_>) -> El {
            a.spec.wrap_turn(self, a.turn, a.more, a.text, super::super::user_bubble(self, p, a.session, a.id, a.text, a.run, 0.0, PromptPosition::Delivered, None))
        }
        fn gap_height(&self, height: f32, divider: Option<Beside>) -> f32 { RowSpec::gap_height(self, height, divider) }
        fn gap_el(&self, height: f32, divider: Option<Beside>) -> El { RowSpec::gap_el(self, height, divider) }
        fn host_version(&self, spec: &RowSpec, session: &str) -> u64 { spec.host_version(self, session) }
        fn memo_turn_text(&self, p: &Pal, mc: &MemoCall<'_>, info: (usize, usize, bool, f32)) -> Option<El> { mc.spec.memo_turn_text_row(self, p, mc.t, mc.proj, mc.ctx, mc.cx, mc.shell, mc.cache, info) }
        fn memo_turn(&self, p: &Pal, mc: &MemoCall<'_>, span: turn::TurnSpan, row: &TurnRow) -> Option<El> { mc.spec.memo_turn_row(self, p, mc.t, mc.proj, mc.ctx, mc.cx, mc.shell, mc.cache, span, row) }
        fn memo_user(&self, p: &Pal, mc: &MemoCall<'_>, message: usize, layout: pending::PromptLayout) -> Option<El> { mc.spec.memo_user_row(self, p, mc.t, mc.proj, mc.ctx, mc.cx, mc.shell, mc.cache, (message, layout)) }
        fn memo_pending(&self, p: &Pal, mc: &MemoCall<'_>, id: &str, layout: pending::PromptLayout, pos: PromptPosition) -> Option<El> { mc.spec.memo_pending_row(self, p, mc.t, mc.ctx, mc.cx, mc.shell, (id, layout, pos)) }
        fn memo_pending_footer(&self, p: &Pal, mc: &MemoCall<'_>, id: Option<&str>) -> El { mc.spec.memo_pending_footer_row(self, p, mc.ctx, mc.cx, mc.shell, id) }
        fn reply_meta_stamp(&self, t: &Transcript, i: usize) -> u64 { parts::reply_meta_stamp(self, t, i) }
        fn sources_of(&self, t: &Transcript, i: usize) -> Option<Chip> { parts::sources_of(self, t, i) }
        fn media_store(&self) -> &MediaStore { <S as TimelineHost>::media_store(self) }
        fn message_footer_version(&self) -> u64 { <S as TimelineHost>::message_footer_version(self) }
        fn transcript_media(&self) -> bool { <S as TimelineHost>::transcript_media(self) }
        fn turn_media_stamp(&self, t: &Transcript, idx: usize, media_cfg: u64, detail: Detail) -> u64 { crate::media::turn::turn_media_stamp(self, t, idx, media_cfg, detail) }
        fn clock(&self) -> f64 { <S as TimelineHost>::clock(self) }
        fn knobs(&self) -> &rune_knobs::Knobs { <S as TimelineHost>::knobs(self) }
        fn working_state(&self) -> &Working { <S as TimelineHost>::working_state(self) }
        fn extra_stamp(&self, session: &str, key: &str) -> u64 { super::super::tail::extra_stamp(self, session, key) }
        fn line_hold(&self) -> &Hold { <S as TimelineHost>::line_hold(self) }
        fn copied_stamp(&self) -> u64 { crate::copied::stamp(self) }
        fn sealed_row(&self, p: &Pal, t: &Transcript, key: &str, a: SealedRowArgs) -> El { sealed_row(self, p, t, key, a.reply, a.anchor, a.interrupted, a.sources, a.keep_copy, a.extra) }
        fn wrap(&self, spec: &RowSpec, el: El) -> El { spec.wrap(self, el) }
        fn turn_tail_ver_hash(&self, mc: &MemoCall<'_>, reply: Option<usize>, anchor: usize, d: &TurnTailDetail) -> u64 { stamp_cache::turn_tail_ver_hash(self, mc.t, mc.ctx, mc.cx.base, &mc.spec.key, reply, anchor, d) }
        fn build_wrapped_turn_tail(&self, spec: &RowSpec, p: &Pal, t: &Transcript, d: &TurnTailDetail, (reply, anchor): (Option<usize>, usize)) -> El {
            let (el, fold) = turn_tail(self, p, t, &spec.key, d, reply, anchor);
            spec.wrap_tail(self, el, fold)
        }
        fn turn_diff(&self, session: &str, from: &str) -> State<'_> { <S as TimelineHost>::turn_diff(self, session, from) }
        fn session_directory(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_directory(self, session) }
        fn turn_diff_view_state(&self, p: &Pal, a: TurnDiffArgs<'_>, state: State<'_>) -> El { crate::turn_diff::view_state(self, p, a.session, a.id, a.from, a.files, a.pt, state) }
        fn turn_diff_view(&self, p: &Pal, a: TurnDiffArgs<'_>) -> El { crate::turn_diff::view(self, p, a.session, a.id, a.from, a.files, a.pt) }
        fn interrupted_divider(&self, p: &Pal, run: Run) -> El { interrupted_divider(self, p, run) }
        fn fork_source(&self, session: &str) -> Option<ForkSource> { <S as TimelineHost>::fork_source(self, session) }
        fn can_open_session(&self) -> bool { <S as TimelineHost>::can_open_session(self) }
        fn fork_origin_view(&self, p: &Pal, source: Option<&ForkSource>, run: Run) -> El { super::super::fork_origin::view(self, p, source, run) }
        fn compaction_memo_stamp(&self, c: &Compaction, piece: Piece, run: Run) -> u64 { crate::compaction::memo_stamp(self, c, piece, run) }
        fn compaction_view(&self, p: &Pal, c: &Compaction, piece: Piece, run: Run) -> El { crate::compaction::view(self, p, c, piece, run) }
        fn compaction_queued(&self, p: &Pal, run: Run) -> El { crate::compaction::queued(self, p, run) }
        fn notice_memo_ver(&self, t: &Transcript, ctx: &TimelineRowCtx, base: BaseStamp<'_>, n: &Notice, meta: NoticeMeta) -> Option<u64> { notice_memo_ver(self, t, ctx, base, n, meta) }
        fn notice_el(&self, spec: &RowSpec, p: &Pal, t: &Transcript, n: &Notice, meta: NoticeMeta) -> El { spec.notice_el(self, p, t, n, meta) }
        fn build_user_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, msg: usize, layout: pending::PromptLayout) -> El { spec.build_user_unmemoized(self, p, t, msg, layout) }
        fn build_pending_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, id: &str, (pos, layout): (PromptPosition, pending::PromptLayout)) -> El { spec.build_pending_unmemoized(self, p, t, id, pos, layout) }
        fn pending_notice_el(&self, p: &Pal, session: &str, key: &str, id: &str, (subagent, pt): (bool, f32)) -> El {
            match <S as TimelineHost>::inbox_for(self, session).and_then(|i| i.waiting_notices().find(|n| n.id.as_str() == id)) {
                Some(n) if subagent => crate::turns::subagent_row(self, p, session, &crate::turns::Step::Notice(n), 0).pt(pt),
                Some(n) => col().w_full().pt(pt).child(crate::turn_errors::notice_in_row(self, p, key, n, None, None, Run::default())),
                None => col(),
            }
        }
        fn turn_error(&self, p: &Pal, session: &str, a: &Assistant, latest: bool) -> El {
            let body = crate::turn_errors::error(self, p, a);
            if !latest { return body; }
            crate::turn_errors::with_retry::<S>(p, session, <S as TimelineHost>::turn_retry_state(self, session), a.failure(), a.completed.unwrap_or(a.created), body)
        }
        fn step_error(&self, p: &Pal, session: &str, err: Option<&StepError>, fallback: &str, ms: i64, latest: bool) -> El {
            let body = crate::turn_errors::step_error(self, p, err, fallback, ms);
            if !latest { return body; }
            crate::turn_errors::with_retry::<S>(p, session, <S as TimelineHost>::turn_retry_state(self, session), err, ms, body)
        }
        fn pending_footer_row(&self, p: &Pal, id: Option<&str>) -> El { parts::pending_footer_row(self, p, id) }
        fn attachments_view(&self, p: &Pal, id: &str) -> Option<El> { attachments::view(self, p, id) }
        fn inbox_for(&self, session: &str) -> Option<&Inbox> { <S as TimelineHost>::inbox_for(self, session) }
        fn user_status(&self, p: &Pal, id: &str) -> Option<El> { <S as TimelineHost>::user_status(self, p, id) }
        fn tool_images(&self, p: &Pal, messages: &[Message], tools: &[String]) -> El { attachments::tool_images(self, p, messages, tools) }
        fn build_turn_text_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, info: (usize, usize, bool, f32)) -> El { spec.build_turn_text_unmemoized(self, p, t, proj, fade, info) }
        fn build_turn_unmemoized(&self, spec: &RowSpec, p: &Pal, t: &Transcript, proj: &Projection, fade: f32, (span, row): (turn::TurnSpan, &TurnRow)) -> El { spec.build_turn_unmemoized(self, p, t, proj, fade, span, row) }
    }
}
