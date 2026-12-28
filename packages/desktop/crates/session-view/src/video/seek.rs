//! Pointer position and playback position are separate. Hover reads a time without sending
//! a seek; a captured drag seeks the existing player and shows its frame in the loupe.
use std::sync::atomic::{AtomicU64, Ordering};
use std::{cell::Cell, rc::Rc};
use rune::{Align, Color, Direction, Drag, El, Key, Live, LiveText, Phase, Player, SurfaceFit, Tx, WakeKey, el, text};

use opencode_ui::video_overlay;
use super::Clip;
use crate::media::{format_clock, toggle_player};
use crate::palette::Pal;
use crate::{TimelineHost, style::UI_SMALL};

const INSET: f32 = 14.0;
// Keep the audio hit area inside the bar; movies have room above the track.
fn mid(player: &Player) -> f32 { if player.is_audio() { 15.0 } else { 35.0 } }
const GRIP: f32 = 12.0;
const STAMP_W: f32 = 64.0;
const FRAME_W: f32 = 124.0;
const FRAME_H: f32 = 78.0;

/// A small, aspect-fit copy of the frame. Don't put a second matte inside a wide movie.
fn frame_box(player: &Player) -> [f32; 2] {
    let (w, h) = player.natural_size().unwrap_or((16, 9));
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let scale = (FRAME_W / w).min(FRAME_H / h);
    [(w * scale).round().max(STAMP_W), (h * scale).round().max(1.0)]
}

#[derive(Clone, Copy)]
enum PreviewSeek { Sent(f64), Pending(f64) }

impl PreviewSeek {
    fn at(self) -> f64 { match self { Self::Sent(t) | Self::Pending(t) => t } }
}

#[derive(Default, Clone, Copy)]
enum Scrub {
    #[default]
    Idle,
    Pointing(f64),
    Dragging { origin: f64, preview: PreviewSeek, resume: bool },
}

enum Event {
    Point(f64),
    Leave,
    Grab { at: f64, origin: f64, playing: bool },
    Slide(f64),
    Frame,
    Release { at: f64, inside: bool, cancelled: bool },
}

struct Seek { at: Option<f64>, pause: bool, resume: bool }

impl Scrub {
    fn step(self, e: Event) -> (Self, Option<Seek>) {
        match (self, e) {
            (Self::Idle | Self::Pointing(_), Event::Point(at)) => (Self::Pointing(at), None),
            (Self::Pointing(_), Event::Leave) => (Self::Idle, None),
            (_, Event::Grab { at, origin, playing }) => (
                Self::Dragging { origin, preview: PreviewSeek::Sent(at), resume: playing },
                Some(Seek { at: Some(at), pause: playing, resume: false }),
            ),
            (Self::Dragging { origin, preview, resume }, Event::Slide(at)) if at != preview.at() =>
                (Self::Dragging { origin, preview: PreviewSeek::Pending(at), resume }, None),
            (Self::Dragging { origin, preview: PreviewSeek::Pending(at), resume }, Event::Frame) => (
                Self::Dragging { origin, preview: PreviewSeek::Sent(at), resume },
                Some(Seek { at: Some(at), pause: false, resume: false }),
            ),
            (Self::Dragging { origin, preview, resume }, Event::Release { at, inside, cancelled }) => {
                let to = if cancelled { origin } else { at };
                let sent = matches!(preview, PreviewSeek::Sent(t) if t == to);
                (if inside && !cancelled { Self::Pointing(at) } else { Self::Idle },
                 Some(Seek { at: (!sent).then_some(to), pause: false, resume }))
            }
            _ => (self, None),
        }
    }
}

/// Per-`Track` even `WakeKey` allocator (`0x0700_0700_...`, step `+2`) for scrub preview wakes.
static NEXT_VIDEO_SEEK_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0700_0700_0000_0000);

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Layout {
    Tiny,
    Compact,
    Standard,
    Volume,
    Full,
}

impl Layout {
    pub(super) fn compact(self) -> bool { matches!(self, Self::Tiny | Self::Compact) }
}

