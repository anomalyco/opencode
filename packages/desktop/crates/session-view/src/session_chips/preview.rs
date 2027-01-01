//! Hover preview card for inline session chips (OpenCode V2 session card, matching
//! `tab_preview/card.rs` and `tooltip.css` tokens).

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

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
const CARD_KEY: &str = "session-chip-preview";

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

#[derive(Clone, Debug)]
struct Target {
    id: String,
    rect: [f32; 4],
    session: Option<String>,
}

impl Target {
    fn new(id: &str, rect: [f32; 4], session: Option<String>) -> Self {
        Self { id: id.to_owned(), rect, session }
    }

    fn matches(&self, id: &str, rect: [f32; 4], session: Option<&str>) -> bool {
        self.id == id
            && self.rect.map(f32::to_bits) == rect.map(f32::to_bits)
            && self.session.as_deref() == session
    }
}

#[derive(Clone, Debug, Default)]
enum State {
    #[default]
    Idle,
    Warm { until: f64 },
    Pending { target: Target, open_at: f64 },
    Shown(Target),
}

enum Event<'a> {
    Hover { id: &'a str, rect: [f32; 4], session: Option<String>, now: f64 },
    Leave { now: f64 },
    Dismiss,
    Poll { session_matches: bool, now: f64 },
}

#[derive(Clone, Copy, Default)]
enum Wake {
    #[default]
    Keep,
    At(f64),
    Cancel,
}

#[derive(Clone, Copy, Default)]
struct Effects {
    wake: Wake,
    instant: bool,
    changed: bool,
}

impl State {
    fn hover_is_noop(&self, id: &str, rect: [f32; 4], session: Option<&str>, now: f64) -> bool {
        match self {
            Self::Shown(target) => target.matches(id, rect, session),
            Self::Pending { target, open_at } => {
                target.matches(id, rect, session) && open_at.to_bits() == (now + OPEN_DELAY).to_bits()
            }
            Self::Idle | Self::Warm { .. } => false,
        }
    }
}

fn step(state: &mut State, event: Event<'_>) -> Effects {
    match (std::mem::take(state), event) {
        (State::Shown(target), Event::Hover { id, rect, session, .. })
            if target.matches(id, rect, session.as_deref()) =>
        {
            *state = State::Shown(target);
            Effects::default()
        }
        (State::Shown(_), Event::Hover { id, rect, session, .. }) => {
            *state = State::Shown(Target::new(id, rect, session));
            Effects { wake: Wake::Keep, instant: true, changed: true }
        }
        (State::Warm { until }, Event::Hover { id, rect, session, now }) if now <= until => {
            *state = State::Shown(Target::new(id, rect, session));
            Effects { wake: Wake::Keep, instant: true, changed: true }
        }
        (State::Pending { target, open_at }, Event::Hover { id, rect, session, now }) => {
            let next_open_at = now + OPEN_DELAY;
            if target.matches(id, rect, session.as_deref()) {
                if open_at.to_bits() == next_open_at.to_bits() {
                    *state = State::Pending { target, open_at };
                    return Effects::default();
                }
                *state = State::Pending { target, open_at: next_open_at };
            } else {
                *state = State::Pending { target: Target::new(id, rect, session), open_at: next_open_at };
            }
            Effects { wake: Wake::At(next_open_at), instant: false, changed: false }
        }
        (State::Idle | State::Warm { .. }, Event::Hover { id, rect, session, now }) => {
            let open_at = now + OPEN_DELAY;
            *state = State::Pending { target: Target::new(id, rect, session), open_at };
            Effects { wake: Wake::At(open_at), instant: false, changed: false }
        }
        (State::Shown(_), Event::Leave { now }) => {
            *state = State::Warm { until: now + SKIP_WINDOW };
            Effects { wake: Wake::Keep, instant: true, changed: false }
        }
        (State::Pending { .. }, Event::Leave { .. }) => {
            Effects { wake: Wake::Cancel, instant: false, changed: false }
        }
        (prev @ (State::Idle | State::Warm { .. }), Event::Leave { .. }) => {
            *state = prev;
            Effects::default()
        }
        (State::Idle | State::Warm { .. }, Event::Dismiss) => Effects::default(),
        (State::Pending { .. }, Event::Dismiss) => {
            Effects { wake: Wake::Cancel, instant: true, changed: false }
        }
        (State::Shown(_), Event::Dismiss) => {
            Effects { wake: Wake::Keep, instant: true, changed: false }
        }
        (State::Shown(target), Event::Poll { session_matches: true, .. }) => {
            *state = State::Shown(target);
            Effects::default()
        }
        (State::Shown(_), Event::Poll { session_matches: false, .. }) => {
            Effects { wake: Wake::Keep, instant: true, changed: true }
        }
        (State::Pending { .. }, Event::Poll { session_matches: false, .. }) => {
            Effects { wake: Wake::Cancel, instant: false, changed: false }
        }
        (State::Pending { target, open_at }, Event::Poll { session_matches: true, now }) => {
            if now + 1e-3 < open_at {
                *state = State::Pending { target, open_at };
                Effects::default()
            } else {
                *state = State::Shown(target);
                Effects { wake: Wake::Cancel, instant: true, changed: true }
            }
        }
        (prev @ (State::Idle | State::Warm { .. }), Event::Poll { .. }) => {
            *state = prev;
            Effects::default()
        }
    }
}

