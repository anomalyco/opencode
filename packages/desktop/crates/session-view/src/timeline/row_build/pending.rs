//! Memoized and unmemoized row builders for delivered user prompts (`RowContent::User`) and
//! undelivered steers (`RowContent::Pending`, `RowContent::PendingFooter`).

use opencode_kit::model::{self, Message, Transcript};
use rune::{El, col};

use super::RowShell;
use super::super::group_hash::RowMemoContext;
use super::super::stamp_cache::{self, CacheWrite, TimelineRowCtx};
use super::super::{Place, Projection, PromptPosition, RowSpec, parts, turn_of};
use crate::TimelineHost;
use crate::disclosure::Disclosures;
use crate::palette::Pal;
use crate::user_markdown::UserMarkdownScan;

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
    flags: [bool; 5],
    quotes_spring: (u64, Option<[u32; 2]>),
}

struct UserMemoCall<'a> {
    spec: &'a RowSpec,
    t: &'a Transcript,
    proj: &'a Projection,
    ctx: &'a TimelineRowCtx,
    cx: RowMemoContext<'a>,
    shell: Option<RowShell<'a>>,
    cache: Option<CacheWrite>,
}

struct PendingMemoCall<'a> {
    spec: &'a RowSpec,
    t: &'a Transcript,
    ctx: &'a TimelineRowCtx,
    cx: RowMemoContext<'a>,
    shell: Option<RowShell<'a>>,
}

struct BubbleCall<'a> {
    session: &'a str,
    id: &'a str,
    text: &'a str,
    run: Place,
    glow: f32,
    position: PromptPosition,
    edited: Option<&'a str>,
    show_original: bool,
}

mod ops {
    use opencode_kit::model::{Inbox, InboxItem, ProseText, Transcript};
    use rune::El;

    use super::super::super::stamp_cache::{self, CacheWrite};
    use super::super::super::{RowSpec, parts, user_bubble};
    use super::super::hold_math_if;
    use super::{BubbleCall, UserMemoCall};
    use crate::TimelineHost;
    use crate::disclosure::Disclosures;
    use crate::palette::Pal;
    use crate::user_markdown::UserMarkdownScan;