pub(super) struct Track {
    state: Cell<Scrub>,
    wake_key: WakeKey,
    width: Cell<f32>,
    rail: Live<[f32; 4]>,
    fill: Live<[f32; 4]>,
    grip: Live<[f32; 4]>,
    marker: Live<[f32; 2]>,
    peek_offset: Live<[f32; 2]>,
    peek_alpha: Live<f32>,
    seconds: Cell<Option<(u64, Option<u64>, bool)>>,
    pointed_second: Cell<Option<u64>>,
    pub(super) time: LiveText,
    stamp: LiveText,
}

impl Default for Track {
    fn default() -> Self {
        Self {
            state: Cell::default(),
            wake_key: WakeKey::new(NEXT_VIDEO_SEEK_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
            width: Cell::default(), rail: Live::new([0.0; 4]), fill: Live::new([0.0; 4]),
            grip: Live::new([0.0; 4]), marker: Live::new([0.0; 2]), peek_offset: Live::new([0.0; 2]),
            peek_alpha: Live::new(0.0), seconds: Cell::default(), pointed_second: Cell::default(),
            time: LiveText::new("0:00 / –:––"), stamp: LiveText::new("0:00"),
        }
    }
}

impl Track {
    pub(super) fn dragging(&self) -> bool { matches!(self.state.get(), Scrub::Dragging { .. }) }

    pub(super) fn continuing(&self, player: &Player) -> bool {
        match self.state.get() { Scrub::Dragging { resume, .. } => resume, _ => player.is_playing() }
    }

    pub(super) fn layout(&self, player: &Player) -> Layout {
        let width = self.width.get();
        let extra = if player.duration().is_some_and(|s| s >= 3600.0) { 30.0 } else { 0.0 };
        if width <= 0.0 { return Layout::Full; }
        if width < 212.0 { Layout::Tiny }
        else if width < 270.0 + extra { Layout::Compact }
        else if width < 342.0 + extra { Layout::Standard }
        else if width < 430.0 + extra { Layout::Volume }
        else { Layout::Full }
    }

    pub(super) fn position(&self, player: &Player) -> f64 {
        match self.state.get() { Scrub::Dragging { preview, .. } => preview.at(), _ => player.time() }
    }

    fn time_at(&self, x: f32, player: &Player) -> Option<f64> {
        let d = player.duration().filter(|v| v.is_finite() && *v > 0.0)?;
        Some(d * f64::from(((x - INSET) / (self.width.get() - INSET * 2.0).max(1.0)).clamp(0.0, 1.0)))
    }

    pub(super) fn sync(&self, player: &Player) {
        let at = self.position(player);
        let duration = player.duration();
        let seconds = (at as u64, duration.map(|v| v as u64), self.layout(player).compact());
        if self.seconds.replace(Some(seconds)) != Some(seconds) {
            let elapsed = format_clock(seconds.0);
            self.time.set(if seconds.2 { elapsed } else {
                format!("{elapsed} / {}", seconds.1.map_or_else(|| "–:––".into(), format_clock))
            });
        }

        let width = self.width.get();
        let span = (width - 2.0 * INSET).max(0.0);
        let x = |at: f64| duration.filter(|v| *v > 0.0).map_or(0.0, |d| (at / d).clamp(0.0, 1.0) as f32 * span);
        let point = match self.state.get() {
            Scrub::Idle => None,
            Scrub::Pointing(target) => Some((target, STAMP_W)),
            Scrub::Dragging { preview, .. } => Some((preview.at(), if player.is_audio() { STAMP_W } else { frame_box(player)[0] })),
        };
        let (thick, grip) = if point.is_some() { (4.0, GRIP) } else { (3.0, 8.0) };
        self.rail.set([INSET, mid(player) - thick / 2.0, span, thick]);
        self.fill.set([INSET, mid(player) - thick / 2.0, x(at), thick]);
        self.grip.set([INSET + x(at) - grip / 2.0, mid(player) - grip / 2.0, grip, grip]);
        if let Some((target, bubble_width)) = point {
            let px = INSET + x(target);
            self.marker.set([px, 0.0]);
            self.peek_offset.set([(px - bubble_width / 2.0).clamp(0.0, (width - bubble_width).max(0.0)), 0.0]);
            if self.pointed_second.replace(Some(target as u64)) != Some(target as u64) {
                self.stamp.set(format_clock(target as u64));
            }
        }
        self.peek_alpha.set(if point.is_some() { 1.0 } else { 0.0 });
    }

