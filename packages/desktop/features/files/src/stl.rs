//! STL (3D mesh) previews in the Files panel: extension detection, bounded parsing of ASCII and
//! binary STL files, a CPU rasterizer that shades the mesh into RGBA pixels, the per-file view
//! state (mesh + rotate/pan/zoom pose), the stage, and the background worker that
//! re-renders a rotated view. The opening frame also enters the image pipeline
//! (`ImageCache::rgba`) for its eviction and memory budgets; rotated frames stream straight into
//! the view's [`rune::Pixels`] (GPU-rendered where available, see `gpu`), and drag rotation asks
//! [`Renders`] for one more render while the newest angle always wins.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use opencode_ui::palette::Pal;
use rune::{Drag, El, MagnifyEvent, Phase, SurfaceFit, WheelEvent, el};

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

/// Where the preview looks from: the model's turn (`yaw` around the vertical axis, `pitch`
/// around the horizontal), the zoom over the fitted size, and the pan of the model's centre from
/// the frame's in fractions of the frame's shorter side, so draft and full frames agree.
#[derive(Clone, Copy, PartialEq)]
pub struct Pose {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub pan: [f32; 2],
}

impl Pose {
    /// The opening view: the model's front in an isometric three-quarter turn, tilted to show
    /// the top, fitted and centred.
    pub const OPENING: Pose =
        Pose { yaw: std::f32::consts::PI - 0.62, pitch: -0.38, zoom: 1.0, pan: [0.0, 0.0] };
}

/// How far the wheel or a pinch may zoom out from, and in over, the fitted size.
const ZOOM_MIN: f32 = 0.2;
const ZOOM_MAX: f32 = 40.0;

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

/// A parsed mesh, turned upright (print Z-up becomes the view's `+y`), centered and sized for the
/// camera, with its winding fixed so faces point out.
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