    pub(super) trait PendingOps: 'static {
        fn message_display_edit(&self, session: &str, id: &str) -> Option<std::sync::Arc<str>>;
        fn message_display_shows_original(&self, session: &str, id: &str) -> bool;
        fn message_footer_version(&self) -> u64;
        fn user_glow_or_menu(&self, id: &str) -> bool;
        fn user_menu_open_on(&self, id: &str) -> bool;
        fn expanded(&self) -> &Disclosures;
        fn viewport_for_prose(&self, session: &str, text: &ProseText, scan: UserMarkdownScan) -> f32;
        fn viewport_for_scan(&self, session: &str, body: &str, scan: UserMarkdownScan) -> f32;
        fn memo_aux_prose(&self, session: &str, key: &str, text: &ProseText, scan: UserMarkdownScan) -> u64;
        fn memo_aux_scan(&self, session: &str, key: &str, body: &str, scan: UserMarkdownScan) -> u64;
        fn hold_math_if(&self, has_math: bool);
        fn user_status_version(&self, id: &str) -> u64;
        fn footer_stamp(&self, t: &Transcript, id: &str) -> u64;
        fn store_user(&self, c: &UserMemoCall<'_>, write: CacheWrite, ver_hash: u64, dep_end: usize, has_math: bool);
        fn inbox_for(&self, session: &str) -> Option<&Inbox>;
        fn pending_steer_label(&self, item: &InboxItem) -> String;
        fn fold_user_messages(&self) -> bool;
        fn glow_for(&self, id: &str) -> f32;
        fn assistive(&self) -> bool;
        fn more_above(&self, session: &str) -> bool;
        fn quotes_on_message(&self, p: &Pal, session: &str, id: &str, text: &str, pending: bool) -> Option<El>;
        fn user_bubble(&self, p: &Pal, a: BubbleCall<'_>, cards: Option<El>) -> El;
        fn wrap(&self, spec: &RowSpec, el: El) -> El;
        fn wrap_turn(&self, spec: &RowSpec, turn: (usize, usize), more: bool, text: &str, bubble: El) -> El;
    }

    const _: Option<&dyn PendingOps> = None;

    impl<S: TimelineHost> PendingOps for S {
        fn message_display_edit(&self, session: &str, id: &str) -> Option<std::sync::Arc<str>> {
            <S as TimelineHost>::message_display_edit(self, session, id)
        }
        fn message_display_shows_original(&self, session: &str, id: &str) -> bool {
            <S as TimelineHost>::message_display_shows_original(self, session, id)
        }
        fn message_footer_version(&self) -> u64 { <S as TimelineHost>::message_footer_version(self) }
        fn user_glow_or_menu(&self, id: &str) -> bool {
            <S as TimelineHost>::user_glow_at(self, id).is_some()
                || <S as TimelineHost>::user_menu_open_on(self, id)
        }
        fn user_menu_open_on(&self, id: &str) -> bool { <S as TimelineHost>::user_menu_open_on(self, id) }
        fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
        fn viewport_for_prose(&self, session: &str, text: &ProseText, scan: UserMarkdownScan) -> f32 {
            crate::fold::viewport_for_prose(self, session, text, scan)
        }
        fn viewport_for_scan(&self, session: &str, body: &str, scan: UserMarkdownScan) -> f32 {
            crate::fold::viewport_for_scan(self, session, body, scan)
        }
        fn memo_aux_prose(&self, session: &str, key: &str, text: &ProseText, scan: UserMarkdownScan) -> u64 {
            crate::user_markdown::memo_aux_prose(self, session, key, text, scan)
        }
        fn memo_aux_scan(&self, session: &str, key: &str, body: &str, scan: UserMarkdownScan) -> u64 {
            crate::user_markdown::memo_aux_scan(self, session, key, body, scan)
        }
        fn hold_math_if(&self, has_math: bool) { hold_math_if(self, has_math); }
        fn user_status_version(&self, id: &str) -> u64 { <S as TimelineHost>::user_status_version(self, id) }
        fn footer_stamp(&self, t: &Transcript, id: &str) -> u64 { parts::footer_stamp(self, t, id) }
        fn store_user(&self, c: &UserMemoCall<'_>, write: CacheWrite, ver_hash: u64, dep_end: usize, has_math: bool) {
            stamp_cache::store(self, c.t, c.spec, c.proj, c.ctx, write, ver_hash, dep_end, has_math, false, None, Box::new([]));
        }
        fn inbox_for(&self, session: &str) -> Option<&Inbox> { <S as TimelineHost>::inbox_for(self, session) }
        fn pending_steer_label(&self, item: &InboxItem) -> String { <S as TimelineHost>::pending_steer_label(self, item) }
        fn fold_user_messages(&self) -> bool { <S as TimelineHost>::fold_user_messages(self) }
        fn glow_for(&self, id: &str) -> f32 {
            <S as TimelineHost>::user_glow_at(self, id)
                .map_or(0.0, |at| crate::knobs::glow(<S as TimelineHost>::knobs(self), <S as TimelineHost>::clock(self) - at))
        }
        fn assistive(&self) -> bool { <S as TimelineHost>::assistive(self) }
        fn more_above(&self, session: &str) -> bool { <S as TimelineHost>::more_above(self, session) }
        fn quotes_on_message(&self, p: &Pal, session: &str, id: &str, text: &str, pending: bool) -> Option<El> {
            crate::user_parts::quotes_on_message(self, p, session, id, text, pending)
        }
        fn user_bubble(&self, p: &Pal, a: BubbleCall<'_>, cards: Option<El>) -> El {
            user_bubble(self, p, a.session, a.id, a.text, a.run, a.glow, a.position, cards, a.edited, a.show_original)
        }
        fn wrap(&self, spec: &RowSpec, el: El) -> El { spec.wrap(self, el) }
        fn wrap_turn(&self, spec: &RowSpec, turn: (usize, usize), more: bool, text: &str, bubble: El) -> El {
            spec.wrap_turn(self, turn, more, text, bubble)
        }
    }
}

#[inline(never)]
fn prompt_viewport(
    id: &str,
    body: &str,
    fold_user: bool,
    defer_badges: bool,
    resolve_vp: &dyn Fn(UserMarkdownScan) -> f32,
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
        resolve_vp(scan)
    } else {
        crate::fold::default_viewport()
    }
}

#[inline(never)]
fn memo_prompt_fold(
    expanded: &Disclosures,
    ctx: &TimelineRowCtx,
    id: &str,
    len: usize,
    scan: UserMarkdownScan,
    resolve_vp: &dyn Fn() -> f32,
) -> (MemoPromptFold, bool) {
    let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
    let prompt_present = prompt_state.is_some();
    let open = prompt_state == Some(crate::disclosure::Disclosure::Open);
    let shutting = matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. }));
    let fold_user = ctx.fold_user;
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
            fold: crate::fold::Fold { viewport },
            flags: [fold_user, prompt_present, open, shutting, ctx.springing],
            quotes_spring: (quotes, fold_spring),
        },
        needs_vp,
    )
}

