//! STL (3D mesh) previews in the Files panel: extension detection, bounded parsing of ASCII and
//! binary STL files, a CPU rasterizer that shades the mesh into RGBA pixels, the per-file view
//! state (mesh + drag-to-rotate angles), the rotation stage, and the background worker that
//! re-renders a rotated view. The rendered RGBA feeds the existing image pipeline
//! (`ImageCache::rgba`), so an STL preview gets the image stage's fit, eviction and memory budgets
//! for free; drag rotation asks [`Renders`] for one more render and the newest angle always wins.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use opencode_ui::palette::Pal;
use rune::{Drag, El, ImageCache, Phase, SurfaceFit, Waker, el};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{FilesHost, SessionFiles};

#[cfg(not(target_arch = "wasm32"))]
mod gpu;

/// Maximum STL payload parsed and previewed (64 MiB native / 64 MiB wasm32).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_STL_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
pub const MAX_STL_BYTES: usize = 64 * 1024 * 1024;

/// Maximum triangles parsed into a previewable mesh; beyond it the file shows the fallback stage.
pub const MAX_STL_TRIANGLES: usize = 1_000_000;

/// The opening view's angles: a three-quarter turn showing two faces, tilted to show the top.
pub const DEFAULT_YAW: f32 = 0.62;
pub const DEFAULT_PITCH: f32 = 0.38;

/// Radians one dragged point turns the model.
const ROTATE_SENSITIVITY: f32 = 0.008;
/// How far the pitch may tilt before the model is seen edge-on.
const PITCH_LIMIT: f32 = 1.5;

/// Whether `path` names an `.stl` mesh file (non-empty stem, case-insensitive extension).
pub fn is_stl(path: &str) -> bool {
    opencode_kit::path::basename(path)
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("stl"))
}

/// Why an STL cannot be previewed: beyond the size or triangle caps, or not a readable mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    TooLarge,
    Malformed,
}

/// One triangle: its three corners in winding order and the outward face normal.
#[derive(Clone, Copy)]
struct Tri {
    v: [[f32; 3]; 3],
    n: [f32; 3],
}

/// A parsed mesh, centered and sized for the camera, with its winding fixed so faces point out.
pub struct Mesh {
    tris: Vec<Tri>,
    radius: f32,
}

impl Mesh {
    /// Whether the mesh holds no triangles.
    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    /// The mesh's bounding radius around its centered origin.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn radius(&self) -> f32 {
        self.radius
    }

    /// Each triangle's corners in winding order with its outward face normal.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn faces(&self) -> impl ExactSizeIterator<Item = ([[f32; 3]; 3], [f32; 3])> + '_ {
        self.tris.iter().map(|t| (t.v, t.n))
    }
}

/// Parses ASCII or binary STL `bytes` into a [`Mesh`], rejecting files beyond the size and
/// triangle caps or that hold no readable facet.
pub fn parse(bytes: &[u8]) -> Result<Mesh, ParseError> {
    if bytes.len() > MAX_STL_BYTES {
        return Err(ParseError::TooLarge);
    }
    match parse_binary(bytes) {
        Some(result) => result,
        None => parse_ascii(bytes),
    }
}

/// The binary STL layout: an 80-byte header, a little-endian triangle count, then 50 bytes per
/// triangle (normal, three corners, an attribute). `None` when the layout doesn't fit the file
/// exactly, which leaves ASCII as the only reading left.
fn parse_binary(bytes: &[u8]) -> Option<Result<Mesh, ParseError>> {
    if bytes.len() < 84 {
        return None;
    }
    let count = u32::from_le_bytes(bytes[80..84].try_into().ok()?) as usize;
    let expected = 84usize.checked_add(count.checked_mul(50)?)?;
    if expected != bytes.len() {
        return None;
    }
    if count > MAX_STL_TRIANGLES {
        return Some(Err(ParseError::TooLarge));
    }
    let mut tris = Vec::with_capacity(count);
    for i in 0..count {
        let off = 84 + i * 50;
        let chunk = &bytes[off..off + 50];
        // Every 50-byte chunk is whole: `expected == bytes.len()` above pins the file's length.
        let float = |j: usize| {
            let o = j * 4;
            f32::from_le_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]])
        };
        let v = [
            [float(3), float(4), float(5)],
            [float(6), float(7), float(8)],
            [float(9), float(10), float(11)],
        ];
        if !v.iter().flatten().all(|c| c.is_finite()) {
            return Some(Err(ParseError::Malformed));
        }
        tris.push(Tri { v, n: [0.0; 3] });
    }
    Some(Ok(finish(tris)))
}

