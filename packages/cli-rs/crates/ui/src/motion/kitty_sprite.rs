//! Living 3×3 micro-grid uploaded as Kitty `U=1` Unicode placeholders (swap mode plus bounded multi-color LRU cache).

use super::activity::{ActivityColors, ActivityFrame, ActivityState, Field, FieldKey, P_FLOOR, P_PEAK};
use super::running;
use crate::theme::{linear_to_srgb, srgb_to_linear};
use base64::Engine;
use opencode_util::rng::SplitMix64;
use opentui::App;
use opentui::app::{AnimationTick, Cx};
use opentui::style::Color;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Shared 30 fps (~33 ms) heartbeat cadence for every Living 3×3 spinner sharing an [`ActivitySprites`] atlas.
const TICK_FPS: f64 = 30.0;

type TickCallback = Box<dyn FnMut(&mut Cx<'_>) -> bool>;

struct Ticker {
    app: App,
    next_id: Cell<u64>,
    subs: RefCell<Vec<(u64, TickCallback)>>,
    cancelled: RefCell<Vec<u64>>,
    dispatching: Cell<bool>,
    handle: RefCell<Option<AnimationTick>>,
}

impl Ticker {
    fn new(app: &App) -> Rc<Self> {
        Rc::new(Self {
            app: app.clone(),
            next_id: Cell::new(0),
            subs: RefCell::default(),
            cancelled: RefCell::default(),
            dispatching: Cell::new(false),
            handle: RefCell::default(),
        })
    }

    fn subscribe(self: &Rc<Self>, callback: impl FnMut(&mut Cx<'_>) -> bool + 'static) -> ActivityTick {
        let id = self.next_id.get().wrapping_add(1);
        self.next_id.set(id);
        self.subs.borrow_mut().push((id, Box::new(callback)));
        if !self.dispatching.get() {
            self.ensure_running();
        }
        ActivityTick { ticker: Rc::downgrade(self), id }
    }

    fn unsubscribe(&self, id: u64) {
        self.subs.borrow_mut().retain(|(sub_id, _)| *sub_id != id);
        if self.dispatching.get() {
            self.cancelled.borrow_mut().push(id);
        } else if self.subs.borrow().is_empty() {
            let old = self.handle.borrow_mut().take();
            drop(old);
        }
    }

    fn ensure_running(self: &Rc<Self>) {
        if !running() || self.subs.borrow().is_empty() {
            let old = self.handle.borrow_mut().take();
            drop(old);
            return;
        }
        if self.handle.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let handle = self.app.on_animation_tick(TICK_FPS, move |cx, _| {
            if let Some(ticker) = weak.upgrade() {
                ticker.dispatch(cx);
            }
        });
        *self.handle.borrow_mut() = Some(handle);
    }

    fn dispatch(self: &Rc<Self>, cx: &mut Cx<'_>) {
        struct Guard<'a>(&'a Rc<Ticker>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.cancelled.borrow_mut().clear();
                self.0.dispatching.set(false);
                self.0.ensure_running();
            }
        }
        self.dispatching.set(true);
        self.cancelled.borrow_mut().clear();
        let _guard = Guard(self);
        let batch = std::mem::take(&mut *self.subs.borrow_mut());
        let mut kept = Vec::with_capacity(batch.len());
        for (id, mut callback) in batch {
            if self.cancelled.borrow().contains(&id) {
                continue;
            }
            if callback(cx) && !self.cancelled.borrow().contains(&id) {
                kept.push((id, callback));
            }
        }
        let cancelled = self.cancelled.borrow();
        if !cancelled.is_empty() {
            kept.retain(|(id, _)| !cancelled.contains(id));
        }
        drop(cancelled);
        kept.append(&mut *self.subs.borrow_mut());
        *self.subs.borrow_mut() = kept;
    }

    fn stop_all(&self) {
        let old = self.handle.borrow_mut().take();
        drop(old);
        self.subs.borrow_mut().clear();
        self.cancelled.borrow_mut().clear();
    }
}

/// RAII subscription to [`ActivitySprites`]'s single shared 30 fps ticker. Dropping removes the subscriber and stops
/// the underlying OpenTUI `AnimationTick` immediately once no subscribers remain.
pub struct ActivityTick {
    ticker: Weak<Ticker>,
    id: u64,
}