fn apply_effects(fx: Effects, tx: &mut Tx) {
    match fx.wake {
        Wake::Keep => {}
        Wake::At(due) => tx.wake_at_key(CHIP_PREVIEW_WAKE, due),
        Wake::Cancel => tx.cancel_wake(CHIP_PREVIEW_WAKE),
    }
    if fx.instant {
        tx.instant();
    }
}

/// Per-window hover state for inline session-chip preview cards.
#[derive(Default)]
pub struct ChipPreview {
    state: State,
}

impl ChipPreview {
    pub fn is_open(&self) -> bool {
        matches!(self.state, State::Shown(_))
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

mod ops {
    use super::ChipPreview;
    use crate::TimelineHost;

    pub(super) trait ChipPreviewOps: 'static {
        fn clock(&self) -> f64;
        fn has_chip_preview(&self) -> bool;
        fn active_session_id(&self) -> Option<&str>;
        fn chip_preview_untracked(&self) -> Option<&ChipPreview>;
        fn chip_preview_mut(&mut self) -> Option<&mut ChipPreview>;
    }

    const _: Option<&dyn ChipPreviewOps> = None;

    impl<S: TimelineHost> ChipPreviewOps for S {
        fn clock(&self) -> f64 {
            <S as TimelineHost>::clock(self)
        }

        fn has_chip_preview(&self) -> bool {
            <S as TimelineHost>::HAS_CHIP_PREVIEW
        }

        fn active_session_id(&self) -> Option<&str> {
            <S as TimelineHost>::active_session_id(self)
        }

        fn chip_preview_untracked(&self) -> Option<&ChipPreview> {
            <S as TimelineHost>::chip_preview_untracked(self)
        }

        fn chip_preview_mut(&mut self) -> Option<&mut ChipPreview> {
            <S as TimelineHost>::chip_preview_mut(self)
        }
    }
}

/// Handles `on_link_hover` for Markdown and plain-text session chips.
#[inline]
pub fn on_link_hover<S: TimelineHost>(
    s: &mut S,
    url: Option<&str>,
    rect: Option<[f32; 4]>,
    tx: &mut Tx,
) {
    on_link_hover_inner(s, url, rect, tx);
}

#[inline(never)]
fn on_link_hover_inner(
    s: &mut dyn ops::ChipPreviewOps,
    url: Option<&str>,
    rect: Option<[f32; 4]>,
    tx: &mut Tx,
) {
    let now = s.clock();
    let hovered = url
        .and_then(session_of_link)
        .zip(rect)
        .filter(|(_, r)| r.iter().all(|v| v.is_finite()) && (r[2] > 0.0 || r[3] > 0.0));
    let noop = match (s.chip_preview_untracked(), hovered) {
        (Some(preview), Some((id, rect))) => preview.state.hover_is_noop(id, rect, s.active_session_id(), now),
        (Some(preview), None) => matches!(preview.state, State::Idle | State::Warm { .. }),
        (None, None) => true,
        (None, Some(_)) => !s.has_chip_preview(),
    };
    if noop {
        return;
    }
    let event = match hovered {
        Some((id, rect)) => Event::Hover {
            id,
            rect,
            session: s.active_session_id().map(str::to_owned),
            now,
        },
        None => Event::Leave { now },
    };
    let Some(preview) = s.chip_preview_mut() else {
        return;
    };
    apply_effects(step(&mut preview.state, event), tx);
}

/// Immediately closes any open or pending session-chip hover card.
#[inline]
pub fn dismiss<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
    dismiss_inner(s, tx);
}

#[inline(never)]
fn dismiss_inner(s: &mut dyn ops::ChipPreviewOps, tx: &mut Tx) {
    if s.chip_preview_untracked().is_none_or(|p| matches!(p.state, State::Idle)) {
        return;
    }
    let Some(preview) = s.chip_preview_mut() else {
        return;
    };
    apply_effects(step(&mut preview.state, Event::Dismiss), tx);
}

/// Advances the hover-dwell timer and dismisses stale cards after a session switch.
#[inline]
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    poll_inner(s, now, tx)
}

