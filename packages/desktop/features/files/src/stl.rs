//! STL (3D mesh) previews in the Files panel: extension detection, bounded parsing of ASCII and
//! binary STL files, a CPU rasterizer that shades the mesh into RGBA pixels, the per-file view
//! state (mesh + drag-to-rotate angles), the rotation stage, and the background worker that
//! re-renders a rotated view. The opening frame also enters the image pipeline
//! (`ImageCache::rgba`) for its eviction and memory budgets; rotated frames stream straight into
//! the view's [`rune::Pixels`] (GPU-rendered where available, see `gpu`), and drag rotation asks
//! [`Renders`] for one more render while the newest angle always wins.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use opencode_ui::palette::Pal;
use rune::{Drag, El, Phase, SurfaceFit, el};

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

/// One frame's camera: the yaw-then-pitch rotation, the camera's distance from the model's
/// center, and the screen fit. The fit keeps the model's bounding sphere inside the frame with a
/// margin, centred, so the model holds its size and place however it turns.
#[derive(Clone, Copy)]
pub(crate) struct Camera {
    pub(crate) sin_yaw: f32,
    pub(crate) cos_yaw: f32,
    pub(crate) sin_pitch: f32,
    pub(crate) cos_pitch: f32,
    /// The camera sits at `-dist` looking toward the origin; every point keeps a positive depth.
    pub(crate) dist: f32,
    /// Pixels per unit of projected screen space (`x / depth`).
    pub(crate) fit: f32,
}

/// The camera for `radius` at the given angles in a `w` x `h` frame, or `None` when the frame or
/// the mesh is too small or degenerate to draw.
pub(crate) fn camera(radius: f32, yaw: f32, pitch: f32, w: f32, h: f32) -> Option<Camera> {
    if w < 2.0 || h < 2.0 || !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    let dist = radius * 2.8 + 1e-3;
    // The sphere's silhouette half-width in projected units: the tangent of its half-angle.
    let half = radius / (dist * dist - radius * radius).sqrt();
    let fit = (w.min(h) / 2.0 - 0.06 * w.min(h)).max(1.0) / half;
    Some(Camera { sin_yaw, cos_yaw, sin_pitch, cos_pitch, dist, fit })
}