/// The ASCII layout: `vertex x y z` lines inside facet loops. Keywords are matched
/// case-insensitively; everything else (solids, facets, normals, comments) is skipped.
fn parse_ascii(bytes: &[u8]) -> Result<Mesh, ParseError> {
    let text = String::from_utf8_lossy(bytes);
    let mut tris: Vec<Tri> = Vec::new();
    let mut cur: [[f32; 3]; 3] = [[0.0; 3]; 3];
    let mut filled = 0usize;
    for line in text.lines() {
        let line = line.trim();
        let Some(word) = line.get(..6) else { continue };
        if !word.eq_ignore_ascii_case("vertex") {
            continue;
        }
        let mut nums = line[6..].split_whitespace();
        let (Some(x), Some(y), Some(z)) = (nums.next(), nums.next(), nums.next()) else {
            return Err(ParseError::Malformed);
        };
        let float = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
        let (Some(x), Some(y), Some(z)) = (float(x), float(y), float(z)) else {
            return Err(ParseError::Malformed);
        };
        cur[filled] = [x, y, z];
        filled += 1;
        if filled < 3 {
            continue;
        }
        tris.push(Tri { v: cur, n: [0.0; 3] });
        filled = 0;
        if tris.len() > MAX_STL_TRIANGLES {
            return Err(ParseError::TooLarge);
        }
    }
    if tris.is_empty() {
        return Err(ParseError::Malformed);
    }
    Ok(finish(tris))
}