fn unmemoized_prompt_fold(s: &dyn ops::PendingOps, session: &str, id: &str, body: &str) -> crate::fold::Fold {
    let fold_user = s.fold_user_messages();
    let viewport = prompt_viewport(id, body, fold_user, true, &|scan| s.viewport_for_scan(session, body, scan));
    crate::fold::Fold { viewport }
}

#[inline(never)]
fn can_memo_prompt(menu_open: bool, id: &str, text: &str) -> bool {
    !menu_open
        && model::user_comments(id).is_empty()
        && opencode_kit::mention::user_mentions(id).is_empty()
        && !text.contains("ses_")
}

fn finish_prompt_md_aux(s: &dyn ops::PendingOps, md_aux: u64, scan: UserMarkdownScan) -> (u64, bool) {
    let has_math = md_aux != 0 && scan.has_math();
    s.hold_math_if(has_math);
    (md_aux, has_math)
}

#[inline(never)]
fn memo_user_row_inner(
    s: &dyn ops::PendingOps,
    p: &Pal,
    c: &UserMemoCall<'_>,
    message: usize,
    layout: PromptLayout,
) -> Option<El> {
    let PromptLayout { above, below, top } = layout;
    let Message::User { id, text, .. } = &c.t.messages[message] else {
        return None;
    };
    if s.message_display_edit(&c.t.session, id).is_some()
        || s.user_glow_or_menu(id)
        || !model::user_comments(id).is_empty()
        || !opencode_kit::mention::user_mentions(id).is_empty()
        || text.may_have_session_id()
    {
        return None;
    }
    let scan = crate::user_markdown::scan_prose(text);
    let (pf, needs_vp) = memo_prompt_fold(
        s.expanded(),
        c.ctx,
        id,
        text.len(),
        scan,
        &|| s.viewport_for_prose(&c.t.session, text, scan),
    );
    let (md_aux, has_math) = finish_prompt_md_aux(
        s,
        s.memo_aux_prose(&c.t.session, &c.spec.key, text, scan),
        scan,
    );
    let (turn, more) = if c.ctx.assistive {
        (turn_of(c.t, message), c.ctx.has_more_above)
    } else {
        ((0, 0), false)
    };
    let ver = (
        c.cx.base,
        id.as_str(),
        text,
        ([above, below, c.ctx.smooth_timeline, c.ctx.assistive], pf.flags),
        pf.quotes_spring,
        [pf.fold.viewport.to_bits(), top.to_bits()],
        (s.user_status_version(id), md_aux, s.footer_stamp(c.t, id)),
        (turn, more, s.message_footer_version()),
    );
    let ver_hash = stamp_cache::hash_content_ver(stamp_cache::TAG_USER, ver);
    if let Some(w) = c.cache
        && !c.ctx.assistive
        && !pf.flags[2]
        && !pf.flags[3]
        && !needs_vp
        && !scan.needs_block_width()
    {
        s.store_user(c, w, ver_hash, message + 1, has_math);
    }
    Some(c.spec.memo_row_hashed(p, c.shell, ver_hash, || {
        let text_cow = text.as_cow();
        let run = Place { above, below, top, fold: pf.fold };
        let bubble = s.user_bubble(
            p,
            BubbleCall {
                session: &c.t.session,
                id,
                text: &text_cow,
                run,
                glow: 0.0,
                position: PromptPosition::Delivered,
                edited: None,
                show_original: false,
            },
            None,
        );
        s.wrap_turn(c.spec, turn, more, &text_cow, bubble)
    }))
}