    fn event(&self, player: &Player, e: Event) {
        let (next, effect) = self.state.get().step(e);
        self.state.set(next);
        if let Some(seek) = effect {
            if seek.pause { player.pause(); }
            if let Some(at) = seek.at { player.seek(at); }
            if seek.resume { player.play(); }
        }
        self.sync(player);
    }

    /// Many mouse samples can arrive before one display refresh. Paint each latest
    /// position directly but issue at most one preview seek per frame. Release flushes
    /// the final target immediately, even if the decoder hasn't sampled the move yet.
    pub(super) fn poll(&self, player: &Player) {
        if matches!(self.state.get(), Scrub::Dragging { preview: PreviewSeek::Pending(_), .. }) {
            self.event(player, Event::Frame);
        } else { self.sync(player); }
    }

    fn drag(&self, player: &Player, d: &Drag) {
        let Some(at) = self.time_at(d.x, player) else { return };
        let e = match d.phase {
            Phase::Down => Event::Grab { at, origin: player.time(), playing: player.is_playing() },
            Phase::Move => Event::Slide(at),
            Phase::Up => Event::Release { at, inside: !crate::style::hover_none() && (0.0..=d.w).contains(&d.x) && (0.0..=d.h).contains(&d.y), cancelled: d.cancelled() },
        };
        self.event(player, e);
    }
}

fn peek(p: &Pal, c: &Clip) -> El {
    let frame = !c.player.is_audio() && c.track.dragging();
    let [fw, fh] = frame_box(&c.player);
    // Fit the audio timestamp between the scrubber and the preceding gallery tile.
    let (w, h, y) = if c.player.is_audio() {
        (STAMP_W, 18.0, -10.0)
    } else {
        let (w, h) = if frame { (fw, fh + 21.0) } else { (STAMP_W, 23.0) };
        (w, h, mid(&c.player) - h - 11.0)
    };
    let mut tip = el().key("peek").absolute(0.0, y).size(w, h).radius(7.0).continuous_corners()
        .fill(p.bg_base).box_shadow(Pal::ring_in(p.border))
        .clip_rounded(7.0).live_offset(&c.track.peek_offset).live_opacity(&c.track.peek_alpha)
        .a11y_hidden().inert();
    if frame {
        // The two views sample the SAME decoded surface. No thumbnail download, second
        // player, audio track, or separate seek that can arrive after the user's hand.
        tip.push_child(el().key("frame").absolute(0.0, 0.0).size(w, fh)
            .fill(Color::BLACK).video(&c.player, SurfaceFit::Fit));
    }
    tip.child(el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(if frame { 21.0 } else { h }).center()
        .child(text("0:00:00").key("preview-time").w(w).align(Align::Center)
            .font(UI_SMALL.features("'tnum' 1")).color(p.text).live_text(&c.track.stamp)))
}

#[inline(never)]
fn handle_layout(c: &Clip, w: f32) -> bool {
    let layout = c.track.layout(&c.player);
    c.track.width.set(w);
    c.track.sync(&c.player);
    layout != c.track.layout(&c.player)
}

#[inline(never)]
fn handle_drag(c: &Clip, d: &Drag, tx: &mut Tx) -> bool {
    let was = c.track.dragging();
    c.track.drag(&c.player, d);
    if d.phase == Phase::Move {
        let due = tx.clock();
        if due.is_finite() { tx.wake_at_key(c.track.wake_key, due); } else { tx.cancel_wake(c.track.wake_key); }
    } else if was && !c.track.dragging() {
        tx.cancel_wake(c.track.wake_key);
    }
    was != c.track.dragging()
}

#[inline(never)]
fn handle_step(c: &Clip, dir: i32) {
    c.player.seek(c.player.time() + f64::from(dir));
    c.track.sync(&c.player);
}

#[inline(never)]
fn handle_step_limit(c: &Clip, end: bool) {
    c.player.seek(if end { c.player.duration().unwrap_or_default() } else { 0.0 });
    c.track.sync(&c.player);
}

#[inline(never)]
fn handle_key(c: &Clip, key: &rune::KeyEvent) -> bool {
    if key.mods != rune::Mods::default() || !matches!(&key.key, Key::Text(t) if t == " ") {
        return false;
    }
    toggle_player(&c.player);
    true
}

mod ops {
    use std::marker::PhantomData;
    use std::rc::Rc;

