//! Per-row structural signature and turn-tail memo hash helpers for [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;

use opencode_kit::model::{Message, Transcript};

use super::super::group_hash::BaseStamp;
use super::super::{Projection, RowContent, RowSpec, TurnRowKind};
use super::{
    TAG_CALLS, TAG_EVENTS, TAG_GROUP, TAG_QUESTION, TAG_THOUGHT, TAG_TURN_FOOTER, TAG_TURN_TEXT,
    TAG_USER, TimelineRowCtx, inner,
};
use crate::TimelineHost;
use crate::turns::Step;

/// Computes the fast per-row structural signature for settled-row cache validation.
/// Returns `None` for row kinds that bypass the settled cache (live rows, subagents, diffs, etc.).
pub(in super::super) fn spec_sig<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    r: &RowSpec,
    proj: &Projection,
    ctx: &TimelineRowCtx,
) -> Option<u64> {
    let mut h = DefaultHasher::new();
    // Other rows still validate the full host fingerprint. Its changes are local
    // misses, not a wholesale eviction of unrelated settled groups.
    if !matches!(&r.content, RowContent::Turn { detail, .. } if matches!(detail.kind, TurnRowKind::Group { .. }))
    {
        ctx.dynamic_hash.hash(&mut h);
    }
    match &r.content {
        RowContent::TurnText {
            message,
            part,
            live: false,
            pt,
        } => {
            if super::super::row_height::is_turn_text_settling(s, &t.session, &r.key) {
                return None;
            }
            let Message::Assistant(a) = t.messages.get(*message)? else {
                return None;
            };
            let part_gen: NonZeroU64 = a.part_gen(*part)?;
            let hold = s.line_hold();
            if !hold.is_empty() && hold.paced(&t.session, &a.id, *part).is_some() {
                return None;
            }
            (
                TAG_TURN_TEXT,
                *message,
                *part,
                pt.to_bits(),
                part_gen,
                ctx.last_text_part == Some((*message, *part)),
                s.expanded().stamp(&r.key),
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
            let Message::User { id, .. } = t.messages.get(*message)? else {
                return None;
            };
            if s.user_glow_at(id).is_some()
                || s.user_menu_open_on(id)
                || !opencode_kit::mention::user_mentions(id).is_empty()
            {
                return None;
            }
            let expanded = s.expanded();
            let p_state = expanded
                .get_prefixed(crate::fold::KEY_PREFIX, id)
                .map(|d| std::mem::discriminant(&d));
            (
                TAG_USER,
                *message,
                *above,
                *below,
                top.to_bits(),
                s.user_status_version(id),
                p_state,
                expanded.stamp_parts("quote-open:", id, ":"),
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
            match &row.kind {
                TurnRowKind::Group {
                    after_changes,
                    group,
                    ..
                } if !group.is_empty() && !(ctx.tiles() && r.disclosure().contains(":events:")) => {
                    let disc = r.disclosure();
                    if s.expanded().is_settling_tail(&disc) {
                        return None;
                    }
                    let open = crate::disclosure::is_open(
                        s,
                        &disc,
                        disc.starts_with("r-")
                            && ctx.detail.expanded(crate::detail::Category::Thinking),
                    );
                    let shutting = !open && crate::disclosure::is_shutting(s, &disc);
                    let hdr_stamp = s
                        .ends()
                        .recall
                        .marks(&t.session)
                        .group_header_stamp(&disc, open || shutting);
                    (
                        TAG_GROUP,
                        *start,
                        pt.to_bits(),
                        *after_changes,
                        group.digest,
                        &disc,
                        [open, shutting],
                        hdr_stamp,
                        s.expanded().opening_tail_skip(&disc),
                        s.expanded().opening_tail_until(&disc).map(f64::to_bits),
                    )
                        .hash(&mut h);
                }
                TurnRowKind::Thought { thinking, group } if !group.is_empty() => {
                    let default_open = ctx.detail.expanded(crate::detail::Category::Thinking);
                    let (open, shutting) = if s.expanded().none_touched() {
                        (default_open, false)
                    } else {
                        let first = group[0];
                        let hi = (*start + first.entry as usize + 1).min(t.messages.len());
                        let Some(Step::Thought { msg, index, .. }) =
                            first.step(t.messages.get(*start..hi)?, ctx.script_diffs)
                        else {
                            return None;
                        };
                        let rkey = format!("r-{msg}-{index}");
                        let o = crate::disclosure::is_open(s, &rkey, default_open);
                        (o, !o && crate::disclosure::is_shutting(s, &rkey))
                    };
                    (
                        TAG_THOUGHT,
                        *start,
                        pt.to_bits(),
                        *thinking,
                        group.as_ref(),
                        [open, shutting],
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
                        (
                            super::super::row_height::exact_col_w(s),
                            rune::text::font_epoch(),
                        )
                    });
                    (
                        TAG_CALLS,
                        *start,
                        pt.to_bits(),
                        *kind,
                        *after_changes,
                        *script_loc,
                        group.as_ref(),
                        files_geom,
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
                    let expanded = s.expanded();
                    (
                        TAG_QUESTION,
                        *start,
                        pt.to_bits(),
                        *loc,
                        expanded.open_and_shutting_prefixed("question-", id, true),
                        expanded.stamp_parts("tool:", id, ""),
                    )
                        .hash(&mut h);
                }
                TurnRowKind::Events { group } if !ctx.tiles() && !group.is_empty() => {
                    let open = s.expanded().contains(&r.key);
                    let shutting = !open && crate::disclosure::is_shutting(s, &r.key);
                    (
                        TAG_EVENTS,
                        *start,
                        pt.to_bits(),
                        group.as_ref(),
                        [open, shutting],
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
            let keep_copy = reply.is_some() && ctx.latest_copy == reply.map(|i| i as usize);
            if reply.is_some_and(|i| {
                s.line_hold()
                    .is_draining(&t.session, t.messages[i as usize].id())
            }) {
                return None;
            }
            if s.working_state()
                .sealed_footer(&t.session, &r.key)
                .is_some()
            {
                return None;
            }
            (
                TAG_TURN_FOOTER,
                *reply,
                *anchor,
                *interrupted,
                *sources,
                keep_copy,
                extra.to_bits(),
            )
                .hash(&mut h);
            if let Some(ri) = reply.map(|i| i as usize) {
                s.now_minute_ms().hash(&mut h);
                let (started, model) = inner::footer_reply_model(t, ri, ctx.narrow);
                started.hash(&mut h);
                if !ctx.narrow {
                    if let Some(m) = model {
                        (true, s.model_name(m), &m.variant).hash(&mut h);
                    } else {
                        false.hash(&mut h);
                    }
                }
            }
        }
        _ => return None,
    }
    Some(h.finish())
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