#[inline(never)]
fn memo_pending_row_inner(
    s: &dyn ops::PendingOps,
    p: &Pal,
    c: &PendingMemoCall<'_>,
    id: &str,
    layout: PromptLayout,
    position: PromptPosition,
) -> Option<El> {
    let PromptLayout { above, below, top } = layout;
    let item = s.inbox_for(&c.t.session).and_then(|i| i.items.iter().find(|i| i.id == id))?;
    let label = s.pending_steer_label(item);
    if !can_memo_prompt(s.user_menu_open_on(id), id, &label) {
        return None;
    }
    let scan = crate::user_markdown::scan_str(&label);
    let (pf, _) = memo_prompt_fold(
        s.expanded(),
        c.ctx,
        id,
        label.len(),
        scan,
        &|| s.viewport_for_scan(&c.t.session, &label, scan),
    );
    let (md_aux, _) = finish_prompt_md_aux(
        s,
        s.memo_aux_scan(&c.t.session, &c.spec.key, &label, scan),
        scan,
    );
    let ver = (
        c.cx.base,
        id,
        label.as_str(),
        position,
        ([above, below, c.ctx.smooth_timeline], pf.flags),
        pf.quotes_spring,
        [pf.fold.viewport.to_bits(), top.to_bits()],
        ((position != PromptPosition::PendingTail).then(|| s.user_status_version(id)), md_aux),
    );
    Some(c.spec.memo_row(p, c.shell, stamp_cache::TAG_PENDING, ver, || {
        let run = Place { above, below, top, fold: pf.fold };
        let bubble = s.user_bubble(
            p,
            BubbleCall { session: &c.t.session, id, text: &label, run, glow: 0.0, position, edited: None, show_original: false },
            None,
        );
        s.wrap(c.spec, bubble)
    }))
}

#[inline(never)]
fn build_user_unmemoized_inner(
    spec: &RowSpec,
    s: &dyn ops::PendingOps,
    p: &Pal,
    t: &Transcript,
    message: usize,
    layout: PromptLayout,
) -> El {
    let PromptLayout { above, below, top } = layout;
    let Message::User { id, text, .. } = &t.messages[message] else {
        unreachable!()
    };
    let original = text.as_cow();
    let edited = s.message_display_edit(&t.session, id);
    let show_original = s.message_display_shows_original(&t.session, id);
    let text_cow = match (&edited, show_original) {
        (Some(edit), false) => std::borrow::Cow::Borrowed(edit.as_ref()),
        _ => original,
    };
    let body = text_cow.as_ref();
    let glow = s.glow_for(id);
    let fold = unmemoized_prompt_fold(s, &t.session, id, body);
    let run = Place { above, below, top, fold };
    let cards = s.quotes_on_message(p, &t.session, id, body, false);
    let bubble = s.user_bubble(
        p,
        BubbleCall {
            session: &t.session,
            id,
            text: body,
            run,
            glow,
            position: PromptPosition::Delivered,
            edited: edited.as_deref(),
            show_original,
        },
        cards,
    );
    if !s.assistive() {
        return s.wrap(spec, bubble);
    }
    s.wrap_turn(spec, turn_of(t, message), s.more_above(&t.session), body, bubble)
}

#[inline(never)]
fn build_pending_unmemoized_inner(
    spec: &RowSpec,
    s: &dyn ops::PendingOps,
    p: &Pal,
    t: &Transcript,
    id: &str,
    (position, layout): (PromptPosition, PromptLayout),
) -> El {
    let PromptLayout { above, below, top } = layout;
    let item = s.inbox_for(&t.session).and_then(|i| i.items.iter().find(|i| i.id == id));
    let el = match item {
        Some(item) => {
            let cards = s.quotes_on_message(p, &t.session, id, &item.text, true);
            let label = if cards.is_some() { item.text.clone() } else { s.pending_steer_label(item) };
            let fold = unmemoized_prompt_fold(s, &t.session, id, &label);
            let run = Place { above, below, top, fold };
            s.user_bubble(
                p,
                BubbleCall { session: &t.session, id, text: &label, run, glow: 0.0, position, edited: None, show_original: false },
                cards,
            )
        }
        None => col(),
    };
    s.wrap(spec, el)
}

impl RowSpec {
    #[inline]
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
        memo_user_row_inner(
            s,
            p,
            &UserMemoCall { spec: self, t, proj, ctx, cx: *cx, shell, cache },
            message,
            layout,
        )
    }

    #[inline]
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
        memo_pending_row_inner(
            s,
            p,
            &PendingMemoCall { spec: self, t, ctx, cx: *cx, shell },
            id,
            layout,
            position,
        )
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

    #[inline]
    pub(super) fn build_user_unmemoized<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        message: usize,
        layout: PromptLayout,
    ) -> El {
        build_user_unmemoized_inner(self, s, p, t, message, layout)
    }

    #[inline]
    pub(super) fn build_pending_unmemoized<S: TimelineHost>(
        &self,
        s: &S,
        p: &Pal,
        t: &Transcript,
        id: &str,
        position: PromptPosition,
        layout: PromptLayout,
    ) -> El {
        build_pending_unmemoized_inner(self, s, p, t, id, (position, layout))
    }
}
