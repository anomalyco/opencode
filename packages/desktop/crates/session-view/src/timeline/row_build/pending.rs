//! Memoized and unmemoized row builders for delivered user prompts (`RowContent::User`) and
//! undelivered steers (`RowContent::Pending`, `RowContent::PendingFooter`).

use opencode_kit::model::{self, Message, Transcript};
use rune::{El, col};

use super::RowShell;
use super::super::group_hash::RowMemoContext;
use super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::{Place, Projection, PromptPosition, RowSpec, parts, turn_of, user_bubble};
use crate::TimelineHost;
use crate::palette::Pal;

#[derive(Clone, Copy)]
pub(super) struct PromptLayout {
    pub(super) above: bool,
    pub(super) below: bool,
    pub(super) top: f32,
}

pub(super) fn position(proj: &Projection, id: &str) -> PromptPosition {
    if parts::pending_tail(proj) == Some(id) { PromptPosition::PendingTail } else { PromptPosition::Pending }
}

struct MemoPromptFold {
    fold: crate::fold::Fold,
    clearance: u32,
    flags: [bool; 6],
    quotes_spring: (u64, Option<[u32; 2]>),
}

fn prompt_viewport<S: TimelineHost>(
    s: &S,
    session: &str,
    id: &str,
    body: &str,
    fold_user: bool,
    defer_badges: bool,
) -> f32 {
    if !fold_user {
        return crate::fold::default_viewport();
    }
    let scan = crate::user_markdown::scan_str(body);
    if defer_badges
        && !scan.is_active()
        && (!opencode_kit::mention::user_mentions(id).is_empty() || body.contains("ses_"))
    {
        0.0 // deferred to `user_bubble` against badge-expanded `shown`
    } else if crate::fold::needs_viewport_scan(scan, body.len()) {
        crate::fold::viewport_for_scan(s, session, body, scan)
    } else {
        crate::fold::default_viewport()
    }
}

fn memo_prompt_fold_with<S: TimelineHost>(
    s: &S,
    ctx: &TimelineRowCtx,
    session: &str,
    id: &str,
    len: usize,
    scan: crate::user_markdown::UserMarkdownScan,
    resolve_vp: impl FnOnce() -> f32,
) -> (MemoPromptFold, bool) {
    let expanded = s.expanded();
    let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
    let prompt_present = prompt_state.is_some();
    let open = prompt_state == Some(crate::disclosure::Disclosure::Open);
    let shutting = matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
    let fold_user = ctx.fold_user;
    let past = fold_user && open && crate::fold::is_past(session, id);
    let needs_vp = fold_user && crate::fold::needs_viewport_scan(scan, len);
    let viewport = if needs_vp {
        resolve_vp()
    } else {
        crate::fold::default_viewport()
    };
    let quotes = expanded.stamp_parts("quote-open:", id, ":");
    let fold_spring = (fold_user || prompt_present || quotes != 0).then_some([ctx.fold[1], ctx.fold_bounce_bits]);
    (
        MemoPromptFold {
            fold: crate::fold::Fold { viewport, past },
            clearance: if fold_user && (open || shutting) { crate::jump::prompt_clearance(s, session).to_bits() } else { 0 },
            flags: [past, fold_user, prompt_present, open, shutting, ctx.springing],
            quotes_spring: (quotes, fold_spring),
        },
        needs_vp,
    )
}

fn unmemoized_prompt_fold<S: TimelineHost>(s: &S, session: &str, id: &str, body: &str) -> crate::fold::Fold {
    let fold_user = s.fold_user_messages();
    let past = fold_user
        && s.expanded().contains(&crate::fold::key(id))
        && crate::fold::is_past(session, id);
    let viewport = prompt_viewport(s, session, id, body, fold_user, true);
    crate::fold::Fold { viewport, past }
}

fn can_memo_prompt<S: TimelineHost>(s: &S, id: &str, text: &str) -> bool {
    !s.user_menu_open_on(id)
        && model::user_comments(id).is_empty()
        && opencode_kit::mention::user_mentions(id).is_empty()
        && !text.contains("ses_")
}

fn prompt_md_aux_prose<S: TimelineHost>(
    s: &S,
    session: &str,
    row_key: &str,
    text: &model::ProseText,
    scan: crate::user_markdown::UserMarkdownScan,
) -> (u64, bool) {
    let md_aux = crate::user_markdown::memo_aux_prose(s, session, row_key, text, scan);
    let has_math = md_aux != 0 && scan.has_math();
    super::hold_math_if(s, has_math);
    (md_aux, has_math)
}

fn prompt_md_aux_scan<S: TimelineHost>(
    s: &S,
    session: &str,
    row_key: &str,
    text: &str,
    scan: crate::user_markdown::UserMarkdownScan,
) -> (u64, bool) {
    let md_aux = crate::user_markdown::memo_aux_scan(s, session, row_key, text, scan);
    let has_math = md_aux != 0 && scan.has_math();
    super::hold_math_if(s, has_math);
    (md_aux, has_math)
}

