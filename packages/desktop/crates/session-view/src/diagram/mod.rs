//! A diagram in a reply opens full size: clicking anywhere on its card or pressing Space while
//! the pointer is over it grows the card out of its place in
//! the reply to fill the window over a scrim. There a mouse wheel, pinch, ⌘+ and ⌘− zoom it, two
//! fingers or a drag pan it, ⌘0 fits it again, and Esc, Space or a click outside shrinks it back into its
//! place. In the column a wide diagram shrinks only as far as `DIAGRAM_MIN_SCALE` (so its labels
//! stay readable) and past that scrolls sideways, as a wide table or code block does; this is
//! where it's read whole.

pub mod lightbox;

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_ui::widgets::{diagram_frame, zoomable};
use rune::{El, Key, KeyEvent, Tx};
use rune_kit::{DiagramFrame, MarkdownStyle};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use crate::TimelineHost;
use crate::keymap::Bind;
use crate::palette::Pal;

pub use lightbox::view;

/// Unique even ASCII `WakeKey` (`b"diag_cl0"`, LSB `0`) for the Mermaid lightbox close flight.
const DIAGRAM_CLOSE_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x6469_6167_5f63_6c30);

/// The last layout of a reply card, in window points.
struct Seen {
    rect: [f32; 4],
    drawing: Drawing,
}

#[derive(Clone)]
struct Drawing {
    source: Rc<str>,
    style: Rc<MarkdownStyle>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Mounted over its card, the frame before it grows.
    Opening,
    Open,
    /// Flying back into its card; gone at `until` on the app clock.
    Closing { until: f64 },
}

/// Only replies register in `seen` and participate in Space-on-hover. File cards
/// use Rune's keyed layout, so even equal numeric ids cannot share a flight target.
#[derive(Clone, Copy)]
enum Origin {
    Reply(u64),
    File(u64),
}

struct Open {
    origin: Origin,
    drawing: Drawing,
    phase: Phase,
    /// Times the fitted size.
    zoom: f32,
    /// Points from the centred place.
    pan: [f32; 2],
    gesture: Gesture,
}

/// The press under way on the open diagram, as Desktop's preview zoom has it
/// (`ui/src/components/image-zoom-machine.ts:10-19`, `PreviewZoomGesture`). Rune's drag reports
/// where its press began and whether it moved, so only the pan keeps state here.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Gesture {
    #[default]
    Idle,
    /// A drag pans it; `last` is where the pointer was at its last event.
    Panning { last: [f32; 2] },
}

/// The diagrams the timeline shows and the one open full size.
#[derive(Default)]
pub struct Diagrams {
    seen: FxHashMap<u64, Seen>,
    hovered: Option<u64>,
    open: Option<Open>,
    /// Armed `DIAGRAM_CLOSE_WAKE_KEY` deadline (`NaN` on relative fallback); `Cell` skips `Tracked` bumps.
    armed_close: Cell<Option<f64>>,
    /// What the last view fitted the open diagram to: its scale at zoom 1, the window and the
    /// card's size, in the zoomed shell's points.
    pub fit: Cell<lightbox::Fit>,
}