    use rune::{El, Tx};

    use super::{Clip, handle_drag, handle_key, handle_layout, handle_step, handle_step_limit};
    use crate::TimelineHost;

    pub(super) struct Wire<S>(PhantomData<fn(&mut S)>);

    pub(super) const fn wire<S: TimelineHost>() -> Wire<S> {
        Wire(PhantomData)
    }

    pub(super) trait SeekOps: 'static {
        fn wire_layout(&self, el: El, c: Rc<Clip>) -> El;
        fn wire_input(&self, el: El, c: &Rc<Clip>) -> El;
    }

    const _: Option<&dyn SeekOps> = None;

    impl<S: TimelineHost> SeekOps for Wire<S> {
        fn wire_layout(&self, el: El, layout: Rc<Clip>) -> El {
            el.on_layout_tx(move |s: &mut S, [_, _, w, _], tx| {
                if handle_layout(&layout, w) { layout.refresh(s, tx); } else { tx.live_only(); }
            })
        }

        fn wire_input(&self, el: El, c: &Rc<Clip>) -> El {
            let (drag, step, limit, keyboard) = (c.clone(), c.clone(), c.clone(), c.clone());
            el.touch_drags_at_once()
                .on_drag(move |s: &mut S, d, tx| {
                    if handle_drag(&drag, d, tx) { drag.refresh(s, tx); } else { tx.live_only(); }
                })
                .on_step(move |s: &mut S, dir, tx| {
                    handle_step(&step, dir);
                    step.refresh(s, tx);
                })
                .on_step_limit(move |s: &mut S, end, tx| {
                    handle_step_limit(&limit, end);
                    limit.refresh(s, tx);
                })
                .on_key(move |s: &mut S, key, tx: &mut Tx| {
                    if handle_key(&keyboard, key) { keyboard.refresh(s, tx); true } else { false }
                })
        }
    }
}

#[inline(never)]
fn view_inner(p: &Pal, c: &Rc<Clip>, name: &str, wire: &dyn ops::SeekOps) -> El {
    let t = &c.track;
    let line = |key, color, rect: &Live<[f32; 4]>, radius| {
        el().key(key).absolute(0.0, 0.0).size(1.0, 1.0).radius(radius).fill(color).live_rect(rect).inert()
    };
    // A message row may spring its children into place; the rail belongs to the
    // pointer, so never add that row motion to its live rects.
    let progress = video_overlay::progress(p, &c.player);
    let mut slider = el().key("seek").w_full().h(if c.player.is_audio() { 24.0 } else { 44.0 }).instant_changes().role("slider").dir(Direction::Ltr).focusable(true)
        .label(format!("{}: {name}", opencode_i18n::t!("rune.video.seek")))
        .range_value(t.position(&c.player), 0.0, c.player.duration().unwrap_or_default()).range_step(1.0)
        .focus_ring(1.0, -3.0, p.v2.border_focus)
        .child(line("rail", p.q.border_strong, &t.rail, 2.0))
        .child(line("elapsed", progress, &t.fill, 2.0))
        .child(line("thumb", progress, &t.grip, GRIP / 2.0));
    if !t.dragging() {
        slider.push_child(el().key("hover-mark").absolute(-1.0, mid(&c.player) - 4.0).size(2.0, 8.0)
            .radius(1.0).fill(p.icon).live_offset(&t.marker).live_opacity(&t.peek_alpha).inert());
    }
    let (hover, leave) = (c.clone(), c.clone());
    let slider = wire.wire_layout(slider.child(peek(p, c)), c.clone())
        .on_pointer_move_any(move |p, tx| {
            if !crate::style::hover_none() && !hover.track.dragging() && let Some(at) = hover.track.time_at(p.x, &hover.player) {
                hover.track.event(&hover.player, Event::Point(at));
            }
            tx.live_only();
        })
        .on_hover_change_any(move |inside, tx| {
            if !inside { leave.track.event(&leave.player, Event::Leave); }
            tx.live_only();
        });
    wire.wire_input(slider, c)
}

#[inline]
pub(super) fn view<S: TimelineHost>(p: &Pal, c: &Rc<Clip>, name: &str) -> El {
    view_inner(p, c, name, &ops::wire::<S>())
}