impl RowSpec {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn memo_user_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        proj: &Projection,
        ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>,
        shell: Option<RowShell<'_>>,
        cache: Option<CacheWrite>,
        (message, layout): (usize, PromptLayout),
    ) -> Option<El> {
        let PromptLayout { above, below, top } = layout;
        let Message::User { id, text, .. } = &t.messages[message] else {
            return None;
        };
        if s.user_glow_at(id).is_some()
            || s.user_menu_open_on(id)
            || !model::user_comments(id).is_empty()
            || !opencode_kit::mention::user_mentions(id).is_empty()
            || text.may_have_session_id()
        {
            return None;
        }
        let scan = crate::user_markdown::scan_prose(text);
        let (pf, needs_vp) = memo_prompt_fold_with(
            s,
            ctx,
            &t.session,
            id,
            text.len(),
            scan,
            || crate::fold::viewport_for_prose(s, &t.session, text, scan),
        );
        let (md_aux, has_math) = prompt_md_aux_prose(s, &t.session, &self.key, text, scan);
        let (turn, more) = if ctx.assistive {
            (turn_of(t, message), ctx.has_more_above)
        } else {
            ((0, 0), false)
        };
        let ver = (
            cx.base,
            id.as_str(),
            text,
            ([above, below, ctx.smooth_timeline, ctx.assistive], pf.flags),
            pf.quotes_spring,
            [pf.fold.viewport.to_bits(), top.to_bits(), pf.clearance],
            (s.user_status_version(id), md_aux),
            (turn, more),
        );
        let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_USER, ver);
        if let Some(w) = cache && !ctx.assistive && !pf.flags[3] && !pf.flags[4] && !needs_vp {
            stamp_cache::store(s, t, self, proj, ctx, w, ver_hash, message + 1, has_math, false, None, Box::new([]));
        }
        Some(self.memo_row_hashed(p, shell, ver_hash, || {
            let text_cow = text.as_cow();
            let run = Place { above, below, top, fold: pf.fold };
            self.wrap_turn(s, turn, more, &text_cow, user_bubble(s, p, &t.session, id, &text_cow, run, 0.0, PromptPosition::Delivered, None))
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn memo_pending_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>,
        shell: Option<RowShell<'_>>,
        (id, layout, position): (&str, PromptLayout, PromptPosition),
    ) -> Option<El> {
        let PromptLayout { above, below, top } = layout;
        let item = s.inbox_for(&t.session).and_then(|i| i.items.iter().find(|i| i.id == id))?;
        let label = s.pending_steer_label(item);
        if !can_memo_prompt(s, id, &label) {
            return None;
        }
        let scan = crate::user_markdown::scan_str(&label);
        let (pf, _) = memo_prompt_fold_with(
            s,
            ctx,
            &t.session,
            id,
            label.len(),
            scan,
            || crate::fold::viewport_for_scan(s, &t.session, &label, scan),
        );
        let (md_aux, _) = prompt_md_aux_scan(s, &t.session, &self.key, &label, scan);
        let ver = (
            cx.base,
            id,
            label.as_str(),
            position,
            ([above, below, ctx.smooth_timeline], pf.flags),
            pf.quotes_spring,
            [pf.fold.viewport.to_bits(), top.to_bits(), pf.clearance],
            ((position != PromptPosition::PendingTail).then(|| s.user_status_version(id)), md_aux),
        );
        Some(self.memo_row(p, shell, stamp_cache::TAG_PENDING, ver, || {
            let run = Place { above, below, top, fold: pf.fold };
            self.wrap(s, user_bubble(s, p, &t.session, id, &label, run, 0.0, position, None))
        }))
    }

    pub(super) fn memo_pending_footer_row<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        ctx: &TimelineRowCtx,
        cx: &RowMemoContext<'_>,
        shell: Option<RowShell<'_>>,
        id: Option<&str>,
    ) -> El {
        let ver = (cx.base, ctx.reduced_motion, ctx.smooth_timeline, id.map(|id| (id, s.user_status_version(id))));
        self.memo_row(p, shell, stamp_cache::TAG_PENDING_FOOTER, ver, || self.wrap(s, parts::pending_footer_row(s, p, id)))
    }

    pub(super) fn build_user_unmemoized<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        message: usize,
        layout: PromptLayout,
    ) -> El {
        let PromptLayout { above, below, top } = layout;
        let Message::User { id, text, .. } = &t.messages[message] else {
            unreachable!()
        };
        let text_cow = text.as_cow();
        let glow = s.user_glow_at(id).map_or(0.0, |at| crate::knobs::glow(s.knobs(), s.clock() - at));
        let fold = unmemoized_prompt_fold(s, &t.session, id, &text_cow);
        let run = Place { above, below, top, fold };
        let bubble = user_bubble(
            s,
            p,
            &t.session,
            id,
            &text_cow,
            run,
            glow,
            PromptPosition::Delivered,
            crate::user_parts::quotes_on_message(s, p, &t.session, id, &text_cow, false),
        );
        if !s.assistive() {
            return self.wrap(s, bubble);
        }
        self.wrap_turn(s, turn_of(t, message), s.more_above(&t.session), &text_cow, bubble)
    }

    pub(super) fn build_pending_unmemoized<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        id: &str,
        position: PromptPosition,
        layout: PromptLayout,
    ) -> El {
        let PromptLayout { above, below, top } = layout;
        let item = s.inbox_for(&t.session).and_then(|i| i.items.iter().find(|i| i.id == id));
        let el = match item {
            Some(item) => {
                let cards = crate::user_parts::quotes_on_message(s, p, &t.session, id, &item.text, true);
                let label = if cards.is_some() { item.text.clone() } else { s.pending_steer_label(item) };
                let fold = unmemoized_prompt_fold(s, &t.session, id, &label);
                let run = Place { above, below, top, fold };
                user_bubble(s, p, &t.session, id, &label, run, 0.0, position, cards)
            }
            None => col(),
        };
        self.wrap(s, el)
    }
}