thread_local! {
    /// The diagram open full size, whose card in the reply hides while it is.
    static SHOWN: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Called at the top of each view, before the timeline builds.
pub fn prepare<S: TimelineHost>(s: &S) {
    SHOWN.set(s.diagrams().open_id());
    s.media_store().begin_frame();
    #[cfg(not(target_arch = "wasm32"))]
    crate::images::prewarm_frame_fixtures(s);
}

/// The diagram currently open full size (for `Markdown::diagram_frame_key`).
pub fn shown_id() -> Option<u64> {
    SHOWN.get()
}

fn id_of(source: &str) -> u64 {
    let mut h = FxHasher::default();
    source.hash(&mut h);
    h.finish()
}

fn style_hash(style: &MarkdownStyle) -> (u64, u64) {
    use std::hash::DefaultHasher;
    let mut fx = FxHasher::default();
    style.hash(&mut fx);
    let mut sip = DefaultHasher::new();
    style.hash(&mut sip);
    (fx.finish(), sip.finish())
}

impl Diagrams {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The open reply card, for timeline memo keys and visibility.
    pub fn open_id(&self) -> Option<u64> {
        match self.open.as_ref()?.origin {
            Origin::Reply(id) => Some(id),
            Origin::File(_) => None,
        }
    }

    /// The open file card, for rendered Markdown and standalone Mermaid previews.
    pub fn open_file_id(&self) -> Option<u64> {
        match self.open.as_ref()?.origin {
            Origin::File(id) => Some(id),
            Origin::Reply(_) => None,
        }
    }

    /// The open diagram's id, when reply `body` has it: a row memo's version, so its card
    /// hides and comes back.
    pub fn hidden_in(&self, body: &str) -> Option<u64> {
        let id = self.open_id()?;
        body.contains(&*self.open.as_ref()?.drawing.source).then_some(id)
    }

    /// Whether `seen` holds at least one non-open diagram snapshot that [`Self::rest`] would drop.
    pub fn has_restable(&self) -> bool {
        let open_kept = self.open_id().is_some_and(|id| self.seen.contains_key(&id));
        self.seen.len() > usize::from(open_kept)
    }

    /// Releases cached diagram snapshots; visible cards re-register on the next view pass.
    pub fn rest(&mut self) {
        let open_id = self.open_id();
        self.seen.retain(|id, _| open_id == Some(*id));
        if self.seen.capacity() > self.seen.len().saturating_mul(2).max(8) {
            self.seen.shrink_to_fit();
        }
    }

    /// Approximate heap bytes retained by cached diagram snapshots (`seen`) and any open lightbox.
    pub fn estimated_bytes(&self) -> usize {
        let mut seen_rc: FxHashSet<usize> = FxHashSet::default();
        let mut total = self
            .seen
            .capacity()
            .saturating_mul(std::mem::size_of::<u64>() + std::mem::size_of::<Seen>() + 1);
        let mut add_drawing = |s: &Drawing| {
            if seen_rc.insert(Rc::as_ptr(&s.source).cast::<()>().addr()) {
                total = total.saturating_add(s.source.len());
            }
            if seen_rc.insert(Rc::as_ptr(&s.style).addr()) {
                total = total.saturating_add(std::mem::size_of::<MarkdownStyle>());
            }
        };
        for s in self.seen.values() {
            add_drawing(&s.drawing);
        }
        if let Some(open) = &self.open {
            add_drawing(&open.drawing);
        }
        total
    }
}

mod ops {
    use rune::Spring;

    use super::Diagrams;
    use crate::TimelineHost;

    pub(super) trait DiagramOps: 'static {
        fn diagrams(&self) -> &Diagrams;
        fn diagrams_mut(&mut self) -> &mut Diagrams;
        fn reduced_motion(&self) -> bool;
        fn clock(&self) -> f64;
        fn flight_duration(&self) -> f64;
    }

    const _: Option<&dyn DiagramOps> = None;

    impl<S: TimelineHost> DiagramOps for S {
        fn diagrams(&self) -> &Diagrams { <S as TimelineHost>::diagrams(self) }
        fn diagrams_mut(&mut self) -> &mut Diagrams { <S as TimelineHost>::diagrams_mut(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn clock(&self) -> f64 { <S as TimelineHost>::clock(self) }
        fn flight_duration(&self) -> f64 {
            let secs = <S as TimelineHost>::knobs(self).get(&crate::knobs::IMAGE_FLIGHT);
            let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
            f64::from(Spring::try_new(secs, 0.0).unwrap_or(Spring::NONE).duration)
        }
    }
}

fn arm_close_wake(diagrams: &Diagrams, until: f64, delay: std::time::Duration, tx: &mut Tx) {
    let clock = tx.clock();
    if until.is_finite() && clock.is_finite() {
        if diagrams.armed_close.get().is_some_and(|prev| prev.to_bits() == until.to_bits() && prev > clock) { return; }
        diagrams.armed_close.set(Some(until));
        tx.wake_at_key(DIAGRAM_CLOSE_WAKE_KEY, until);
        return;
    }
    diagrams.armed_close.set(Some(f64::NAN));
    tx.wake_after_key(DIAGRAM_CLOSE_WAKE_KEY, delay);
}

fn cancel_close_wake(diagrams: &Diagrams, tx: &mut Tx) {
    if diagrams.armed_close.take().is_some() { tx.cancel_wake(DIAGRAM_CLOSE_WAKE_KEY); }
}

/// Opens diagram `id` full size, from where the reply last laid it out. False when no card of
/// it has been laid out.
#[inline]
pub fn open<S: TimelineHost>(s: &mut S, id: u64, tx: &mut Tx) -> bool { open_inner(s, id, tx) }

#[inline(never)]
fn open_inner(s: &mut dyn ops::DiagramOps, id: u64, tx: &mut Tx) -> bool {
    let Some(drawing) = s.diagrams().seen.get(&id).map(|seen| seen.drawing.clone()) else {
        return false;
    };
    show(s, Origin::Reply(id), drawing, tx);
    true
}

/// Keep a file drawing only for the lifetime of its lightbox.
#[inline]
pub fn open_file<S: TimelineHost>(s: &mut S, id: u64, source: Rc<str>, style: Rc<MarkdownStyle>, tx: &mut Tx) {
    show(s, Origin::File(id), Drawing { source, style }, tx);
}

#[inline(never)]
fn show(s: &mut dyn ops::DiagramOps, origin: Origin, drawing: Drawing, tx: &mut Tx) {
    tx.instant();
    let phase = if s.reduced_motion() { Phase::Open } else { Phase::Opening };
    let diagrams = s.diagrams_mut();
    cancel_close_wake(diagrams, tx);
    diagrams.open = Some(Open { origin, drawing, phase, zoom: 1.0, pan: [0.0, 0.0], gesture: Gesture::Idle });
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    request_lightbox_load();
}

/// Opens the diagram whose source is `source` (the storybook's and motion gate's way in).
#[inline]
pub fn open_source<S: TimelineHost>(s: &mut S, source: &str, tx: &mut Tx) -> bool {
    open_source_inner(s, source, tx)
}

#[inline(never)]
fn open_source_inner(s: &mut dyn ops::DiagramOps, source: &str, tx: &mut Tx) -> bool {
    let id = s.diagrams().seen.iter().find(|(_, v)| v.drawing.source.trim() == source.trim()).map(|(id, _)| *id);
    id.is_some_and(|id| open_inner(s, id, tx))
}

/// Shrinks the open diagram back into its card.
#[inline]
pub fn close<S: TimelineHost>(s: &mut S, tx: &mut Tx) { close_inner(s, tx); }

#[inline(never)]
fn close_inner(s: &mut dyn ops::DiagramOps, tx: &mut Tx) {
    if s.reduced_motion() {
        cancel_close_wake(s.diagrams(), tx);
        if s.diagrams().open.is_some() {
            s.diagrams_mut().open = None;
            tx.instant();
        }
        return;
    }
    let Some(left) = close_later(s) else { return };
    if left.is_finite()
        && let Ok(delay) = std::time::Duration::try_from_secs_f64(left.max(0.0))
        && let Some(Open { phase: Phase::Closing { until }, .. }) = &s.diagrams().open
    {
        let until = *until;
        tx.animated();
        arm_close_wake(s.diagrams(), until, delay, tx);
    } else {
        let diagrams = s.diagrams_mut();
        cancel_close_wake(diagrams, tx);
        diagrams.open = None;
        tx.instant();
    }
}

/// [`close`] without a transaction (the modal's dismiss): the seconds until it lands, or
/// `None` when it was already on its way.
#[inline(never)]
fn close_later(s: &mut dyn ops::DiagramOps) -> Option<f64> {
    if !s.diagrams().open.as_ref().is_some_and(|o| !matches!(o.phase, Phase::Closing { .. })) {
        return None;
    }
    let left = s.flight_duration() * 1.6;
    let until = s.clock() + left;
    if !left.is_finite() || !until.is_finite() {
        return Some(f64::INFINITY);
    }
    let o = s.diagrams_mut().open.as_mut()?;
    o.phase = Phase::Closing { until };
    o.gesture = Gesture::Idle;
    Some(left)
}

/// Drops the diagram that has flown back, once it has landed.
#[inline]
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool { poll_inner(s, now, tx) }

#[inline(never)]
fn poll_inner(s: &mut dyn ops::DiagramOps, now: f64, tx: &mut Tx) -> bool {
    let diagrams = s.diagrams();
    let Some(Open { phase: Phase::Closing { until }, .. }) = &diagrams.open else {
        cancel_close_wake(diagrams, tx);
        return false;
    };
    let until = *until;
    if until.is_finite()
        && now < until
        && let Ok(delay) = std::time::Duration::try_from_secs_f64((until - now).max(0.0))
    {
        arm_close_wake(diagrams, until, delay, tx);
        return false;
    }
    let diagrams = s.diagrams_mut();
    cancel_close_wake(diagrams, tx);
    diagrams.open = None;
    tx.instant();
    true
}

enum KeyAction {
    Ignored,
    Handled,
    Zoom(f32),
    Fit,
}

/// Space opens the diagram under the pointer; while one is open, Esc and Space close it and
/// ⌘+, ⌘− and ⌘0 zoom it rather than the app.
#[inline]
pub fn key<S: TimelineHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match key_inner(s, ev, tx) {
        KeyAction::Ignored => false,
        KeyAction::Handled => true,
        KeyAction::Zoom(by) => {
            lightbox::zoom_step(s, by, tx);
            true
        }
        KeyAction::Fit => {
            lightbox::fit(s, tx);
            true
        }
    }
}

#[inline(never)]
fn key_inner(s: &mut dyn ops::DiagramOps, ev: &KeyEvent, tx: &mut Tx) -> KeyAction {
    let space = matches!(&ev.key, Key::Text(t) if t == " ") && !(ev.mods.cmd || ev.mods.alt || ev.mods.ctrl);
    if s.diagrams().open.is_none() {
        if !space || tx.focused().is_some() {
            return KeyAction::Ignored;
        }
        let Some(id) = s.diagrams().hovered else { return KeyAction::Ignored };
        return if open_inner(s, id, tx) { KeyAction::Handled } else { KeyAction::Ignored };
    }
    match &ev.key {
        Key::Escape => close_inner(s, tx),
        _ if space => close_inner(s, tx),
        _ if Bind::ZoomIn.matches_tx(ev, tx) => return KeyAction::Zoom(1.25),
        _ if Bind::ZoomOut.matches_tx(ev, tx) => return KeyAction::Zoom(0.8),
        _ if Bind::ZoomReset.matches_tx(ev, tx) => return KeyAction::Fit,
        _ => return KeyAction::Ignored,
    }
    KeyAction::Handled
}

/// Like [`frame`], yielding to a matching plugin `AddCodeBlock` renderer for `mermaid` first.
#[allow(clippy::too_many_arguments)]
pub(crate) fn frame_scoped<S: TimelineHost>(
    p: &Pal, card: El, d: &DiagramFrame<'_>, style: &Rc<MarkdownStyle>,
    scope: &str, code_index_offset: usize, streaming: bool,
) -> El {
    if S::has_markdown_code_blocks() {
        let key = format!("mermaid:{scope}:{}", d.index + code_index_offset);
        if let Some(custom) = S::markdown_code_block(p, "mermaid", &key, d.source, streaming) {
            return custom;
        }
    }
    frame::<S>(p, card, d, style)
}

/// The reply's diagram card `card`, opening full size on click; `style` draws it again full size.
pub fn frame<S: TimelineHost>(p: &Pal, card: El, d: &DiagramFrame<'_>, style: &Rc<MarkdownStyle>) -> El {
    // Like packages/session-ui/src/components/markdown-code-machine.ts, a live
    // drawing can be the last good lines, not the source currently arriving.
    // Keep the scroll child mounted, but never register those bytes for preview.
    let wrap = diagram_frame(card);
    if d.open {
        return wrap;
    }
    let id = id_of(d.source);
    let wrap = wrap.opacity(if SHOWN.get() == Some(id) { 0.0 } else { 1.0 });
    let drawing = Drawing { source: Rc::from(d.source), style: style.clone() };
    let card = wrap.radius(6.0)
        .label_static(opencode_i18n::t!("rune.diagram.openFullSize"))
        .on_layout_tx(move |s: &mut S, rect, tx| {
            let unchanged = s.diagrams().seen.get(&id).is_some_and(|prev| {
                prev.rect == rect
                    && (Rc::ptr_eq(&prev.drawing.source, &drawing.source)
                        || *prev.drawing.source == *drawing.source)
                    && (Rc::ptr_eq(&prev.drawing.style, &drawing.style)
                        || style_hash(&prev.drawing.style) == style_hash(&drawing.style))
            });
            if !unchanged {
                s.diagrams_mut().seen.insert(id, Seen { rect, drawing: drawing.clone() });
            }
            tx.live_only();
        })
        .on_hover_change(move |s: &mut S, on, tx| {
            let hovered = s.diagrams().hovered;
            if on && hovered != Some(id) {
                s.diagrams_mut().hovered = Some(id);
            } else if !on && hovered == Some(id) {
                s.diagrams_mut().hovered = None;
            }
            tx.live_only();
        });
    zoomable(p, card, move |s: &mut S, tx| {
        open(s, id, tx);
    })
}

/// Hook-registration anchor for the private `tools::details` submodule on split `wasm32` builds
/// (implemented in `crate::tools::details` so `tools::mod` stays untouched).
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub struct DetailsSplitBridge;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::{
    LightboxLoadState, close_immediate, has_lightbox_request, key_unloaded, lightbox_state,
    register_lightbox_host, request_lightbox_load, request_lightbox_retry, set_lightbox_state,
    subscribe_lightbox_ready, take_lightbox_requests, unloaded_lightbox_overlay,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge {
    use std::any::Any;
    use std::cell::Cell;

    use opencode_i18n::t;
    use opencode_ui::style::activity_ring_sized;
    use opencode_ui::widgets::{BODY, BODY_MED, button, modal};
    use rune::{El, Key, KeyEvent, Tracked, Tx, col, row, text};
    use rune_kit::ButtonVariant;

    use super::{KeyAction, cancel_close_wake, key_inner};
    use crate::TimelineHost;
    use crate::palette::{Elevate, Pal, kit};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum LightboxLoadState {
        #[default]
        Idle,
        Loading,
        Ready,
        Failed { stale: bool, timed_out: bool },
    }

    thread_local! {
        static LIGHTBOX_GEN: Tracked<()> = Tracked::new(());
        static LIGHTBOX_STATE: Cell<LightboxLoadState> = const { Cell::new(LightboxLoadState::Idle) };
        static LIGHTBOX_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
        static LIGHTBOX_RELOAD: Cell<Option<fn(&mut dyn Any, &str)>> = const { Cell::new(None) };
        static LIGHTBOX_LOAD_REQ: Cell<bool> = const { Cell::new(false) };
        static LIGHTBOX_RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    }

    pub fn close_immediate<S: TimelineHost>(s: &mut S, tx: &mut Tx) {
        cancel_close_wake(s.diagrams(), tx);
        if s.diagrams().open.is_some() {
            s.diagrams_mut().open = None;
            tx.instant();
        }
    }

    pub fn key_unloaded<S: TimelineHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let space = matches!(&ev.key, Key::Text(ch) if ch == " ") && !(ev.mods.cmd || ev.mods.alt || ev.mods.ctrl);
        if s.diagrams().open.is_some() && (ev.key == Key::Escape || space) {
            close_immediate(s, tx);
            return true;
        }
        !matches!(key_inner(s, ev, tx), KeyAction::Ignored)
    }

    pub fn register_lightbox_host(wake: fn(), reload: fn(&mut dyn Any, &str)) {
        LIGHTBOX_WAKE.set(Some(wake));
        LIGHTBOX_RELOAD.set(Some(reload));
    }

    pub fn set_lightbox_state(next: LightboxLoadState) {
        if LIGHTBOX_STATE.replace(next) != next {
            LIGHTBOX_GEN.with(Tracked::touch);
        }
    }

    #[inline]
    pub fn lightbox_state() -> LightboxLoadState { LIGHTBOX_STATE.get() }

    #[inline]
    pub fn subscribe_lightbox_ready() { LIGHTBOX_GEN.with(|cell| Tracked::token(cell).record()); }

    pub fn request_lightbox_load() {
        if LIGHTBOX_STATE.get() == LightboxLoadState::Ready {
            return;
        }
        LIGHTBOX_LOAD_REQ.set(true);
        if let Some(wake) = LIGHTBOX_WAKE.get() {
            wake();
        }
    }

    pub fn request_lightbox_retry() {
        if matches!(LIGHTBOX_STATE.get(), LightboxLoadState::Ready | LightboxLoadState::Failed { stale: true, .. }) {
            return;
        }
        LIGHTBOX_RETRY_REQ.set(true);
        LIGHTBOX_LOAD_REQ.set(true);
        set_lightbox_state(LightboxLoadState::Loading);
        if let Some(wake) = LIGHTBOX_WAKE.get() {
            wake();
        }
    }

    pub fn take_lightbox_requests() -> (bool, bool) {
        (LIGHTBOX_LOAD_REQ.replace(false), LIGHTBOX_RETRY_REQ.replace(false))
    }

    #[inline]
    pub fn has_lightbox_request() -> bool { LIGHTBOX_LOAD_REQ.get() || LIGHTBOX_RETRY_REQ.get() }

    #[inline(never)]
    pub fn unloaded_lightbox_overlay<S: TimelineHost>(
        p: &Pal,
        key: &'static str,
        surface: &'static str,
        dismiss: fn(&mut S, &mut Tx),
    ) -> Vec<El> {
        let card = match LIGHTBOX_STATE.get() {
            LightboxLoadState::Failed { stale, timed_out } => failed_card(p, surface, stale, timed_out, dismiss),
            LightboxLoadState::Idle | LightboxLoadState::Loading | LightboxLoadState::Ready => loading_card(p),
        };
        modal(key, p, card.modal_tx(true, dismiss), None)
    }

    #[inline(never)]
    fn loading_card(p: &Pal) -> El {
        row()
            .key("media-lightbox-loading")
            .px(16.0).py(12.0).gap(10.0).center_y().radius(10.0)
            .fill(p.layer1).border(0.5, p.border_muted).elevate(p.overlay)
            .child(activity_ring_sized(p, 14.0))
            .child(text(t!("common.loading")).font(BODY).color(p.muted))
    }

    #[inline(never)]
    fn failed_card<S: TimelineHost>(
        p: &Pal,
        surface: &'static str,
        stale: bool,
        timed_out: bool,
        dismiss: fn(&mut S, &mut Tx),
    ) -> El {
        let (title, detail) = if stale {
            ("A new version is available".to_owned(), format!("Reload the page to open {surface} with the latest build."))
        } else if timed_out {
            (format!("Couldn't load {surface}"), format!("Loading {surface} timed out. Check your connection and try again."))
        } else {
            (format!("Couldn't load {surface}"), "Check your connection and try again.".to_owned())
        };
        let k = &kit(p);
        let primary = if stale {
            button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    if let Some(reload) = LIGHTBOX_RELOAD.get() {
                        reload(s, surface);
                    }
                })
                .build(k)
                .key("media-lightbox-reload")
        } else {
            button(t!("common.retry"), ButtonVariant::Contrast)
                .on_press(|_: &mut S, tx: &mut Tx| {
                    tx.instant();
                    request_lightbox_retry();
                })
                .build(k)
                .key("media-lightbox-retry")
        };
        let close = button(t!("common.close"), ButtonVariant::Neutral)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                dismiss(s, tx);
            })
            .build(k)
            .key("media-lightbox-close");
        col()
            .key("media-lightbox-failed")
            .w_full().max_w(360.0).padding(18.0).gap(10.0).radius(10.0)
            .fill(p.layer1).border(0.5, p.border_muted).elevate(p.overlay)
            .child(text(title).font(BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(4.0).child(primary).child(close))
    }
}