#[inline(never)]
fn poll_inner(s: &mut dyn ops::ChipPreviewOps, now: f64, tx: &mut Tx) -> bool {
    let session_matches = {
        let Some(preview) = s.chip_preview_untracked() else {
            return false;
        };
        match &preview.state {
            State::Idle | State::Warm { .. } => return false,
            State::Shown(target) => {
                if target.session.as_deref() == s.active_session_id() {
                    return false;
                }
                false
            }
            State::Pending { target, open_at } => {
                let same = target.session.as_deref() == s.active_session_id();
                if same && now + 1e-3 < *open_at {
                    return false;
                }
                same
            }
        }
    };
    let Some(preview) = s.chip_preview_mut() else {
        return false;
    };
    let fx = step(&mut preview.state, Event::Poll { session_matches, now });
    apply_effects(fx, tx);
    fx.changed
}

fn eyebrow_text(info: &SessionRef) -> Option<String> {
    match info.parent.as_deref()? {
        "" => Some(format!("↳ {}", opencode_i18n::t!("rune.session.chip.subagent"))),
        parent => Some(format!("↳ {}", opencode_i18n::t!("rune.session.chip.subagentOf", parent = parent))),
    }
}

fn status_row(p: &Pal, busy: bool, age: Option<&str>) -> Option<El> {
    let (dot_color, label, text_color) = if busy {
        (p.success, opencode_i18n::t!("rune.session.chip.running").to_owned(), p.text)
    } else if let Some(age) = age {
        (p.faint.alpha(0.55), opencode_i18n::t!("rune.session.chip.active", ago = age), p.muted)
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

fn f32_bits(v: f32) -> u32 {
    if v.is_nan() { f32::NAN.to_bits() } else if v == 0.0 { 0 } else { v.to_bits() }
}

fn card_version(p: &Pal, id: &str, info: &SessionRef, age: Option<&str>, rect: [f32; 4], max_w: f32) -> u64 {
    let mut h = DefaultHasher::new();
    (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::glass::stamp()).hash(&mut h);
    (p.layer1, p.text, p.muted, p.faint, p.border_muted, p.success).hash(&mut h);
    for sh in p.floating {
        (f32_bits(sh.x), f32_bits(sh.y), f32_bits(sh.blur), f32_bits(sh.spread), sh.color, sh.inset).hash(&mut h);
    }
    (
        crate::style::settled_software(),
        crate::themes::raised_contrast(),
        opencode_ui::readability::stamp(),
        rune::theme::blends_srgb(),
        f32_bits(crate::scroller::device_scale()),
    )
        .hash(&mut h);
    // `locale()` records the reactive i18n read outside `rune::memo` (which pauses tracking);
    // `locale_revision()` also invalidates when runtime catalog blobs load for the same id.
    (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision(), opencode_i18n::direction() as u8)
        .hash(&mut h);
    (rune::text::font_epoch(), rune::text::system_fonts_enabled()).hash(&mut h);
    (id, info.title.as_str(), info.parent.as_deref(), info.busy, age).hash(&mut h);
    (rect.map(f32_bits), f32_bits(max_w)).hash(&mut h);
    h.finish()
}

fn build_card(p: &Pal, id: &str, info: &SessionRef, age: Option<&str>, rect: [f32; 4], max_w: f32) -> El {
    let title = info.label(id).replace('\n', " ");
    let eyebrow = eyebrow_text(info);
    let status = status_row(p, info.busy, age);
    let short_id = abbreviate_id(id).into_owned();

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
        .key(CARD_KEY)
        .a11y_hidden()
        .inert()
        .px(PAD_X)
        .py(PAD_Y)
        .gap(4.0)
        .radius(6.0)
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
        .anchored_rect(rect, Side::Bottom, Align::Start, ANCHOR_GAP)
        .anchored_round()
        .w(CARD_W)
        .max_w(max_w);
    if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(card, opencode_ui::glass::GlassTier::Popover)
    } else {
        card.fill(p.layer1).elevate(p.floating)
    }
}

#[inline(never)]
fn view_card(p: &Pal, id: &str, info: &SessionRef, age: Option<&str>, rect: [f32; 4], max_w: f32) -> El {
    // Reuse Rune's bounded, rest-evicted memo table (no extra TLS cache) with the matching root
    // key. Keying on the rendered `age` string avoids busting on raw timestamp or minute ticks
    // that keep the same label (for example `"3h ago"`).
    rune::memo(CARD_KEY, card_version(p, id, info, age, rect, max_w), || build_card(p, id, info, age, rect, max_w))
}

/// Renders the V2 session hover card anchored to the hovered chip, when open.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, cx: &mut Cx<S>) -> Option<El> {
    let State::Shown(target) = &s.chip_preview()?.state else {
        return None;
    };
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
    let age = (!info.busy && info.updated > 0).then(|| super::ago(s.now_minute_ms(), info.updated));
    let max_w = cx
        .layout_with("zoom", |r| (r[2] - 24.0).max(0.0))
        .unwrap_or(CARD_W);
    Some(view_card(p, &target.id, &info, age.as_deref(), target.rect, max_w))
}
