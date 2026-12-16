//! Living 3×3 micro-grid uploaded as Kitty `U=1` Unicode placeholders (swap mode plus bounded transient morph poses).

use super::activity::{ActivityColors, ActivityFrame, ActivityState, Field, FieldKey, MICRO_SPEED};
use crate::theme::linear_to_srgb;
use base64::Engine;
use opencode_util::rng::SplitMix64;
use opentui::App;
use opentui::style::Color;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Maximum steady frames uploaded per pump call so initial warmup stays gentle over slow links.
const FRAMES_PER_PUMP: usize = 12;
/// Cached steady activity loops; LRU-evicted with `d=I` when exceeded.
const MAX_CACHED_STATES: usize = 8;
/// Bounded cache for one-shot morph, fade, warmup, and static (`animations: false`) poses.
const TRANSIENT_POSES: usize = 24;
/// Settled Micro 3×3 geometry (2.55 px rounded dots at a 10 px cell width, centred optically at 56%).
const Y_OPT: f64 = 0.56;
const PITCH: f64 = 5.5;
const HALF: f64 = 2.04;
const RADIUS: f64 = 0.94;
const EDGE_CORRECTION: f64 = 0.16;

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
/// (1024 slots, above the worst-case 8-state cache of 602 frames).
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
    ink: Color,
    warning: Color,
    light: bool,
    target: KittyTarget,
    too_large: bool,
}

#[derive(Clone, Debug, Default)]
struct Upload {
    ids: Vec<u32>,
    ready: bool,
}

/// Uploaded Living 3×3 frames for one terminal, tracked so every ID is deleted with `d=I` on hide, change, or drop.
/// Deleted IDs move to `pending_delete` before flushing so a rejected write never corrupts `uploads` or drops IDs.
pub struct ActivitySprites {
    app: App,
    salt: u32,
    next_steady: Cell<u32>,
    next_transient: Cell<u32>,
    drawn: RefCell<Option<Drawn>>,
    uploads: RefCell<Vec<(ActivityState, Upload)>>,
    poses: RefCell<VecDeque<(FieldKey, u32)>>,
    pending_delete: RefCell<Vec<(u32, bool)>>,
    active: Cell<usize>,
}

impl ActivitySprites {
    pub fn new(app: &App) -> Self {
        Self {
            app: app.clone(),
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

    /// Syncs palette/cell size and (when `preload` is true) uploads the next chunk of `state`'s steady loop.
    /// Returns `true` only when the atlas is ready to render placeholders matching `colors` and `target`.
    pub(super) fn pump(
        &self,
        state: ActivityState,
        colors: ActivityColors,
        target: Option<KittyTarget>,
        preload: bool,
    ) -> bool {
        let Some(mut drawn) = self.sync_drawn(colors, target) else { return false };
        if drawn.too_large {
            return false;
        }
        if !preload {
            return true;
        }
        let state = state.normalized();
        let limit = write_limit(&self.app);
        let mut uploads = self.uploads.borrow_mut();
        if let Some(pos) = uploads.iter().position(|(key, _)| *key == state) {
            let entry = uploads.remove(pos);
            uploads.push(entry);
        } else {
            if uploads.len() >= MAX_CACHED_STATES {
                let (_, evicted) = uploads.remove(0);
                let mut pending = self.pending_delete.borrow_mut();
                pending.extend(evicted.ids.into_iter().map(|id| (id, drawn.target.tmux)));
                drop(pending);
                if !self.flush_pending() {
                    return false;
                }
            }
            uploads.push((state, Upload::default()));
        }
        let total = frames_for(state);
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
            place_image(&mut bytes, id, drawn.target, &rasterize(drawn, field));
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

    /// Returns the Kitty image ID for `frame`, or `None` to draw the ANSI fallback.
    pub(super) fn activity(&self, frame: &ActivityFrame<'_>) -> Option<u32> {
        let drawn = (*self.drawn.borrow())?;
        if drawn.too_large || !self.flush_pending() {
            return None;
        }
        if frame.opacity >= 1.0 && frame.progress >= 1.0 {
            let state = frame.state.normalized();
            let uploads = self.uploads.borrow();
            let expected = frames_for(state);
            if let Some((_, upload)) =
                uploads.iter().find(|(key, upload)| *key == state && upload.ready && upload.ids.len() == expected)
            {
                return upload.ids.get(frame_at(state, frame.phase())).copied();
            }
        }
        let field = frame.field();
        let key = field.key();
        let mut poses = self.poses.borrow_mut();
        if let Some((_, id)) = poses.iter().find(|(pose, _)| *pose == key) {
            return Some(*id);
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
        place_image(&mut bytes, id, drawn.target, &rasterize(drawn, field));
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

    fn sync_drawn(&self, colors: ActivityColors, target: Option<KittyTarget>) -> Option<Drawn> {
        let Some(target) = target.and_then(KittyTarget::valid) else {
            let _ = self.clear();
            return None;
        };
        let (ink, warning, light) = colors.palette();
        let current = *self.drawn.borrow();
        let same = current.is_some_and(|drawn| {
            drawn.ink == ink && drawn.warning == warning && drawn.light == light && drawn.target == target
        });
        if same {
            return self.flush_pending().then_some(current).flatten();
        }
        if !self.clear() {
            return None;
        }
        let next = Drawn { ink, warning, light, target, too_large: false };
        *self.drawn.borrow_mut() = Some(next);
        Some(next)
    }
}

impl Drop for ActivitySprites {
    fn drop(&mut self) {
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
    fn alloc_steady_id(&self, uploads: &[(ActivityState, Upload)], pending: &[(u32, bool)]) -> Option<u32> {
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

    fn alloc_transient_id(&self, poses: &VecDeque<(FieldKey, u32)>, pending: &[(u32, bool)]) -> Option<u32> {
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
    // Stretch frame gaps with the 0.67× cycle so the calmer pace needs no extra uploads.
    (state.period() / (30.0 / MICRO_SPEED)).round().max(1.0) as usize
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

/// Rasterizes the 3×3 Micro grid as straight RGBA with 4×4 supersampling and gentler edge gamma correction.
fn rasterize(drawn: Drawn, field: Field) -> Vec<u8> {
    let (width, height) = (usize::from(drawn.target.cell.0), usize::from(drawn.target.cell.1));
    let mut pixels = vec![0; width * height * 4];
    let cell_w = f64::from(drawn.target.cell.0);
    let cell_h = f64::from(drawn.target.cell.1);
    let centre = (cell_w / 2.0, cell_h * Y_OPT);
    let side = cell_w.min(2.0 * centre.1.min(cell_h - centre.1));
    let scale = side / 16.0;
    let (half, radius) = (HALF * scale, RADIUS * scale);
    let color = if field.warning { drawn.warning } else { drawn.ink };
    for gy in -1..=1_i32 {
        for gx in -1..=1_i32 {
            let alpha = field.dots[((gy + 1) * 3 + gx + 1) as usize];
            if alpha <= 0.0 {
                continue;
            }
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
                    let mut coverage = f64::from(hits) / 16.0;
                    // Partial gamma correction preserves gaps between neighbouring dots at 1× DPI.
                    let corrected =
                        if drawn.light { 1.0 - linear_to_srgb(1.0 - coverage) } else { linear_to_srgb(coverage) };
                    coverage += EDGE_CORRECTION * (corrected - coverage);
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