/// Computes each triangle's outward face normal, fixes an inverted winding by the signed volume,
/// and centers the mesh on its bounding-box center at its bounding radius.
fn finish(mut tris: Vec<Tri>) -> Mesh {
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    let mut volume = 0.0f64;
    for t in &tris {
        for c in t.v {
            for k in 0..3 {
                min[k] = min[k].min(c[k]);
                max[k] = max[k].max(c[k]);
            }
        }
        volume += f64::from(t.v[0][0] * cross(
            [t.v[1][0] - t.v[0][0], t.v[1][1] - t.v[0][1], t.v[1][2] - t.v[0][2]],
            [t.v[2][0] - t.v[0][0], t.v[2][1] - t.v[0][1], t.v[2][2] - t.v[0][2]],
        )[0]);
    }
    if volume < 0.0 {
        for t in &mut tris {
            t.v.swap(1, 2);
        }
    }
    let center = [(min[0] + max[0]) / 2.0, (min[1] + max[1]) / 2.0, (min[2] + max[2]) / 2.0];
    let mut radius = 0.0f32;
    for t in &mut tris {
        for c in &mut t.v {
            for k in 0..3 {
                c[k] -= center[k];
            }
        }
        t.n = {
            let e1 = [t.v[1][0] - t.v[0][0], t.v[1][1] - t.v[0][1], t.v[1][2] - t.v[0][2]];
            let e2 = [t.v[2][0] - t.v[0][0], t.v[2][1] - t.v[0][1], t.v[2][2] - t.v[0][2]];
            let n = cross(e1, e2);
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len > 1e-12 {
                [n[0] / len, n[1] / len, n[2] / len]
            } else {
                [0.0; 3]
            }
        };
        for c in &t.v {
            let d2 = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
            radius = radius.max(d2);
        }
    }
    Mesh { tris, radius }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// The key light's direction in view space: from the upper left, toward the camera.
pub(crate) const KEY_LIGHT: [f32; 3] = [-0.5, 0.62, -0.6];
/// The fill light's direction: from the lower right, dimmer, softening the key's shadows.
pub(crate) const FILL_LIGHT: [f32; 3] = [0.66, -0.36, -0.66];
pub(crate) const AMBIENT: f32 = 0.24;
pub(crate) const KEY_STRENGTH: f32 = 0.72;
pub(crate) const FILL_STRENGTH: f32 = 0.3;
/// The model's neutral grey-blue ground colour.
pub(crate) const BASE_COLOR: [f32; 3] = [0.76, 0.78, 0.81];

/// Renders `mesh` from `yaw` (around the vertical axis) and `pitch` (around the horizontal) into
/// a `width` x `height` RGBA buffer: perspective-projected, fit with a margin, flat-shaded with a
/// key and a fill light over a transparent ground, occluded by a z-buffer. Runs on a background
/// worker, never the UI thread.
pub fn render(mesh: &Mesh, yaw: f32, pitch: f32, width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = vec![0u8; w * h * 4];
    if mesh.tris.is_empty() || w < 2 || h < 2 || !mesh.radius.is_finite() || mesh.radius <= 0.0 {
        return rgba;
    }
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    // The camera sits at `-dist` looking toward the origin; every point keeps a positive depth.
    let dist = mesh.radius * 2.8 + 1e-3;
    let margin = 0.06 * (w.min(h) as f32);
    // Pass 1: rotate, project, and bound the model's screen extent.
    let mut proj: Vec<[f32; 3]> = vec![[0.0; 3]; mesh.tris.len() * 3];
    let mut bx0 = f32::MAX;
    let mut bx1 = f32::MIN;
    let mut by0 = f32::MAX;
    let mut by1 = f32::MIN;
    for (ti, t) in mesh.tris.iter().enumerate() {
        for k in 0..3 {
            let p = t.v[k];
            let (x1, z1) = (p[0] * cos_yaw + p[2] * sin_yaw, -p[0] * sin_yaw + p[2] * cos_yaw);
            let y2 = p[1] * cos_pitch - z1 * sin_pitch;
            let z2 = p[1] * sin_pitch + z1 * cos_pitch;
            let depth = dist + z2;
            let inv = 1.0 / depth;
            let (sx, sy) = (x1 * inv, -y2 * inv);
            proj[ti * 3 + k] = [sx, sy, depth];
            bx0 = bx0.min(sx);
            bx1 = bx1.max(sx);
            by0 = by0.min(sy);
            by1 = by1.max(sy);
        }
    }
    let (bw, bh) = (bx1 - bx0, by1 - by0);
    if !bw.is_finite() || !bh.is_finite() || bw <= 1e-9 || bh <= 1e-9 {
        return rgba;
    }
    let fit = ((w as f32 - 2.0 * margin).max(1.0) / bw).min((h as f32 - 2.0 * margin).max(1.0) / bh);
    let ox = (w as f32 - bw * fit) / 2.0 - bx0 * fit;
    let oy = (h as f32 - bh * fit) / 2.0 - by0 * fit;
    // Pass 2: rasterize with a z-buffer, flat-shading each triangle once.
    let mut zbuf = vec![f32::MAX; w * h];
    let w_f = w as f32;
    let h_f = h as f32;
    for (ti, t) in mesh.tris.iter().enumerate() {
        let corners = [
            [proj[ti * 3][0] * fit + ox, proj[ti * 3][1] * fit + oy, proj[ti * 3][2]],
            [proj[ti * 3 + 1][0] * fit + ox, proj[ti * 3 + 1][1] * fit + oy, proj[ti * 3 + 1][2]],
            [proj[ti * 3 + 2][0] * fit + ox, proj[ti * 3 + 2][1] * fit + oy, proj[ti * 3 + 2][2]],
        ];
        let (x0, y0, z0) = (corners[0][0], corners[0][1], corners[0][2]);
        let (x1, y1, z1) = (corners[1][0], corners[1][1], corners[1][2]);
        let (x2, y2, z2) = (corners[2][0], corners[2][1], corners[2][2]);
        let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
        if area.abs() < 1e-9 {
            continue;
        }
        let inv_area = 1.0 / area;
        let min_x = x0.min(x1).min(x2).max(0.0).floor() as usize;
        let max_x = x0.max(x1).max(x2).min(w_f - 1.0).ceil() as usize;
        let min_y = y0.min(y1).min(y2).max(0.0).floor() as usize;
        let max_y = y0.max(y1).max(y2).min(h_f - 1.0).ceil() as usize;
        if min_x > max_x || min_y > max_y {
            continue;
        }
        let n = rotate(t.n, sin_yaw, cos_yaw, sin_pitch, cos_pitch);
        let light = AMBIENT
            + KEY_STRENGTH * dot(n, KEY_LIGHT).max(0.0)
            + FILL_STRENGTH * dot(n, FILL_LIGHT).max(0.0);
        let shade = |c: f32| (c * 255.0 + 0.5) as u8;
        let (r, g, b) = (
            shade((BASE_COLOR[0] * light).clamp(0.0, 1.0)),
            shade((BASE_COLOR[1] * light).clamp(0.0, 1.0)),
            shade((BASE_COLOR[2] * light).clamp(0.0, 1.0)),
        );
        for py in min_y..=max_y {
            let cy = py as f32 + 0.5;
            let row = py * w;
            for px in min_x..=max_x {
                let cx = px as f32 + 0.5;
                let e0 = (cx - x2) * (y1 - y2) - (x1 - x2) * (cy - y2);
                let e1 = (cx - x0) * (y2 - y0) - (x2 - x0) * (cy - y0);
                let e2 = (cx - x1) * (y0 - y1) - (x0 - x1) * (cy - y1);
                let (w0, w1, w2) = (e0 * inv_area, e1 * inv_area, e2 * inv_area);
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let depth = z0 * w0 + z1 * w1 + z2 * w2;
                let idx = row + px;
                if depth >= zbuf[idx] {
                    continue;
                }
                zbuf[idx] = depth;
                let o = idx * 4;
                rgba[o] = r;
                rgba[o + 1] = g;
                rgba[o + 2] = b;
                rgba[o + 3] = 255;
            }
        }
    }
    rgba
}

/// Turns a vector by the view's yaw-then-pitch rotation, the same one the corners take.
pub(crate) fn rotate(v: [f32; 3], sin_yaw: f32, cos_yaw: f32, sin_pitch: f32, cos_pitch: f32) -> [f32; 3] {
    let (x1, z1) = (v[0] * cos_yaw + v[2] * sin_yaw, -v[0] * sin_yaw + v[2] * cos_yaw);
    [x1, v[1] * cos_pitch - z1 * sin_pitch, v[1] * sin_pitch + z1 * cos_pitch]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Render pixels per stage point for a file's first frame and the settled view: one render
/// pixel per display pixel at 2x.
pub const FULL_SCALE: f32 = 2.0;
/// Render pixels per stage point while a drag turns the model: a draft at the stage's own
/// resolution, keeping the CPU rasterizer's pixel-bound per-frame cost low enough to track the
/// pointer. The gesture's release re-renders at [`FULL_SCALE`].
const DRAG_SCALE: f32 = 1.0;

/// The render target's size in pixels from the stage's size in points at `scale` render pixels
/// per point, clamped to sane bounds before layout.
pub fn render_size(stage: [f32; 2], scale: f32) -> [u32; 2] {
    let px = |v: f32, lo: f32, hi: f32| (v * scale).round().clamp(lo, hi) as u32;
    [px(stage[0], 320.0, 1920.0), px(stage[1], 240.0, 1440.0)]
}

/// One press's rotation gesture on a file's [`StlView`]: idle between gestures, or turning —
/// `applied` is the pointer travel (`Drag`'s `dx`/`dy`, counted from the press) already applied
/// to the model, and `turned` records whether any move turned at all: a press that never moved
/// needs no final re-render.
#[derive(Clone, Copy)]
enum StlDrag {
    Idle,
    Turning { applied: [f32; 2], turned: bool },
}

/// One open STL's parsed mesh, its file size, and its drag-to-rotate view angles. The angles live
/// in `Cell`s so dragging never invalidates the tracked pane; a landed re-render swaps the image.
pub struct StlView {
    /// The parsed mesh, shared with in-flight re-render requests.
    pub mesh: Arc<Mesh>,
    /// The file's size in bytes, for the toolbar meta and re-rendered frames.
    pub bytes: usize,
    yaw: Cell<f32>,
    pitch: Cell<f32>,
    /// The file's in-progress rotation gesture.
    drag: Cell<StlDrag>,
}

impl StlView {
    /// A new view at the opening angles.
    pub fn new(mesh: Arc<Mesh>, bytes: usize) -> Self {
        Self {
            mesh,
            bytes,
            yaw: Cell::new(DEFAULT_YAW),
            pitch: Cell::new(DEFAULT_PITCH),
            drag: Cell::new(StlDrag::Idle),
        }
    }

    /// Applies one drag's relative travel (points, right/down positive) and returns the new
    /// angles: the model turns with the pointer as if grabbed — a right or down drag brings the
    /// model's front toward the pointer. Yaw turns freely; pitch stops before the model is seen
    /// edge-on. The camera looks from `-dist` toward the origin and the projection flips both
    /// axes' screen signs, so both angles subtract the travel.
    pub fn turn(&self, dx: f32, dy: f32) -> (f32, f32) {
        let yaw = self.yaw.get() - dx * ROTATE_SENSITIVITY;
        let pitch = (self.pitch.get() - dy * ROTATE_SENSITIVITY).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        self.yaw.set(yaw);
        self.pitch.set(pitch);
        (yaw, pitch)
    }

    /// The view's current angles, for the release's final full-resolution render.
    pub fn angles(&self) -> (f32, f32) {
        (self.yaw.get(), self.pitch.get())
    }

    /// The toolbar meta line: the file's size, as the image and binary stages show it.
    pub fn meta(&self) -> Vec<String> {
        vec![opencode_i18n::bytes(self.bytes as u64)]
    }
}

/// One rotation request: what to render, for which file, at which attempt.
pub struct RenderRequest {
    pub(crate) sid: String,
    pub(crate) path: String,
    pub(crate) mesh: Arc<Mesh>,
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) size: [u32; 2],
}

/// What a worker sent back: the rendered frame for its request's attempt, or `None` when the
/// cache was gone.
pub struct Rendered {
    pub sid: String,
    pub path: String,
    pub attempt: u64,
    /// The mesh the frame was rendered from, so a re-read that replaced the mesh drops it.
    pub mesh: Arc<Mesh>,
    pub image: Option<rune::Image>,
}

/// What the worker receives: a request, its attempt number, and the shared image cache.
struct WorkerMsg {
    req: RenderRequest,
    attempt: u64,
    cache: Option<Arc<ImageCache>>,
}

/// A queued rotation render's key: the session and file path it belongs to.
type RenderKey = (String, String);
/// A queued rotation render: the request and the image cache to draw into.
type RenderSlot = (RenderRequest, Option<Arc<ImageCache>>);

/// Rotation renders in flight: at most one per file, with the newest angle queued behind it, so
/// a fast drag costs one render per frame rather than one per pointer event. The worker is a
/// single `stl-render` task spawned on the first request; answers land on the pane's waker.
pub struct Renders {
    spawned: bool,
    dead: bool,
    to_worker: Sender<WorkerMsg>,
    inbox: Option<Receiver<WorkerMsg>>,
    result_tx: Option<Sender<Rendered>>,
    rx: Receiver<Rendered>,
    /// Answers the worker sent but the pane has not taken yet, so [`Self::has_active`] keeps
    /// polling until a closed file's late frame has been drained and dropped.
    landed: Arc<AtomicUsize>,
    waker: Option<Waker>,
    pending: FxHashMap<RenderKey, RenderSlot>,
    in_flight: FxHashSet<RenderKey>,
    next: u64,
}

impl Default for Renders {
    fn default() -> Self {
        let (to_tx, to_rx) = channel();
        let (from_tx, from_rx) = channel();
        Self {
            spawned: false,
            dead: false,
            to_worker: to_tx,
            inbox: Some(to_rx),
            result_tx: Some(from_tx),
            rx: from_rx,
            landed: Arc::new(AtomicUsize::new(0)),
            waker: None,
            pending: FxHashMap::default(),
            in_flight: FxHashSet::default(),
            next: 0,
        }
    }
}

impl Renders {
    /// Wakes the pane when a render lands.
    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    /// True while any rotation render is in flight or its answer has not been taken yet, so quiet
    /// polling keeps ticking until every started render's frame has landed and been dropped.
    pub fn has_active(&self) -> bool {
        !self.in_flight.is_empty() || self.landed.load(Ordering::Relaxed) > 0
    }

    /// Asks for `path`'s next rotation render. A render already in flight keeps going; the new
    /// angles wait as the file's single pending slot, dispatched when the current one lands.
    pub fn request(&mut self, req: RenderRequest, cache: Option<Arc<ImageCache>>) {
        if self.dead {
            return;
        }
        self.ensure_worker();
        let key = (req.sid.clone(), req.path.clone());
        self.pending.insert(key, (req, cache));
        self.dispatch();
    }

    /// Takes one finished render, if any.
    pub fn take(&self) -> Option<Rendered> {
        let rendered = self.rx.try_recv().ok()?;
        self.landed.fetch_sub(1, Ordering::Relaxed);
        Some(rendered)
    }

    /// A landed render was handled: the file's slot frees up and its queued angle (if any) goes.
    pub fn finish(&mut self, sid: &str, path: &str) {
        let key = (sid.to_owned(), path.to_owned());
        self.in_flight.remove(&key);
        self.dispatch();
    }

    /// A closed session's renders: queued requests drop (meshes off the UI thread), and late
    /// answers are dropped by [`Self::take`]'s caller.
    pub fn forget_session(&mut self, sid: &str) {
        self.pending.retain(|(s, _), _| s != sid);
        self.in_flight.retain(|(s, _)| s != sid);
    }
    fn ensure_worker(&mut self) {
        if self.spawned || self.dead {
            return;
        }
        self.spawned = true;
        let Some(inbox) = self.inbox.take() else { return };
        let Some(result_tx) = self.result_tx.take() else { self.dead = true; return };
        let landed = self.landed.clone();
        let waker = self.waker.clone();
        let spawned = rune::task::spawn("stl-render", move || {
            // Native frames draw on the GPU when one is available; the CPU rasterizer covers
            // wasm32 and every frame the GPU path can't take.
            #[cfg(not(target_arch = "wasm32"))]
            let mut gpu = gpu::Gpu::default();
            loop {
                #[cfg(not(target_arch = "wasm32"))]
                let next = gpu.next(&inbox);
                #[cfg(target_arch = "wasm32")]
                let next = inbox.recv().ok();
                let Some(msg) = next else { break };
                let image = msg.cache.as_ref().map(|c| {
                    let (rw, rh) = (msg.req.size[0], msg.req.size[1]);
                    let (mesh, yaw, pitch) = (&msg.req.mesh, msg.req.yaw, msg.req.pitch);
                    #[cfg(not(target_arch = "wasm32"))]
                    let rgba = gpu.render(mesh, yaw, pitch, rw, rh).unwrap_or_else(|| render(mesh, yaw, pitch, rw, rh));
                    #[cfg(target_arch = "wasm32")]
                    let rgba = render(mesh, yaw, pitch, rw, rh);
                    c.rgba(rw, rh, rgba)
                });
                let done = Rendered {
                    sid: msg.req.sid.clone(),
                    path: msg.req.path.clone(),
                    attempt: msg.attempt,
                    mesh: msg.req.mesh.clone(),
                    image,
                };
                if result_tx.send(done).is_ok() {
                    // Counted before waking so a pane woken by the answer always sees it pending.
                    landed.fetch_add(1, Ordering::Relaxed);
                    if let Some(w) = &waker {
                        w();
                    }
                }
            }
        });
        if spawned.is_err() {
            self.dead = true;
            eprintln!("stl render didn't start");
        }
    }

    fn dispatch(&mut self) {
        if self.dead {
            return;
        }
        loop {
            let Some(key) = self
                .pending
                .keys()
                .find(|k| !self.in_flight.contains(*k))
                .cloned()
            else {
                return;
            };
            let Some((req, cache)) = self.pending.remove(&key) else { return };
            self.in_flight.insert(key.clone());
            let attempt = self.next.wrapping_add(1);
            self.next = attempt;
            if self.to_worker.send(WorkerMsg { req, attempt, cache }).is_err() {
                self.in_flight.remove(&key);
                self.dead = true;
                eprintln!("stl render worker gone");
            }
        }
    }
}
/// Requests `path`'s next rotation render: `mesh` at the angles drawn into the session's image
/// cache at `size` render pixels — a draft while a drag turns, full resolution once the gesture
/// releases.
fn request_turn<H: FilesHost>(
    s: &mut H,
    sid: &str,
    path: &str,
    mesh: Arc<Mesh>,
    yaw: f32,
    pitch: f32,
    size: [u32; 2],
) {
    let Some(cache) = s.files().images.clone() else { return };
    s.files_mut().stl_renders.request(
        RenderRequest { sid: sid.to_owned(), path: path.to_owned(), mesh, yaw, pitch, size },
        Some(cache),
    );
}

/// Re-renders `path`'s settled frame after the stage's size changed, so a resized panel (or a
/// first layout after the read was already requested) never leaves the preview at the old
/// stage's resolution or the pre-layout clamp. A drag in progress keeps issuing its own drafts.
fn rerender_settled<H: FilesHost>(s: &mut H, sid: &str, path: &str, stage: [f32; 2]) {
    let Some(view) = s.files().sessions.get(sid).and_then(|w| w.stl_views.get(path)) else {
        return;
    };
    if !matches!(view.drag.get(), StlDrag::Idle) {
        return;
    }
    let want = render_size(stage, FULL_SCALE);
    let shown = s
        .files()
        .sessions
        .get(sid)
        .and_then(|w| w.images.get(path))
        .and_then(|img| img.shown().size());
    if shown == Some(want) {
        return;
    }
    let (yaw, pitch) = view.angles();
    let mesh = view.mesh.clone();
    request_turn(s, sid, path, mesh, yaw, pitch, want);
}

/// The rotation-only stage for an open STL: the rendered frame fitted to the panel, dragged to
/// turn the model. Unlike the image stage this uses no `rune_kit::Stage` (its pan drag conflicts
/// with the rotation drag) and no zoom controls — rotation and the image fit carry the view.
pub fn stage<H: FilesHost + 'static>(
    s: &H,
    p: &Pal,
    sid: &str,
    path: &str,
    ws: &SessionFiles,
) -> El {
    let Some(img) = ws.images.get(path) else {
        return el().key("artifact-stage").grow(1.0).min_h(0.0).w_full().fill(p.bg_base);
    };
    // `pixels_fit` letterboxes inside the element's own rect, which layout derives from the
    // element's bounds — a bare `pixels_fit` under `.center()` lays out at 0x0 and draws
    // nothing. `aspect_fit` with the frame's ratio takes the largest box of that ratio inside
    // the stage, the documented idiom for a picture in a bounded cell.
    let ratio = img.shown().size().map_or(1.0, |[w, h]| w as f32 / h.max(1) as f32);
    let picture = el()
        .key("artifact-media")
        .aspect_fit(ratio)
        .pixels_fit(img.shown().pixels(), SurfaceFit::Fit);
    let (sid, path) = (sid.to_owned(), path.to_owned());
    let (layout_sid, layout_path) = (sid.clone(), path.clone());
    let stage = el()
        .key("artifact-stage")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(p.bg_base)
        .center()
        .child(picture)
        // One gesture per press: `Drag`'s `dx`/`dy` count from the press, so each move turns
        // only the travel since the last applied one. Moves re-render at draft resolution to
        // track the pointer; the release re-renders once at full resolution (a press that never
        // moved shows the frame it already has). A cancelled gesture ends like a release — the
        // rotation stays where the pointer left it, crisp.
        .on_drag(move |s: &mut H, drag: &mut Drag, tx| {
            let Some(view) = s.files().sessions.get(&sid).and_then(|w| w.stl_views.get(&path)) else {
                tx.live_only();
                return;
            };
            let stage_size = s.files().stage_size.get();
            match drag.phase {
                Phase::Down => view.drag.set(StlDrag::Turning { applied: [0.0, 0.0], turned: false }),
                Phase::Move => {
                    let StlDrag::Turning { applied, .. } = view.drag.get() else {
                        tx.live_only();
                        return;
                    };
                    let (dx, dy) = (drag.dx - applied[0], drag.dy - applied[1]);
                    if dx != 0.0 || dy != 0.0 {
                        let (yaw, pitch) = view.turn(dx, dy);
                        view.drag.set(StlDrag::Turning { applied: [drag.dx, drag.dy], turned: true });
                        let mesh = view.mesh.clone();
                        request_turn(s, &sid, &path, mesh, yaw, pitch, render_size(stage_size, DRAG_SCALE));
                    }
                    tx.live_only();
                }
                Phase::Up => {
                    let StlDrag::Turning { turned, .. } = view.drag.get() else {
                        tx.live_only();
                        return;
                    };
                    view.drag.set(StlDrag::Idle);
                    if turned {
                        let (yaw, pitch) = view.angles();
                        let mesh = view.mesh.clone();
                        request_turn(s, &sid, &path, mesh, yaw, pitch, render_size(stage_size, FULL_SCALE));
                    }
                    tx.live_only();
                }
            }
        });
    let sizer = s.files().stage_size.clone();
    stage.on_layout_tx(move |s: &mut H, [_, _, w, h], tx| {
        let prev = sizer.get();
        if (prev[0] - w).abs() > 0.5 || (prev[1] - h).abs() > 0.5 {
            sizer.set([w, h]);
            rerender_settled(s, &layout_sid, &layout_path, [w, h]);
            s.touch_files();
            tx.instant();
        } else {
            tx.live_only();
        }
    })
}