impl Drop for ActivityTick {
    fn drop(&mut self) {
        if let Some(ticker) = self.ticker.upgrade() {
            ticker.unsubscribe(self.id);
        }
    }
}

/// Maximum steady frames uploaded per pump call so initial warmup stays gentle over slow links.
const FRAMES_PER_PUMP: usize = 12;
/// Maximum cached steady `(state, ink, background)` loops; LRU-evicted with `d=I` when exceeded.
const MAX_CACHED_LOOPS: usize = 12;
/// Maximum total steady frames across all cached loops (keeps >= 128 slots of headroom inside the 1024-slot counter).
const MAX_CACHED_FRAMES: usize = 896;
/// Bounded LRU cache for morph, arrival-impulse, dimmed steady loops (up to Retry 67 + Thinking 42), warmup, and static poses.
const TRANSIENT_POSES: usize = 128;
/// Airy circular Micro 3×3 geometry centered vertically at 50%, with subtle energy-driven radius swell.
const Y_OPT: f64 = 0.50;
const PITCH: f64 = 5.6;
const HALF_REST: f64 = 1.24;
const HALF_PEAK: f64 = 1.56;
const RADIUS_RATIO: f64 = 0.85;

/// Where Kitty `U=1` Unicode placeholders can be drawn, resolved by the host (`frame::ring`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyTarget {
    /// One terminal cell in pixels.
    pub cell: (u16, u16),
    /// Wrap commands in tmux DCS passthrough (`\x1bPtmux;...\x1b\\`).
    pub tmux: bool,
}

impl KittyTarget {
    fn valid(self) -> Option<Self> {
        ((1..=256).contains(&self.cell.0) && (1..=256).contains(&self.cell.1)).then_some(self)
    }
}

/// Placeholder text for column 0 of a single-cell Kitty `U=1` virtual placement.
pub(super) const PLACEHOLDER_CELL: &str = "\u{10EEEE}\u{0305}\u{0305}";

/// 24-bit foreground carrying a Kitty Unicode placeholder's image ID.
pub fn placeholder_color(id: u32) -> Color {
    Color::rgb((id >> 16) as u8, (id >> 8) as u8, id as u8)
}

/// Preserves chromatic spinner colors (such as the current-session teal marker or info/warning tones), and substitutes
/// the widened `Ramp::quiet` neutral ink for achromatic or default-foreground colors so `system` theme stays crisp.
pub fn resolve_spinner_ink(requested: Color, default_neutral: Color) -> Color {
    if requested == Color::DEFAULT_FOREGROUND {
        return Color::rgb(default_neutral.r, default_neutral.g, default_neutral.b);
    }
    if requested.a == 0 {
        return Color::TRANSPARENT;
    }
    let max = requested.r.max(requested.g).max(requested.b);
    let min = requested.r.min(requested.g).min(requested.b);
    let (r, g, b) = if max - min <= 12 {
        (default_neutral.r, default_neutral.g, default_neutral.b)
    } else {
        (requested.r, requested.g, requested.b)
    };
    Color::rgba(r, g, b, requested.a)
}

const SALT_BITS: u32 = 12;
const COUNT_BITS: u32 = 10;
const COUNT_SLOTS: u32 = 1 << COUNT_BITS;
const SALT_MASK: u32 = (1 << SALT_BITS) - 1;
const COUNT_MASK: u32 = COUNT_SLOTS - 1;

/// Derives a 12-bit per-instance salt with `SplitMix64` over `process`, `tmux_pane`, and `entropy` (timestamp nanos
/// and monotonic instance counter) so concurrent clients in shared tmux panes avoid colliding even when PIDs match
/// modulo 1024 or 4096.
pub fn instance_salt(process: u32, tmux_pane: Option<&str>, entropy: u64) -> u32 {
    let mut seed = u64::from(process).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ entropy;
    if let Some(pane) = tmux_pane {
        for &byte in pane.as_bytes() {
            seed = seed.rotate_left(7) ^ u64::from(byte);
        }
    }
    SplitMix64(seed).below(u64::from(1_u32 << SALT_BITS)) as u32
}

fn new_instance_salt() -> u32 {
    static INSTANCE: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::UNIX_EPOCH.elapsed().map_or(0, |elapsed| elapsed.as_nanos() as u64);
    let seq = INSTANCE.fetch_add(1, Ordering::Relaxed).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let pane = std::env::var("TMUX_PANE").ok();
    instance_salt(std::process::id(), pane.as_deref(), nanos ^ seq)
}