/// Renders `mesh` from `yaw` (around the vertical axis) and `pitch` (around the horizontal) into
/// a `width` x `height` RGBA buffer: perspective-projected, fit by [`camera`], flat-shaded with a
/// key and a fill light over a transparent ground, occluded by a perspective-correct depth
/// buffer. The CPU fallback for the GPU path; runs on a background worker, never the UI thread.
pub fn render(mesh: &Mesh, yaw: f32, pitch: f32, width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = vec![0u8; w * h * 4];
    let (w_f, h_f) = (w as f32, h as f32);
    let Some(cam) = camera(mesh.radius, yaw, pitch, w_f, h_f).filter(|_| !mesh.tris.is_empty()) else {
        return rgba;
    };
    // Screen-space barycentrics interpolate `1 / depth` exactly under perspective (depth itself
    // they don't), so the buffer keeps the largest `1 / depth`: the nearest surface wins.
    let mut zbuf = vec![0.0f32; w * h];
    let corner = |p: [f32; 3]| {
        let r = rotate(p, cam.sin_yaw, cam.cos_yaw, cam.sin_pitch, cam.cos_pitch);
        let inv = 1.0 / (cam.dist + r[2]);
        [r[0] * inv * cam.fit + w_f / 2.0, -r[1] * inv * cam.fit + h_f / 2.0, inv]
    };
    for t in &mesh.tris {
        let [x0, y0, z0] = corner(t.v[0]);
        let [x1, y1, z1] = corner(t.v[1]);
        let [x2, y2, z2] = corner(t.v[2]);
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
        let n = rotate(t.n, cam.sin_yaw, cam.cos_yaw, cam.sin_pitch, cam.cos_pitch);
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
                let inv_depth = z0 * w0 + z1 * w1 + z2 * w2;
                let idx = row + px;
                if inv_depth <= zbuf[idx] {
                    continue;
                }
                zbuf[idx] = inv_depth;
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
/// per point. One uniform factor keeps the stage's shape within 1920 x 1440 (and a pre-layout
/// stage at a sane minimum), so draft and full frames share an aspect and never jump.
pub fn render_size(stage: [f32; 2], scale: f32) -> [u32; 2] {
    let [w, h] = [stage[0].max(160.0) * scale, stage[1].max(120.0) * scale];
    let shrink = (1920.0 / w).min(1440.0 / h).min(1.0);
    [(w * shrink).round().max(2.0) as u32, (h * shrink).round().max(2.0) as u32]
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
    /// The frame the stage shows, seeded with the opening frame. Rotation renders stream into it
    /// from the worker ([`rune::Pixels::set`]): no per-frame image, decode or swap, and the last
    /// frame stays up until the next one uploads.
    pub pixels: rune::Pixels,
    yaw: Cell<f32>,
    pitch: Cell<f32>,
    /// The file's in-progress rotation gesture.
    drag: Cell<StlDrag>,
}

impl StlView {
    /// A new view at the opening angles.
    pub fn new(mesh: Arc<Mesh>, bytes: usize, pixels: rune::Pixels) -> Self {
        Self {
            mesh,
            bytes,
            pixels,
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

/// One rotation request: what to render, for which file, into which frame handle.
pub struct RenderRequest {
    pub(crate) sid: String,
    pub(crate) path: String,
    pub(crate) mesh: Arc<Mesh>,
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) size: [u32; 2],
    /// The view's frame handle the worker writes into.
    pub(crate) pixels: rune::Pixels,
}

/// The `stl-render` worker's lifecycle: not yet spawned (no STL has rotated), running with its
/// request channel, or gone (the spawn or the channel failed), after which rotation is a no-op.
#[derive(Default)]
enum Worker {
    #[default]
    Unstarted,
    Running(Sender<RenderRequest>),
    Dead,
}

/// Rotation renders. Requests go straight to one `stl-render` worker, which drains everything
/// queued and draws only each file's newest angle, back to back: no reply, no UI-thread round
/// trip between frames. Each frame streams into its view's [`rune::Pixels`], which wakes the
/// window itself, and every superseded request (and its mesh reference) drops on the worker.
#[derive(Default)]
pub struct Renders {
    worker: Worker,
}

impl Renders {
    /// Asks for `path`'s next rotation render; a newer request for the same file replaces it if
    /// the worker hasn't reached it yet.
    pub fn request(&mut self, req: RenderRequest) {
        if matches!(self.worker, Worker::Unstarted) {
            self.worker = spawn_worker();
        }
        let Worker::Running(to_worker) = &self.worker else { return };
        if to_worker.send(req).is_err() {
            eprintln!("stl render worker gone");
            self.worker = Worker::Dead;
        }
    }
}

fn spawn_worker() -> Worker {
    let (to_worker, inbox) = channel::<RenderRequest>();
    let spawned = rune::task::spawn("stl-render", move || {
        // Native frames draw on the GPU when one is available; the CPU rasterizer covers wasm32
        // and every frame the GPU path can't take.
        #[cfg(not(target_arch = "wasm32"))]
        let mut gpu = gpu::Gpu::default();
        loop {
            #[cfg(not(target_arch = "wasm32"))]
            let first = gpu.next(&inbox);
            #[cfg(target_arch = "wasm32")]
            let first = inbox.recv().ok();
            let Some(first) = first else { break };
            // Only each file's newest queued angle is worth drawing; the rest drop here.
            let mut batch = vec![first];
            while let Ok(more) = inbox.try_recv() {
                match batch.iter_mut().find(|r| r.sid == more.sid && r.path == more.path) {
                    Some(slot) => *slot = more,
                    None => batch.push(more),
                }
            }
            for req in batch {
                let [rw, rh] = req.size;
                let (mesh, yaw, pitch) = (&req.mesh, req.yaw, req.pitch);
                #[cfg(not(target_arch = "wasm32"))]
                let rgba = gpu.render(mesh, yaw, pitch, rw, rh).unwrap_or_else(|| render(mesh, yaw, pitch, rw, rh));
                #[cfg(target_arch = "wasm32")]
                let rgba = render(mesh, yaw, pitch, rw, rh);
                req.pixels.set(rw, rh, rgba);
            }
        }
    });
    if spawned.is_err() {
        eprintln!("stl render didn't start");
        return Worker::Dead;
    }
    Worker::Running(to_worker)
}

/// Requests `path`'s next rotation render: `mesh` at the angles drawn into the session's image
/// cache at `size` render pixels — a draft while a drag turns, full resolution once the gesture
/// releases.
fn request_turn<H: FilesHost>(s: &mut H, sid: &str, path: &str, (yaw, pitch): (f32, f32), size: [u32; 2]) {
    let Some(view) = s.files().sessions.get(sid).and_then(|w| w.stl_views.get(path)) else { return };
    let (mesh, pixels) = (view.mesh.clone(), view.pixels.clone());
    s.files_mut().stl_renders.request(RenderRequest {
        sid: sid.to_owned(),
        path: path.to_owned(),
        mesh,
        yaw,
        pitch,
        size,
        pixels,
    });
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
    if view.pixels.size() == (want[0], want[1]) {
        return;
    }
    let angles = view.angles();
    request_turn(s, sid, path, angles, want);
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
    let Some(view) = ws.stl_views.get(path) else {
        return el().key("artifact-stage").grow(1.0).min_h(0.0).w_full().fill(p.bg_base);
    };
    // `pixels_fit` letterboxes inside the element's own rect, which layout derives from the
    // element's bounds — a bare `pixels_fit` under `.center()` lays out at 0x0 and draws
    // nothing. `aspect_fit` with the frame's ratio takes the largest box of that ratio inside
    // the stage, the documented idiom for a picture in a bounded cell.
    let (fw, fh) = view.pixels.size();
    let ratio = if fw > 0 && fh > 0 { fw as f32 / fh as f32 } else { 1.0 };
    let picture = el()
        .key("artifact-media")
        .aspect_fit(ratio)
        .pixels_fit(&view.pixels, SurfaceFit::Fit);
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
                        request_turn(s, &sid, &path, (yaw, pitch), render_size(stage_size, DRAG_SCALE));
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
                        let angles = view.angles();
                        request_turn(s, &sid, &path, angles, render_size(stage_size, FULL_SCALE));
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
