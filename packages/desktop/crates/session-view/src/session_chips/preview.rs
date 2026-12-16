//! Hover preview card for inline session chips (OpenCode V2 session card, matching
//! `tab_preview/card.rs` and `tooltip.css` tokens).

use std::borrow::Cow;

use opencode_kit::mention::SessionRef;
use rune::{Align, Cx, El, Side, Spring, TextStyle, Transition, Tx, WakeKey, col, el, row, text};

use crate::TimelineHost;
use crate::palette::{Elevate as _, Pal};
use crate::user_parts::session_of_link;

/// Card width in logical points (`276 pt`, matching V2 session hover cards).
const CARD_W: f32 = 276.0;
const PAD_X: f32 = 12.0;
const PAD_Y: f32 = 10.0;
const INNER_W: f32 = CARD_W - 2.0 * PAD_X;
const ANCHOR_GAP: f32 = 6.0;

/// Hover dwell before opening the card from cold state (seconds).
const OPEN_DELAY: f64 = 0.35;
/// Warm window after leaving a chip during which hovering another chip opens immediately.
const SKIP_WINDOW: f64 = 0.45;
const CHIP_PREVIEW_WAKE: WakeKey = WakeKey::new(0x6368_6970_7072_6576);

const EYEBROW: TextStyle = TextStyle::new(11.0, 440.0).lh(15.0).features("\"tnum\"");
const TITLE: TextStyle = TextStyle::new(13.0, 530.0)
    .lh(18.5)
    .tracking(-0.04)
    .features("\"tnum\"");
const META: TextStyle = TextStyle::new(11.0, 480.0).lh(15.0).features("\"tnum\"");
const SID: TextStyle = TextStyle::new(10.5, 440.0).mono().lh(15.0);

#[derive(Clone, Debug, PartialEq)]
struct Target {
    id: String,
    rect: [f32; 4],
    session: Option<String>,
}

/// Per-window hover state for inline session-chip preview cards.
#[derive(Default)]
pub struct ChipPreview {
    pending: Option<(Target, f64)>,
    shown: Option<Target>,
    warm_until: f64,
}

impl ChipPreview {
    pub fn is_open(&self) -> bool {
        self.shown.is_some()
    }
}

/// Abbreviates a session ID to `ses_d840…loXJ` so prefix and unique suffix both stay visible.
pub(crate) fn abbreviate_id(id: &str) -> Cow<'_, str> {
    if id.chars().count() < 15 {
        return Cow::Borrowed(id);
    }
    let head_end = id.char_indices().nth(8).map_or(id.len(), |(i, _)| i);
    let tail_start = id.char_indices().rev().nth(3).map_or(0, |(i, _)| i);
    if head_end >= tail_start {
        return Cow::Borrowed(id);
    }
    let head = &id[..head_end];
    let tail = &id[tail_start..];
    let mut out = String::with_capacity(head.len() + '…'.len_utf8() + tail.len());
    out.push_str(head);
    out.push('…');
    out.push_str(tail);
    Cow::Owned(out)
}

/// Handles `on_link_hover` for Markdown and plain-text session chips.
pub fn on_link_hover<S: TimelineHost>(
    s: &mut S,
    url: Option<&str>,
    rect: Option<[f32; 4]>,
    tx: &mut Tx,
) {
    let now = s.clock();
    let active_session = s.active_session_id().map(str::to_owned);
    let target = url
        .and_then(session_of_link)
        .zip(rect)
        .filter(|(_, r)| r.iter().all(|v| v.is_finite()) && (r[2] > 0.0 || r[3] > 0.0))
        .map(|(id, rect)| Target {
            id: id.to_owned(),
            rect,
            session: active_session,
        });
    let Some(preview) = s.chip_preview_mut() else {
        return;
    };
    match target {
        Some(t) => {
            if preview.shown.as_ref() == Some(&t) {
                return;
            }
            if preview.shown.is_some() || now <= preview.warm_until {
                preview.pending = None;
                preview.shown = Some(t);
                tx.cancel_wake(CHIP_PREVIEW_WAKE);
                tx.instant();
            } else {
                let open_at = now + OPEN_DELAY;
                preview.pending = Some((t, open_at));
                tx.wake_at_key(CHIP_PREVIEW_WAKE, open_at);
            }
        }
        None => {
            let was_open = preview.shown.take().is_some();
            preview.pending = None;
            tx.cancel_wake(CHIP_PREVIEW_WAKE);
            if was_open {
                preview.warm_until = now + SKIP_WINDOW;
                tx.instant();
            }
        }
    }
}