/// Steady-frame image ID (`0x80_0000..=0xbf_ffff`), disjoint from the context ring (`0x40_0000..=0x7f_ffff`), zero,
/// and transient poses. Splits the 22 payload bits into a 12-bit per-instance salt and a 10-bit wrapping counter
/// (1024 slots, strictly above [`MAX_CACHED_FRAMES`]).
pub fn steady_image_id(salt: u32, count: u32) -> u32 {
    0x80_0000 | ((salt & SALT_MASK) << COUNT_BITS) | (count & COUNT_MASK)
}

/// Transient-pose image ID (`0xc0_0000..=0xff_ffff`), disjoint from steady frames, the context ring, and zero.
pub fn transient_image_id(salt: u32, count: u32) -> u32 {
    0xc0_0000 | ((salt & SALT_MASK) << COUNT_BITS) | (count & COUNT_MASK)
}

/// Appends one Kitty graphics command, wrapped in tmux DCS passthrough when `tmux` is true.
pub fn encode_kitty_command(bytes: &mut Vec<u8>, control: &str, payload: &[u8], tmux: bool) {
    if !tmux {
        bytes.extend_from_slice(b"\x1b_G");
        bytes.extend_from_slice(control.as_bytes());
        bytes.push(b';');
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(b"\x1b\\");
        return;
    }
    bytes.extend_from_slice(b"\x1bPtmux;\x1b\x1b_G");
    for &byte in control.as_bytes().iter().chain([&b';']).chain(payload) {
        if byte == 0x1b {
            bytes.push(0x1b);
        }
        bytes.push(byte);
    }
    bytes.extend_from_slice(b"\x1b\x1b\\\x1b\\");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Drawn {
    target: KittyTarget,
    too_large: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SteadyKey {
    state: ActivityState,
    ink: Color,
    background: Color,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PoseKey {
    field: FieldKey,
    ink: Color,
    background: Color,
}

#[derive(Clone, Debug, Default)]
struct Upload {
    ids: Vec<u32>,
    ready: bool,
}

/// Uploaded Living 3×3 frames for one terminal, tracked so every ID is deleted with `d=I` on hide, resize, or drop.
/// Deleted IDs move to `pending_delete` before flushing so a rejected write never corrupts `uploads` or drops IDs.
pub struct ActivitySprites {
    app: App,
    epoch: Instant,
    ticker: Rc<Ticker>,
    salt: u32,
    next_steady: Cell<u32>,
    next_transient: Cell<u32>,
    drawn: RefCell<Option<Drawn>>,
    uploads: RefCell<Vec<(SteadyKey, Upload)>>,
    poses: RefCell<VecDeque<(PoseKey, u32)>>,
    pending_delete: RefCell<Vec<(u32, bool)>>,
    active: Cell<usize>,
}

impl ActivitySprites {
    pub fn new(app: &App) -> Self {
        Self {
            app: app.clone(),
            epoch: app.now(),
            ticker: Ticker::new(app),
            salt: new_instance_salt(),
            next_steady: Cell::new(0),
            next_transient: Cell::new(0),
            drawn: RefCell::new(None),
            uploads: RefCell::default(),
            poses: RefCell::default(),
            pending_delete: RefCell::default(),
            active: Cell::new(0),
        }
    }

    /// Elapsed duration since this atlas's shared epoch (used to lockstep steady spinner phases across all views).
    pub fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.epoch)
    }

    /// Shared loop phase (`0.0..1.0`) for `state` at `now`, identical for every subscriber on this atlas.
    pub fn phase(&self, state: ActivityState, now: Instant) -> f64 {
        let ms = self.elapsed(now).as_secs_f64() * 1000.0;
        let phase = (ms / state.period()).rem_euclid(1.0);
        if phase.is_finite() { phase } else { 0.0 }
    }

    /// Quantized steady frame index for `state` at `now`.
    pub fn frame_index(&self, state: ActivityState, now: Instant) -> usize {
        frame_at(state, self.phase(state, now))
    }

    /// Subscribes `callback` to the single shared 30 fps ticker. Returning `false` or dropping the returned
    /// [`ActivityTick`] unsubscribes; when no subscribers remain (or animations are off), the timer stops.
    pub fn subscribe(&self, callback: impl FnMut(&mut Cx<'_>) -> bool + 'static) -> ActivityTick {
        self.ticker.subscribe(callback)
    }

    /// Marks one visible indicator as using this atlas.
    pub fn acquire(&self) {
        self.active.set(self.active.get().saturating_add(1));
    }

    /// Releases one indicator; when the last leaves, queues every uploaded image for `d=I` deletion and flushes.
    /// Returns `true` when no active indicators remain AND all deletions have been flushed.
    pub fn release(&self) -> bool {
        let next = self.active.get().saturating_sub(1);
        self.active.set(next);
        next == 0 && self.clear()
    }

    /// Whether any indicator currently holds an active claim on this atlas.
    pub fn is_active(&self) -> bool {
        self.active.get() > 0
    }

    /// Whether any `d=I` deletions remain queued after a backpressured or failed session write.
    pub fn has_pending_deletes(&self) -> bool {
        !self.pending_delete.borrow().is_empty()
    }

    /// Retries flushing queued `d=I` deletions to the session, returning `true` once all have been written.
    pub fn flush_pending(&self) -> bool {
        let mut pending = self.pending_delete.borrow_mut();
        if pending.is_empty() {
            return true;
        }
        let limit = write_limit(&self.app);
        let mut batch = Vec::new();
        let mut flushed = 0;
        for (index, &(id, tmux)) in pending.iter().enumerate() {
            let before = batch.len();
            delete(&mut batch, id, tmux);
            if before > 0 && batch.len() > limit {
                batch.truncate(before);
                if self.app.session().write(&batch).is_err() {
                    pending.drain(..flushed);
                    return false;
                }
                flushed = index;
                batch.clear();
                delete(&mut batch, id, tmux);
            }
        }
        if !batch.is_empty() && self.app.session().write(&batch).is_err() {
            pending.drain(..flushed);
            return false;
        }
        pending.clear();
        true
    }

    /// Syncs cell size and (when `preload` is true) uploads the next chunk of `state`'s steady loop for `colors`.
    pub fn pump(
        &self,
        state: ActivityState,
        colors: ActivityColors,
        target: Option<KittyTarget>,
        preload: bool,
    ) -> bool {
        let (neutral, warning, _) = colors.palette();
        let ink = if state.warning() { warning } else { neutral };
        self.pump_colored(state, ink, colors.background, target, preload)
    }

    /// Syncs cell size and (when `preload` is true) uploads the next chunk of `(state, ink, background)`'s steady loop.
    pub fn pump_colored(
        &self,
        state: ActivityState,
        ink: Color,
        background: Color,
        target: Option<KittyTarget>,
        preload: bool,
    ) -> bool {
        let Some(mut drawn) = self.sync_drawn(target) else { return false };
        if drawn.too_large {
            return false;
        }
        if !preload {
            return true;
        }
        let state = state.normalized();
        let key = SteadyKey { state, ink, background };
        let total = frames_for(state);
        let limit = write_limit(&self.app);
        let mut uploads = self.uploads.borrow_mut();
        if let Some(pos) = uploads.iter().position(|(existing, _)| *existing == key) {
            let entry = uploads.remove(pos);
            uploads.push(entry);
        } else {
            let reserved = |existing: &SteadyKey, upload: &Upload| upload.ids.len().max(frames_for(existing.state));
            let mut total_frames: usize = uploads.iter().map(|(existing, upload)| reserved(existing, upload)).sum();
            let mut evicted_any = false;
            while !uploads.is_empty() && (uploads.len() >= MAX_CACHED_LOOPS || total_frames + total > MAX_CACHED_FRAMES)
            {
                let (evicted_key, evicted) = uploads.remove(0);
                total_frames = total_frames.saturating_sub(reserved(&evicted_key, &evicted));
                self.pending_delete.borrow_mut().extend(evicted.ids.into_iter().map(|id| (id, drawn.target.tmux)));
                evicted_any = true;
            }
            if evicted_any && !self.flush_pending() {
                return false;
            }
            uploads.push((key, Upload::default()));
        }
        let (mut sent_now, mut written) = (0, 0);
        loop {
            let sent = uploads.last().map_or(total, |(_, upload)| upload.ids.len());
            if sent >= total || sent_now >= FRAMES_PER_PUMP || written >= limit / 4 {
                break;
            }
            let Some(id) = self.alloc_steady_id(&uploads, &self.pending_delete.borrow()) else { break };
            let field = state.field(sent as f64 / total as f64);
            let mut bytes =
                Vec::with_capacity(usize::from(drawn.target.cell.0) * usize::from(drawn.target.cell.1) * 6 + 256);
            place_image(&mut bytes, id, drawn.target, &rasterize(drawn.target.cell, field, ink, background));
            if bytes.len() > limit {
                drawn.too_large = true;
                *self.drawn.borrow_mut() = Some(drawn);
                return false;
            }
            if self.app.session().write(&bytes).is_err() {
                break;
            }
            let (_, upload) = uploads.last_mut().expect("active upload entry present");
            upload.ids.push(id);
            upload.ready = upload.ids.len() == total;
            sent_now += 1;
            written += bytes.len();
        }
        true
    }

    /// Returns `(placeholder_cell, fg_color)` for a steady `state` sampled at `phase` (`0.0..1.0`) with optional
    /// perceptual brightness `scale` (`1.0` normal, `0.42` dimmed behind a modal backdrop).
    pub fn steady_placeholder(
        &self,
        state: ActivityState,
        phase: f64,
        ink: Color,
        background: Color,
        scale: f64,
    ) -> Option<(&'static str, Color)> {
        // Quantize to the shared steady frame grid so every row hits one single transient pose during warmup too.
        let count = frames_for(state);
        let quantized = frame_at(state, phase) as f64 / count as f64;
        let mut frame = ActivityFrame::steady(state, quantized);
        frame.set_mark_scale(scale);
        let id = self.activity_colored(&frame, ink, background)?;
        Some((PLACEHOLDER_CELL, placeholder_color(id)))
    }

    /// Returns the Kitty image ID for `frame` using `colors`, or `None` to draw the ANSI fallback.
    pub(super) fn activity(&self, frame: &ActivityFrame<'_>, colors: ActivityColors) -> Option<u32> {
        let (neutral, warning, _) = colors.palette();
        let ink = if frame.state.warning() { warning } else { neutral };
        self.activity_colored(frame, ink, colors.background)
    }

    fn activity_colored(&self, frame: &ActivityFrame<'_>, ink: Color, background: Color) -> Option<u32> {
        let drawn = (*self.drawn.borrow())?;
        if drawn.too_large || !self.flush_pending() {
            return None;
        }
        if frame.is_steady() {
            let state = frame.state.normalized();
            let key = SteadyKey { state, ink, background };
            let uploads = self.uploads.borrow();
            let expected = frames_for(state);
            if let Some((_, upload)) = uploads
                .iter()
                .find(|(existing, upload)| *existing == key && upload.ready && upload.ids.len() == expected)
            {
                return upload.ids.get(frame_at(state, frame.phase())).copied();
            }
        }
        let field = if frame.is_steady_pose() {
            let state = frame.state.normalized();
            let quantized = frame_at(state, frame.phase()) as f64 / frames_for(state) as f64;
            let mut steady = ActivityFrame::steady(state, quantized);
            steady.set_mark_scale(frame.mark_scale());
            steady.field()
        } else {
            frame.field()
        };
        let key = PoseKey { field: field.key(), ink, background };
        let mut poses = self.poses.borrow_mut();
        if let Some(pos) = poses.iter().position(|(pose, _)| *pose == key)
            && let Some(entry) = poses.remove(pos)
        {
            let id = entry.1;
            poses.push_back(entry);
            return Some(id);
        }
        if poses.len() >= TRANSIENT_POSES
            && let Some((_, old)) = poses.pop_front()
        {
            self.pending_delete.borrow_mut().push((old, drawn.target.tmux));
            if !self.flush_pending() {
                return None;
            }
        }
        let id = self.alloc_transient_id(&poses, &self.pending_delete.borrow())?;
        let mut bytes = Vec::new();
        place_image(&mut bytes, id, drawn.target, &rasterize(drawn.target.cell, field, ink, background));
        if bytes.len() > write_limit(&self.app) {
            return None;
        }
        self.app.session().write(&bytes).ok()?;
        poses.push_back((key, id));
        Some(id)
    }

    /// Moves every tracked image to `pending_delete` and attempts to flush via the session.
    /// Returns `true` when all `d=I` deletions have been written.
    pub fn clear(&self) -> bool {
        self.queue_all_for_delete();
        self.flush_pending()
    }

    /// Drains all tracked and pending `d=I` commands for callers flushing straight to a local TTY after `App::run`
    /// closes the session.
    pub fn take_deletions(&self) -> Vec<u8> {
        self.queue_all_for_delete();
        let mut bytes = Vec::new();
        for (id, tmux) in self.pending_delete.borrow_mut().drain(..) {
            delete(&mut bytes, id, tmux);
        }
        bytes
    }

    /// The cell size the currently tracked images were drawn at, if any (held across resize while resolution reloads).
    pub fn cell(&self) -> Option<(u16, u16)> {
        self.drawn.borrow().map(|drawn| drawn.target.cell)
    }

    /// Called after an external program returns from the alternate screen: deletes images and drops tracking for
    /// non-tmux alternate-screen images even if the queue is busy (inside tmux the outer terminal keeps them).
    pub fn lost(&self) {
        if !self.clear() {
            self.pending_delete.borrow_mut().retain(|&(_, tmux)| tmux);
        }
    }

    fn queue_all_for_delete(&self) {
        let Some(drawn) = self.drawn.borrow_mut().take() else { return };
        let tmux = drawn.target.tmux;
        let mut pending = self.pending_delete.borrow_mut();
        for (_, upload) in self.uploads.borrow_mut().drain(..) {
            pending.extend(upload.ids.into_iter().map(|id| (id, tmux)));
        }
        for (_, id) in self.poses.borrow_mut().drain(..) {
            pending.push((id, tmux));
        }
    }

    fn sync_drawn(&self, target: Option<KittyTarget>) -> Option<Drawn> {
        let Some(target) = target.and_then(KittyTarget::valid) else {
            let _ = self.clear();
            return None;
        };
        let current = *self.drawn.borrow();
        if current.is_some_and(|drawn| drawn.target == target) {
            return self.flush_pending().then_some(current).flatten();
        }
        if !self.clear() {
            return None;
        }
        let next = Drawn { target, too_large: false };
        *self.drawn.borrow_mut() = Some(next);
        Some(next)
    }
}

impl Drop for ActivitySprites {
    fn drop(&mut self) {
        self.ticker.stop_all();
        let _ = self.clear();
    }
}

fn write_limit(app: &App) -> usize {
    app.session().write_limit().map_or(1 << 20, |limit| usize::try_from(limit).unwrap_or(usize::MAX)).max(128)
}

fn delete(bytes: &mut Vec<u8>, id: u32, tmux: bool) {
    encode_kitty_command(bytes, &format!("a=d,d=I,i={id},q=2"), b"", tmux);
}

impl ActivitySprites {
    fn alloc_steady_id(&self, uploads: &[(SteadyKey, Upload)], pending: &[(u32, bool)]) -> Option<u32> {
        for _ in 0..COUNT_SLOTS {
            let count = self.next_steady.get();
            self.next_steady.set(count.wrapping_add(1));
            let id = steady_image_id(self.salt, count);
            if !uploads.iter().any(|(_, upload)| upload.ids.contains(&id))
                && !pending.iter().any(|&(queued, _)| queued == id)
            {
                return Some(id);
            }
        }
        None
    }

    fn alloc_transient_id(&self, poses: &VecDeque<(PoseKey, u32)>, pending: &[(u32, bool)]) -> Option<u32> {
        for _ in 0..COUNT_SLOTS {
            let count = self.next_transient.get();
            self.next_transient.set(count.wrapping_add(1));
            let id = transient_image_id(self.salt, count);
            if !poses.iter().any(|(_, live)| *live == id) && !pending.iter().any(|&(queued, _)| queued == id) {
                return Some(id);
            }
        }
        None
    }
}

fn frames_for(state: ActivityState) -> usize {
    (state.period() / 33.0).round().clamp(12.0, 96.0) as usize
}

fn frame_at(state: ActivityState, phase: f64) -> usize {
    let count = frames_for(state);
    (phase.rem_euclid(1.0) * count as f64).round() as usize % count
}

fn place_image(bytes: &mut Vec<u8>, id: u32, target: KittyTarget, rgba: &[u8]) {
    let (width, height) = target.cell;
    let payload = base64::engine::general_purpose::STANDARD.encode(rgba);
    let chunks: Vec<&[u8]> = payload.as_bytes().chunks(4096).collect();
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index + 1 < chunks.len());
        let control =
            if index == 0 { format!("a=t,q=2,f=32,s={width},v={height},i={id},m={more}") } else { format!("m={more}") };
        encode_kitty_command(bytes, &control, chunk, target.tmux);
    }
    encode_kitty_command(bytes, &format!("a=p,U=1,q=2,i={id},c=1,r=1"), b"", target.tmux);
}

