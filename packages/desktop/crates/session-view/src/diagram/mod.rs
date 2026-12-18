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
    use rune::Tx;

    use super::{Diagrams, lightbox};
    use crate::TimelineHost;

    pub(super) trait DiagramOps: 'static {
        fn diagrams(&self) -> &Diagrams;
        fn diagrams_mut(&mut self) -> &mut Diagrams;
        fn reduced_motion(&self) -> bool;
        fn clock(&self) -> f64;
        fn flight_duration(&self) -> f64;
        fn zoom_step(&mut self, by: f32, tx: &mut Tx);
        fn fit(&mut self, tx: &mut Tx);
    }

    const _: Option<&dyn DiagramOps> = None;

    impl<S: TimelineHost> DiagramOps for S {
        fn diagrams(&self) -> &Diagrams { <S as TimelineHost>::diagrams(self) }
        fn diagrams_mut(&mut self) -> &mut Diagrams { <S as TimelineHost>::diagrams_mut(self) }
        fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
        fn clock(&self) -> f64 { <S as TimelineHost>::clock(self) }
        fn flight_duration(&self) -> f64 { f64::from(lightbox::flight(self).duration) }
        fn zoom_step(&mut self, by: f32, tx: &mut Tx) { lightbox::zoom_step(self, by, tx); }
        fn fit(&mut self, tx: &mut Tx) { lightbox::fit(self, tx); }
    }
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
    s.diagrams_mut().open = Some(Open { origin, drawing, phase, zoom: 1.0, pan: [0.0, 0.0], gesture: Gesture::Idle });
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
        if s.diagrams().open.is_some() {
            s.diagrams_mut().open = None;
            tx.instant();
        }
        return;
    }
    let Some(left) = close_later(s) else { return };
    if left.is_finite()
        && let Ok(delay) = std::time::Duration::try_from_secs_f64(left.max(0.0))
    {
        tx.animated();
        tx.wake_after(delay);
    } else {
        s.diagrams_mut().open = None;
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
    let Some(Open { phase: Phase::Closing { until }, .. }) = &s.diagrams().open else { return false };
    let until = *until;
    if until.is_finite()
        && now < until
        && let Ok(delay) = std::time::Duration::try_from_secs_f64((until - now).max(0.0))
    {
        tx.wake_after(delay);
        return false;
    }
    s.diagrams_mut().open = None;
    tx.instant();
    true
}

/// Space opens the diagram under the pointer; while one is open, Esc and Space close it and
/// ⌘+, ⌘− and ⌘0 zoom it rather than the app.
#[inline]
pub fn key<S: TimelineHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool { key_inner(s, ev, tx) }

#[inline(never)]
fn key_inner(s: &mut dyn ops::DiagramOps, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let space = matches!(&ev.key, Key::Text(t) if t == " ") && !(ev.mods.cmd || ev.mods.alt || ev.mods.ctrl);
    if s.diagrams().open.is_none() {
        if !space || tx.focused().is_some() {
            return false;
        }
        let Some(id) = s.diagrams().hovered else { return false };
        return open_inner(s, id, tx);
    }
    match &ev.key {
        Key::Escape => close_inner(s, tx),
        _ if space => close_inner(s, tx),
        _ if Bind::ZoomIn.matches_tx(ev, tx) => s.zoom_step(1.25, tx),
        _ if Bind::ZoomOut.matches_tx(ev, tx) => s.zoom_step(0.8, tx),
        _ if Bind::ZoomReset.matches_tx(ev, tx) => s.fit(tx),
        _ => return false,
    }
    true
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