/// Immediately closes any open or pending session-chip hover card.
pub fn dismiss<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
    let Some(preview) = s.chip_preview_mut() else {
        return;
    };
    let had = preview.shown.take().is_some() || preview.pending.take().is_some();
    preview.warm_until = 0.0;
    tx.cancel_wake(CHIP_PREVIEW_WAKE);
    if had {
        tx.instant();
    }
}

/// Advances the hover-dwell timer and dismisses stale cards after a session switch.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let active = s.active_session_id().map(str::to_owned);
    let Some(preview) = s.chip_preview_mut() else {
        return false;
    };
    if let Some(shown) = &preview.shown
        && shown.session != active
    {
        preview.shown = None;
        preview.pending = None;
        preview.warm_until = 0.0;
        tx.cancel_wake(CHIP_PREVIEW_WAKE);
        tx.instant();
        return true;
    }
    if let Some((target, open_at)) = &preview.pending {
        if target.session != active {
            preview.pending = None;
            tx.cancel_wake(CHIP_PREVIEW_WAKE);
            return false;
        }
        if now + 1e-3 < *open_at {
            tx.wake_at_key(CHIP_PREVIEW_WAKE, *open_at);
            return false;
        }
        let target = preview.pending.take().map(|(t, _)| t);
        preview.shown = target;
        tx.cancel_wake(CHIP_PREVIEW_WAKE);
        tx.instant();
        return true;
    }
    false
}

fn eyebrow_text(info: &SessionRef) -> Option<String> {
    match info.parent.as_deref()? {
        "" => Some(format!("↳ {}", opencode_i18n::t!("rune.session.chip.subagent"))),
        parent => Some(format!("↳ {}", opencode_i18n::t!("rune.session.chip.subagentOf", parent = parent))),
    }
}

fn status_row(p: &Pal, info: &SessionRef, now_ms: i64) -> Option<El> {
    let (dot_color, label, text_color) = if info.busy {
        (p.success, opencode_i18n::t!("rune.session.chip.running").to_owned(), p.text)
    } else if info.updated > 0 {
        (
            p.faint.alpha(0.55),
            opencode_i18n::t!("rune.session.chip.active", ago = super::ago(now_ms, info.updated)),
            p.muted,
        )
    } else {
        return None;
    };
    Some(
        row()
            .key("status")
            .gap(5.0)
            .center_y()
            .child(el().key("dot").size(6.0, 6.0).radius(3.0).fill(dot_color))
            .child(text(label).key("label").font(META).color(text_color)),
    )
}

/// Renders the V2 session hover card anchored to the hovered chip, when open.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, cx: &mut Cx<S>) -> Option<El> {
    let target = s.chip_preview()?.shown.as_ref()?;
    if target.session.as_deref() != s.active_session_id() {
        return None;
    }
    let info = s.session_ref(&target.id).or_else(|| {
        s.session_title(&target.id).map(|title| SessionRef {
            title,
            parent: None,
            busy: false,
            updated: 0,
        })
    })?;
    let title = info.label(&target.id).replace('\n', " ");
    let eyebrow = eyebrow_text(&info);
    let status = status_row(p, &info, s.now_minute_ms());
    let short_id = abbreviate_id(&target.id).into_owned();
    let max_w = cx
        .layout_with("zoom", |r| (r[2] - 24.0).max(0.0))
        .unwrap_or(CARD_W);

    let mut footer = row()
        .key("meta")
        .w_full()
        .max_w(INNER_W)
        .min_w(0.0)
        .pt(6.0)
        .gap(8.0)
        .center_y();
    if let Some(st) = status {
        footer = footer.child(st).child(el().grow(1.0));
    }
    footer = footer.child(text(short_id).key("sid").font(SID).color(p.faint));

    let card = col()
        .key("session-chip-preview")
        .a11y_hidden()
        .inert()
        .px(PAD_X)
        .py(PAD_Y)
        .gap(4.0)
        .radius(6.0)
        .fill(p.layer1)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .children(eyebrow.map(|ey| {
            text(ey)
                .key("eyebrow")
                .font(EYEBROW)
                .color(p.muted)
                .w_full()
                .max_w(INNER_W)
                .min_w(0.0)
                .truncate()
        }))
        .child(
            text(title)
                .key("title")
                .font(TITLE)
                .color(p.text)
                .w_full()
                .max_w(INNER_W)
                .wrap_anywhere()
                .max_lines(3),
        )
        .child(el().key("rule").mt(2.0).h(1.0).w_full().fill(p.border_muted))
        .child(footer)
        .anchored_rect(target.rect, Side::Bottom, Align::Start, ANCHOR_GAP)
        .anchored_round()
        .w(CARD_W)
        .max_w(max_w)
        .elevate(p.floating);
    Some(card)
}