/// Turns the mesh upright (STL files are Z-up, the view is Y-up), computes each triangle's
/// outward face normal, fixes an inverted winding by the signed volume, and centers the mesh on
/// its bounding-box center at its bounding radius.
fn finish(mut tris: Vec<Tri>) -> Mesh {
    // Print STLs stand on Z while the view's camera treats +y as up, so rotate every corner
    // (x, y, z) -> (x, z, -y) before anything measures the mesh. It is a proper rotation
    // (determinant 1), so the winding and the signed-volume fix below stay valid.
    for t in &mut tris {
        for c in &mut t.v {
            let (y, z) = (c[1], c[2]);
            c[1] = z;
            c[2] = -y;
        }
    }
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
/// center, the screen fit and the model centre's pixel. At zoom 1 the fit keeps the model's
/// bounding sphere inside the frame with a margin, so the model holds its size however it turns.
#[derive(Clone, Copy)]
pub(crate) struct Camera {
    pub(crate) sin_yaw: f32,
    pub(crate) cos_yaw: f32,
    pub(crate) sin_pitch: f32,
    pub(crate) cos_pitch: f32,
    /// The camera sits at `-dist` looking toward the origin; every point keeps a positive depth.
    pub(crate) dist: f32,
    /// Pixels per unit of projected screen space (`x / depth`), zoom included.
    pub(crate) fit: f32,
    /// The pixel the model's centre projects to: the frame's centre moved by the pan.
    pub(crate) cx: f32,
    pub(crate) cy: f32,
}

/// The camera for `radius` at `pose` in a `w` x `h` frame, or `None` when the frame or the mesh
/// is too small or degenerate to draw.
pub(crate) fn camera(radius: f32, pose: Pose, w: f32, h: f32) -> Option<Camera> {
    if w < 2.0 || h < 2.0 || !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let (sin_yaw, cos_yaw) = pose.yaw.sin_cos();
    let (sin_pitch, cos_pitch) = pose.pitch.sin_cos();
    let dist = radius * 2.8 + 1e-3;
    // The sphere's silhouette half-width in projected units: the tangent of its half-angle.
    let half = radius / (dist * dist - radius * radius).sqrt();
    let fit = (w.min(h) / 2.0 - 0.06 * w.min(h)).max(1.0) / half * pose.zoom;
    let (cx, cy) = (w / 2.0 + pose.pan[0] * w.min(h), h / 2.0 + pose.pan[1] * w.min(h));
    Some(Camera { sin_yaw, cos_yaw, sin_pitch, cos_pitch, dist, fit, cx, cy })
}

/// Renders `mesh` at `pose` into a `width` x `height` RGBA buffer: perspective-projected, fit by [`camera`], flat-shaded with a
/// key and a fill light over a transparent ground, occluded by a perspective-correct depth
/// buffer. The CPU fallback for the GPU path; runs on a background worker, never the UI thread.
pub fn render(mesh: &Mesh, pose: Pose, width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = vec![0u8; w * h * 4];
    let (w_f, h_f) = (w as f32, h as f32);
    let Some(cam) = camera(mesh.radius, pose, w_f, h_f).filter(|_| !mesh.tris.is_empty()) else {
        return rgba;
    };
    // Screen-space barycentrics interpolate `1 / depth` exactly under perspective (depth itself
    // they don't), so the buffer keeps the largest `1 / depth`: the nearest surface wins.
    let mut zbuf = vec![0.0f32; w * h];
    let corner = |p: [f32; 3]| {
        let r = rotate(p, cam.sin_yaw, cam.cos_yaw, cam.sin_pitch, cam.cos_pitch);
        let inv = 1.0 / (cam.dist + r[2]);
        [r[0] * inv * cam.fit + cam.cx, -r[1] * inv * cam.fit + cam.cy, inv]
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

/// Turns a vector by the view's yaw-then-pitch rotation into view space, the same one the corners
/// take. View space is screen-right `x`, up `y`, away from the camera `z`: the camera looks along
/// the model's `+z` with `+y` up, where its right-handed `+x` points to the screen's left, so
/// `x` flips sign (for normals too, keeping the lights screen-relative); without the flip every
/// frame is the model's mirror image.
pub(crate) fn rotate(v: [f32; 3], sin_yaw: f32, cos_yaw: f32, sin_pitch: f32, cos_pitch: f32) -> [f32; 3] {
    let (x1, z1) = (v[0] * cos_yaw + v[2] * sin_yaw, -v[0] * sin_yaw + v[2] * cos_yaw);
    [-x1, v[1] * cos_pitch - z1 * sin_pitch, v[1] * sin_pitch + z1 * cos_pitch]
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

/// One press's gesture on a file's [`StlView`]: idle between gestures, turning the model (a
/// plain drag) or panning it (Cmd+drag on macOS, Ctrl+drag elsewhere: [`rune::Mods::cmd`]). `applied` is the pointer travel (`Drag`'s `dx`/`dy`, counted from the press) already
/// applied, and `moved` whether any move changed the view: a press that never moved needs no
/// final re-render.
#[derive(Clone, Copy)]
enum StlDrag {
    Idle,
    Turning { applied: [f32; 2], moved: bool },
    Panning { applied: [f32; 2], moved: bool },
}

/// What one drag event asks of the view: nothing, a turn or a pan by the travel since the last
/// applied move (drafts), the settled pose at full resolution, or the opening pose.
enum DragEffect {
    None,
    Turn([f32; 2]),
    Pan([f32; 2]),
    Settle,
    Reset,
}

impl StlDrag {
    /// The gesture's one transition: a press starts turning (panning with Cmd/Ctrl held, and
    /// resetting the view on a double-click), a move applies the travel since the last one, and
    /// the release (or a cancel, which ends like one) settles a gesture that moved.
    fn step(self, drag: &Drag) -> (StlDrag, DragEffect) {
        let travel = [drag.dx, drag.dy];
        match (drag.phase, self) {
            (Phase::Down, _) if drag.clicks >= 2 => (StlDrag::Idle, DragEffect::Reset),
            (Phase::Down, _) => {
                // The primary shortcut modifier: Cmd on macOS (where Ctrl+click is the
                // context-menu click), Ctrl elsewhere.
                let start = if drag.press_mods().cmd {
                    StlDrag::Panning { applied: [0.0, 0.0], moved: false }
                } else {
                    StlDrag::Turning { applied: [0.0, 0.0], moved: false }
                };
                (start, DragEffect::None)
            }
            (Phase::Move, StlDrag::Turning { applied, moved }) if travel == applied => {
                (StlDrag::Turning { applied, moved }, DragEffect::None)
            }
            (Phase::Move, StlDrag::Panning { applied, moved }) if travel == applied => {
                (StlDrag::Panning { applied, moved }, DragEffect::None)
            }
            (Phase::Move, StlDrag::Turning { applied, .. }) => (
                StlDrag::Turning { applied: travel, moved: true },
                DragEffect::Turn([travel[0] - applied[0], travel[1] - applied[1]]),
            ),
            (Phase::Move, StlDrag::Panning { applied, .. }) => (
                StlDrag::Panning { applied: travel, moved: true },
                DragEffect::Pan([travel[0] - applied[0], travel[1] - applied[1]]),
            ),
            (Phase::Up, StlDrag::Turning { moved: true, .. } | StlDrag::Panning { moved: true, .. }) => {
                (StlDrag::Idle, DragEffect::Settle)
            }
            (Phase::Move | Phase::Up, _) => (StlDrag::Idle, DragEffect::None),
        }
    }
}

/// One open STL's parsed mesh, its file size, and its view [`Pose`]. The pose lives in a `Cell`
/// so dragging, wheeling and pinching never invalidate the tracked pane; frames stream into
/// `pixels`.
pub struct StlView {
    /// The parsed mesh, shared with in-flight re-render requests.
    pub mesh: Arc<Mesh>,
    /// The file's size in bytes, for the toolbar meta and re-rendered frames.
    pub bytes: usize,
    /// The frame the stage shows, seeded with the opening frame. Renders stream into it from the
    /// worker ([`rune::Pixels::set`]): no per-frame image, decode or swap, and the last frame
    /// stays up until the next one uploads.
    pub pixels: rune::Pixels,
    pose: Cell<Pose>,
    /// The file's in-progress drag gesture.
    drag: Cell<StlDrag>,
}

impl StlView {
    /// A new view at the opening pose.
    pub fn new(mesh: Arc<Mesh>, bytes: usize, pixels: rune::Pixels) -> Self {
        Self { mesh, bytes, pixels, pose: Cell::new(Pose::OPENING), drag: Cell::new(StlDrag::Idle) }
    }

    /// The view's current pose.
    pub fn pose(&self) -> Pose {
        self.pose.get()
    }

    /// Applies one drag's relative travel (points, right/down positive) to the turn: the model
    /// turns with the pointer as if grabbed — a right or down drag brings the model's front
    /// toward the pointer. Yaw turns freely; pitch stops before the model is seen edge-on. A
    /// growing yaw carries the near side to the screen's right ([`rotate`]), so yaw adds the
    /// horizontal travel; a growing pitch lifts the near side, so pitch subtracts the vertical.
    fn turn(&self, [dx, dy]: [f32; 2]) -> Pose {
        let mut pose = self.pose.get();
        pose.yaw += dx * ROTATE_SENSITIVITY;
        pose.pitch = (pose.pitch - dy * ROTATE_SENSITIVITY).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        self.pose.set(pose);
        pose
    }

    /// Moves the model with the pointer by one drag's relative travel on a `stage` (points).
    fn pan_by(&self, [dx, dy]: [f32; 2], stage: [f32; 2]) -> Pose {
        let unit = stage[0].min(stage[1]).max(1.0);
        let mut pose = self.pose.get();
        pose.pan = [pose.pan[0] + dx / unit, pose.pan[1] + dy / unit];
        self.pose.set(pose);
        pose
    }

    /// Back to the opening pose.
    fn reset(&self) -> Pose {
        self.pose.set(Pose::OPENING);
        Pose::OPENING
    }

    /// Zooms by `factor` about `at` (stage points), keeping the model point under it in place.
    fn zoom_at(&self, factor: f32, at: [f32; 2], stage: [f32; 2]) -> Pose {
        let unit = stage[0].min(stage[1]).max(1.0);
        let mut pose = self.pose.get();
        let zoom = (pose.zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        let k = zoom / pose.zoom;
        let c = [(at[0] - stage[0] / 2.0) / unit, (at[1] - stage[1] / 2.0) / unit];
        pose.pan = [c[0] - (c[0] - pose.pan[0]) * k, c[1] - (c[1] - pose.pan[1]) * k];
        pose.zoom = zoom;
        self.pose.set(pose);
        pose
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
    pub(crate) pose: Pose,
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
                let (mesh, pose) = (&req.mesh, req.pose);
                #[cfg(not(target_arch = "wasm32"))]
                let rgba = gpu.render(mesh, pose, rw, rh).unwrap_or_else(|| render(mesh, pose, rw, rh));
                #[cfg(target_arch = "wasm32")]
                let rgba = render(mesh, pose, rw, rh);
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
fn request_turn<H: FilesHost>(s: &mut H, sid: &str, path: &str, pose: Pose, size: [u32; 2]) {
    let Some(view) = s.files().sessions.get(sid).and_then(|w| w.stl_views.get(path)) else { return };
    let (mesh, pixels) = (view.mesh.clone(), view.pixels.clone());
    s.files_mut().stl_renders.request(RenderRequest {
        sid: sid.to_owned(),
        path: path.to_owned(),
        mesh,
        pose,
        size,
        pixels,
    });
}

/// Applies `change` to `path`'s view (given the stage's size in points) and renders the pose it
/// returns at `scale` render pixels per point.
fn change_view<H: FilesHost>(
    s: &mut H,
    sid: &str,
    path: &str,
    scale: f32,
    change: impl FnOnce(&StlView, [f32; 2]) -> Pose,
) {
    let stage = s.files().stage_size.get();
    let Some(view) = s.files().sessions.get(sid).and_then(|w| w.stl_views.get(path)) else { return };
    let pose = change(view, stage);
    request_turn(s, sid, path, pose, render_size(stage, scale));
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
    let pose = view.pose();
    request_turn(s, sid, path, pose, want);
}

/// The stage for an open STL: the rendered frame fitted to the panel. A drag turns the model,
/// Cmd+drag (Ctrl+drag off macOS) pans it, the wheel or a pinch zooms about the pointer, and a
/// double-click goes back to the opening view. Unlike the image stage this uses no
/// `rune_kit::Stage`: its pan drag and fit zoom act on a flat picture, not on the camera.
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
    // nothing. `aspect_fit` with the stage's ratio takes the largest box of that ratio inside
    // the stage, the documented idiom for a picture in a bounded cell. The ratio tracks the
    // sizer's stage, not the frame's: frames render at the stage's aspect (`render_size`), and
    // a frame landing only wakes a redraw, never rebuilding — a ratio baked from a stale frame
    // (say the pre-layout clamp's) would letterbox the stage and skew the wheel anchor's
    // stage-to-frame mapping until an unrelated rebuild. Pre-layout stages fall back to the
    // frame's ratio.
    let (fw, fh) = view.pixels.size();
    let stage_size = s.files().stage_size.get();
    let ratio = if stage_size[0] > 0.5 && stage_size[1] > 0.5 {
        stage_size[0] / stage_size[1]
    } else if fw > 0 && fh > 0 {
        fw as f32 / fh as f32
    } else {
        1.0
    };
    let picture = el()
        .key("artifact-media")
        .aspect_fit(ratio)
        .pixels_fit(&view.pixels, SurfaceFit::Fit);
    let (sid, path) = (sid.to_owned(), path.to_owned());
    let (layout_sid, layout_path) = (sid.clone(), path.clone());
    let (wheel_sid, wheel_path) = (sid.clone(), path.clone());
    let (pinch_sid, pinch_path) = (sid.clone(), path.clone());
    let stage = el()
        .key("artifact-stage")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(p.bg_base)
        .center()
        .child(picture)
        // Moves re-render at draft resolution to track the pointer; the release re-renders once
        // at full resolution (a press that never moved shows the frame it already has).
        .on_drag(move |s: &mut H, drag: &mut Drag, tx| {
            let Some(view) = s.files().sessions.get(&sid).and_then(|w| w.stl_views.get(&path)) else {
                tx.live_only();
                return;
            };
            let (next, effect) = view.drag.get().step(drag);
            view.drag.set(next);
            match effect {
                DragEffect::None => {}
                DragEffect::Turn(d) => change_view(s, &sid, &path, DRAG_SCALE, |v, _| v.turn(d)),
                DragEffect::Pan(d) => change_view(s, &sid, &path, DRAG_SCALE, |v, stage| v.pan_by(d, stage)),
                DragEffect::Settle => change_view(s, &sid, &path, FULL_SCALE, |v, _| v.pose()),
                DragEffect::Reset => change_view(s, &sid, &path, FULL_SCALE, |v, _| v.reset()),
            }
            tx.live_only();
        })
        // The wheel zooms about the pointer at full resolution (the worker keeps only the newest
        // pose, so a fast wheel costs no backlog), with the image stage's Ctrl+wheel curve.
        .on_wheel(move |s: &mut H, e: WheelEvent, tx| {
            if e.dy == 0.0 || !e.dy.is_finite() {
                return false;
            }
            let factor = (e.dy.clamp(-30.0, 30.0) / 100.0).exp();
            change_view(s, &wheel_sid, &wheel_path, FULL_SCALE, |v, stage| v.zoom_at(factor, [e.x, e.y], stage));
            tx.live_only();
            true
        })
        // A trackpad pinch (and Ctrl+wheel, which Rune routes here) zooms the same way.
        .on_magnify(move |s: &mut H, e: MagnifyEvent, tx| {
            if !e.delta.is_finite() {
                return false;
            }
            let factor = (1.0 + e.delta).max(0.1);
            change_view(s, &pinch_sid, &pinch_path, FULL_SCALE, |v, stage| v.zoom_at(factor, [e.x, e.y], stage));
            tx.live_only();
            true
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