fn luma_linear(color: Color) -> f64 {
    0.2126 * srgb_to_linear(f64::from(color.r) / 255.0)
        + 0.7152 * srgb_to_linear(f64::from(color.g) / 255.0)
        + 0.0722 * srgb_to_linear(f64::from(color.b) / 255.0)
}

/// Solves straight RGBA alpha so linear-light compositing (Ghostty) lands on the perceptual sRGB mix `p` between
/// `background` and `foreground`, on both dark and light themes.
fn perceptual_alpha(p: f64, background: Color, foreground: Color) -> f64 {
    let p = if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.0 };
    if p <= 0.0 {
        return 0.0;
    }
    let (bg_l, fg_l) = (luma_linear(background), luma_linear(foreground));
    if (fg_l - bg_l).abs() < 1e-6 {
        return p;
    }
    let (bg_s, fg_s) = (linear_to_srgb(bg_l), linear_to_srgb(fg_l));
    let target_l = srgb_to_linear(bg_s + (fg_s - bg_s) * p);
    ((target_l - bg_l) / (fg_l - bg_l)).clamp(0.0, 1.0)
}

/// Rasterizes the 3×3 Micro grid as straight RGBA with 4×4 supersampling and perceptual-to-linear alpha.
fn rasterize(cell: (u16, u16), field: Field, color: Color, background: Color) -> Vec<u8> {
    let (width, height) = (usize::from(cell.0), usize::from(cell.1));
    let mut pixels = vec![0; width * height * 4];
    let cell_w = f64::from(cell.0);
    let cell_h = f64::from(cell.1);
    let centre = (cell_w / 2.0, cell_h * Y_OPT);
    let side = cell_w.min(2.0 * centre.1.min(cell_h - centre.1));
    let scale = side / 16.0;
    for gy in -1..=1_i32 {
        for gx in -1..=1_i32 {
            let p = field.dots[((gy + 1) * 3 + gx + 1) as usize];
            if p <= 0.0 {
                continue;
            }
            let alpha = perceptual_alpha(p, background, color);
            let energy = ((p - P_FLOOR) / (P_PEAK - P_FLOOR)).clamp(0.0, 1.0);
            let half = (HALF_REST + (HALF_PEAK - HALF_REST) * energy) * scale;
            let radius = half * RADIUS_RATIO;
            let cx = centre.0 + f64::from(gx) * PITCH * scale;
            let cy = centre.1 + f64::from(gy) * PITCH * scale;
            let y0 = (cy - half).max(0.0) as usize;
            let y1 = height.min((cy + half).ceil().max(0.0) as usize);
            let x0 = (cx - half).max(0.0) as usize;
            let x1 = width.min((cx + half).ceil().max(0.0) as usize);
            for y in y0..y1 {
                for x in x0..x1 {
                    let mut hits = 0;
                    for sy in 0..4 {
                        for sx in 0..4 {
                            let dx = x as f64 + (f64::from(sx) + 0.5) / 4.0 - cx;
                            let dy = y as f64 + (f64::from(sy) + 0.5) / 4.0 - cy;
                            hits += i32::from(round_box(dx, dy, half, radius) <= 0.0);
                        }
                    }
                    if hits == 0 {
                        continue;
                    }
                    // Linear-light compositing takes raw SSAA coverage directly without sRGB fattening.
                    let coverage = f64::from(hits) / 16.0;
                    let at = (y * width + x) * 4;
                    let a = (coverage * alpha * f64::from(color.a)).round().clamp(0.0, 255.0) as u8;
                    if a > pixels[at + 3] {
                        pixels[at..at + 4].copy_from_slice(&[color.r, color.g, color.b, a]);
                    }
                }
            }
        }
    }
    pixels
}

fn round_box(x: f64, y: f64, half: f64, radius: f64) -> f64 {
    let (qx, qy) = (x.abs() - half + radius, y.abs() - half + radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}
