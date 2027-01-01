//! `ui.canvas`: native GPU 2D vector drawing primitive backed by `rune::shape::{Shape, Path}`.
//!
//! Renders directly in Rune's uber-quad pass with zero offscreen bitmap allocation on both native
//! desktop (Metal/Vulkan/D3D12) and `wasm32` (WebGPU), bounded to `MAX_CANVAS_OPS` operations,
//! `MAX_CANVAS_POINTS` total vertices, and `MAX_SVG_PATH_BYTES` per SVG `d` string.

// `deny` instead of `forbid`: `split` uses `#[rune::split]` which expands `#[allow(unsafe_code)]`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::hash_map::{DefaultHasher, Entry};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};

use rune::shape::{FillRule, Gradient, LineCap, LineJoin, Path, Shape, StrokeStyle};
use rune::{Color, Drag, El, Phase, PointerButton, PointerEvent, Tx, WheelEvent, el};
use rune_psychoscript::{Data, NodeArgs};

use super::surface::{FitMode, button_info, pointer_fields, press_if_present, scroll_fields};
use crate::App;

mod split;

const MAX_CANVAS_OPS: usize = 2_048;
const MAX_CANVAS_POINTS: usize = 16_384;
const MAX_SVG_PATH_BYTES: usize = 32 * 1024;
const MAX_DASH_LEN: usize = 32;
const MAX_PATH_CACHE_ENTRIES: usize = 256;
const MAX_PATH_CACHE_BYTES: usize = 2 * 1024 * 1024;
const TRIM_PATH_CACHE_BYTES: usize = 256 * 1024;
const MAX_CACHED_SVG_BYTES: usize = MAX_SVG_PATH_BYTES;
/// Per-slot inline footprint in `HashMap<u64, CachedPath>` (`(K, V)` + 1 `hashbrown` control byte).
const PATH_ENTRY_SLOT_BYTES: usize = std::mem::size_of::<(u64, CachedPath)>() + 1;

struct CachedPath {
    svg: Box<str>,
    path: Path,
    approx_bytes: usize,
    last_used: u64,
    last_render: u64,
}

#[derive(Default)]
struct PathCache {
    /// Keyed by a `DefaultHasher` (SipHash) digest of untrusted SVG `d` inside a `RandomState`
    /// SipHash `HashMap`, verified against `CachedPath::svg` on hit (replacing on collision).
    map: HashMap<u64, CachedPath>,
    /// Chronological `(digest, stamp)` LRU queue; superseded entries (`stamp != last_used`) are
    /// skipped in `O(1)` amortized time and stripped before exceeding `2 * map.len()` (min `256`).
    order: VecDeque<(u64, u64)>,
    total_bytes: usize,
    clock: u64,
    render: u64,
    render_entries: usize,
    render_bytes: usize,
}

impl PathCache {
    fn begin_render(&mut self) { self.render = self.render.wrapping_add(1); self.render_entries = 0; self.render_bytes = 0; }

    fn untrack_removed(&mut self, old: &CachedPath) {
        self.total_bytes = self.total_bytes.saturating_sub(old.approx_bytes);
        if old.last_render == self.render {
            self.render_entries = self.render_entries.saturating_sub(1);
            self.render_bytes = self.render_bytes.saturating_sub(old.approx_bytes);
        }
    }

    fn retain_live_order(&mut self) {
        self.order.retain(|&(k, s)| self.map.get(&k).is_some_and(|e| e.last_used == s));
    }

    fn maybe_compact_order(&mut self) {
        let limit = self.map.len().saturating_mul(2).max(MAX_PATH_CACHE_ENTRIES);
        if self.order.len() < limit { return; }
        self.retain_live_order();
        if self.order.capacity() > limit { self.order.shrink_to(limit); }
    }

    fn get_hit(&mut self, key: u64, d: &str) -> Option<&Path> {
        self.maybe_compact_order();
        let entry = self.map.get_mut(&key)?;
        if entry.svg.as_ref() != d { return None; }
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        let prev = entry.last_used;
        entry.last_used = stamp;
        if entry.last_render != self.render {
            entry.last_render = self.render;
            self.render_entries += 1;
            self.render_bytes = self.render_bytes.saturating_add(entry.approx_bytes);
        }
        if let Some(back) = self.order.back_mut() && back.0 == key && back.1 == prev { back.1 = stamp; }
        else { self.order.push_back((key, stamp)); }
        Some(&entry.path)
    }

    fn evict_lru(&mut self) -> bool {
        while let Some((key, stamp)) = self.order.pop_front() {
            let Entry::Occupied(entry) = self.map.entry(key) else { continue };
            if entry.get().last_used == stamp {
                let old = entry.remove();
                self.untrack_removed(&old);
                return true;
            }
        }
        false
    }

    fn shrink_slack(&mut self) {
        if self.map.is_empty() {
            self.order.clear();
            if self.map.capacity() > 0 { self.map.shrink_to_fit(); }
            if self.order.capacity() > 0 { self.order.shrink_to_fit(); }
            return;
        }
        if self.map.capacity() > self.map.len().saturating_mul(2).max(16) { self.map.shrink_to(self.map.len().max(8)); }
        if self.order.capacity() > self.order.len().saturating_mul(2).max(16) { self.order.shrink_to(self.order.len().max(8)); }
    }

    fn trim(&mut self, max_bytes: usize) -> bool {
        let before = self.map.len();
        while self.total_bytes > max_bytes && self.evict_lru() {}
        if !self.map.is_empty() && self.order.len() > self.map.len() { self.retain_live_order(); }
        self.shrink_slack();
        self.map.len() != before
    }

    #[cfg(feature = "perf-monitor")]
    fn estimated_bytes(&self) -> usize {
        let order_bytes = self.order.capacity().saturating_mul(std::mem::size_of::<(u64, u64)>());
        let cap = self.map.capacity();
        if cap == 0 { return order_bytes; }
        let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
        let table = raw.checked_next_power_of_two().unwrap_or(raw).saturating_mul(PATH_ENTRY_SLOT_BYTES).saturating_add(16);
        // `total_bytes` already counts `len * PATH_ENTRY_SLOT_BYTES`; add only vacant bucket slack,
        // the 16 B `hashbrown` SIMD tail, and the `order` ring buffer so nothing is double-counted.
        self.total_bytes
            .saturating_add(table.saturating_sub(self.map.len().saturating_mul(PATH_ENTRY_SLOT_BYTES)))
            .saturating_add(order_bytes)
    }

    fn insert(&mut self, key: u64, d: &str, path: Path, approx_bytes: usize) {
        // Entries touched in `self.render` always sit behind older entries in `order`; bail before
        // evicting anything if they leave no room, preventing single-canvas thrashing on > 256
        // distinct paths without evicting prior-render entries for a path that still cannot fit.
        if self.render_entries >= MAX_PATH_CACHE_ENTRIES
            || self.render_bytes.saturating_add(approx_bytes) > MAX_PATH_CACHE_BYTES
        { return; }
        if let Some(old) = self.map.remove(&key) { self.untrack_removed(&old); }
        while (self.map.len() >= MAX_PATH_CACHE_ENTRIES
            || self.total_bytes.saturating_add(approx_bytes) > MAX_PATH_CACHE_BYTES)
            && self.evict_lru()
        {}
        self.maybe_compact_order();
        self.clock = self.clock.wrapping_add(1);
        let stamp = self.clock;
        self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
        self.render_entries += 1;
        self.render_bytes = self.render_bytes.saturating_add(approx_bytes);
        self.order.push_back((key, stamp));
        self.map.insert(key, CachedPath { svg: Box::from(d), path, approx_bytes, last_used: stamp, last_render: self.render });
    }
}

thread_local! {
    static PATH_CACHE: RefCell<Option<PathCache>> = const { RefCell::new(None) };
    static PATH_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn begin_path_render() {
    PATH_CACHE.try_with(|c| {
        if let Ok(mut slot) = c.try_borrow_mut() && let Some(cache) = slot.as_mut() { cache.begin_render(); }
    }).ok();
}

fn with_cached_svg_path<R>(d: &str, f: impl FnOnce(&Path) -> R) -> R {
    if d.len() > MAX_CACHED_SVG_BYTES { return f(&Path::from_svg(d)); }
    let key = {
        let mut h = DefaultHasher::new();
        d.hash(&mut h);
        h.finish()
    };
    // `RefMut` is held across `f(path)` so hits borrow `&Path` without cloning; nested calls fall
    // back to parsing via `try_borrow_mut`.
    let f = match PATH_CACHE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(cache) = slot.as_mut()
            && let Some(path) = cache.get_hit(key, d)
        {
            return Ok(f(path));
        }
        Err(f)
    }) {
        Ok(out) => return out,
        Err(f) => f,
    };
    let path = Path::from_svg(d);
    let out = f(&path);
    let approx_bytes = d.len().saturating_add(path.retained_bytes()).saturating_add(PATH_ENTRY_SLOT_BYTES);
    if approx_bytes <= MAX_PATH_CACHE_BYTES
        && PATH_CACHE
            .try_with(|c| {
                c.try_borrow_mut().is_ok_and(|mut slot| {
                    slot.get_or_insert_default().insert(key, d, path, approx_bytes);
                    true
                })
            })
            .unwrap_or(false)
        && let Ok(true) = PATH_REST_HOOK.try_with(|r| !r.replace(true))
    {
        rune::register_thread_rest_hook(|| { trim_cache_impl(true); });
    }
    out
}

/// Trims the UI-thread `ui.canvas` SVG path cache (`0 B` when `clear_all`, `256 KiB` otherwise),
/// evicting unconditionally regardless of the current render and shrinking table and queue slack.
pub(super) fn trim_cache(clear_all: bool) -> bool {
    split::trim_cache(clear_all)
}

fn trim_cache_impl(clear_all: bool) -> bool {
    PATH_CACHE
        .try_with(|c| {
            c.try_borrow_mut().is_ok_and(|mut slot| {
                if clear_all { slot.take().is_some_and(|cache| !cache.map.is_empty()) }
                else { slot.as_mut().is_some_and(|cache| cache.trim(TRIM_PATH_CACHE_BYTES)) }
            })
        })
        .unwrap_or(false)
}

/// Approximate UI-thread heap bytes retained by the `ui.canvas` SVG path cache.
#[cfg(feature = "perf-monitor")]
pub(super) fn estimated_bytes() -> usize {
    split::estimated_bytes()
}

#[cfg(feature = "perf-monitor")]
fn estimated_bytes_impl() -> usize {
    PATH_CACHE
        .try_with(|c| c.try_borrow().map_or(0, |slot| slot.as_ref().map_or(0, PathCache::estimated_bytes)))
        .unwrap_or(0)
}

fn as_f32(d: &Data) -> Option<f32> {
    let f = d.as_f64().or_else(|| d.as_i64().map(|n| n as f64))? as f32;
    f.is_finite().then_some(f)
}

fn parse_point(d: &Data) -> Option<[f32; 2]> {
    let Data::List(items) = d else { return None };
    if items.len() < 2 {
        return None;
    }
    Some([as_f32(&items[0])?, as_f32(&items[1])?])
}

fn parse_rect(d: &Data) -> Option<[f32; 4]> {
    let Data::List(items) = d else { return None };
    if items.len() < 4 {
        return None;
    }
    Some([as_f32(&items[0])?, as_f32(&items[1])?, as_f32(&items[2])?, as_f32(&items[3])?])
}

pub(super) fn parse_color(d: &Data, dark: bool) -> Option<Color> {
    let raw = d.as_str()?;
    if raw.starts_with('#') {
        match opencode_plugin_spec::ColorSpec::parse(raw) {
            Some(opencode_plugin_spec::ColorSpec::Rgba(rgba)) => {
                Some(opencode_plugin_runtime::theme::srgb_rgba8(rgba))
            }
            _ => None,
        }
    } else {
        crate::plugin_host::vm::palette(raw, dark)
    }
}

fn parse_cap(d: &Data) -> LineCap {
    match d.as_str() {
        Some("butt") => LineCap::Butt,
        Some("square") => LineCap::Square,
        _ => LineCap::Round,
    }
}

fn parse_join(d: &Data) -> LineJoin {
    match d.as_str() {
        Some("miter") => LineJoin::Miter,
        Some("bevel") => LineJoin::Bevel,
        _ => LineJoin::Round,
    }
}

fn parse_fill_rule(d: &Data) -> FillRule {
    if d.as_str() == Some("evenodd") {
        FillRule::EvenOdd
    } else {
        FillRule::NonZero
    }
}

fn parse_stroke_style(item: &Data) -> Option<StrokeStyle> {
    let cap = parse_cap(item.get("cap"));
    let join = parse_join(item.get("join"));
    let miter = as_f32(item.get("miterLimit"));
    let dash_offset = as_f32(item.get("dashOffset"));
    let dashes: Vec<f32> = match item.get("dash") {
        Data::List(list) => list
            .iter()
            .take(MAX_DASH_LEN)
            .filter_map(|v| as_f32(v).filter(|n| *n >= 0.0))
            .collect(),
        _ => Vec::new(),
    };
    let styled = !dashes.is_empty()
        || dash_offset.is_some()
        || miter.is_some()
        || item.get("join").as_str().is_some();
    if !styled {
        return None;
    }
    let mut style = StrokeStyle::new().with_cap(cap).with_join(join);
    if let Some(m) = miter.filter(|m| *m > 0.0) {
        style = style.with_miter_limit(m);
    }
    if !dashes.is_empty() {
        style = style.with_dash_array(dashes);
    }
    if let Some(off) = dash_offset {
        style = style.with_dash_offset(off);
    }
    Some(style)
}

fn parse_gradient(d: &Data, dark: bool) -> Option<Gradient> {
    if !matches!(d, Data::Map(_)) {
        return None;
    }
    let Data::List(raw_stops) = d.get("stops") else { return None };
    let mut stops = Vec::with_capacity(raw_stops.len().min(32));
    for st in raw_stops.iter().take(32) {
        let offset = as_f32(st.get("offset")).unwrap_or(0.0).clamp(0.0, 1.0);
        if let Some(color) = parse_color(st.get("color"), dark) {
            stops.push((offset, color));
        }
    }
    if stops.is_empty() {
        return None;
    }
    match d.get("kind").as_str() {
        Some("radial") => {
            let center = parse_point(d.get("center")).unwrap_or([0.0, 0.0]);
            let r = as_f32(d.get("radius")).filter(|n| *n > 0.0)?;
            Some(Gradient::radial(center, r, stops))
        }
        _ => {
            if let Some(angle) = as_f32(d.get("angle")) {
                Some(Gradient::linear_angle(angle, stops))
            } else {
                let start = parse_point(d.get("from")).unwrap_or([0.0, 0.0]);
                let end = parse_point(d.get("to")).unwrap_or([1.0, 0.0]);
                Some(Gradient::linear(start, end, stops))
            }
        }
    }
}

fn build_shape(a: &NodeArgs) -> Shape {
    let dark = a.dark();
    let crisp = a.flag("crisp");
    let mut shape = Shape::new();
    if let Some(Data::List(vb)) = a.data("viewBox")
        && vb.len() >= 2
        && let (Some(w), Some(h)) = (as_f32(&vb[0]), as_f32(&vb[1]))
        && w > 0.0
        && h > 0.0
    {
        shape = shape.view_box(w, h);
    }
    let Some(Data::List(ops)) = a.data("shapes") else {
        return shape;
    };
    let mut points_used = 0usize;
    let mut render_started = false;
    for op in ops.iter().take(MAX_CANVAS_OPS) {
        if points_used >= MAX_CANVAS_POINTS {
            break;
        }
        let Some(kind) = op.get("kind").as_str() else { continue };
        match kind {
            "line" => {
                let (Some(from), Some(to)) = (parse_point(op.get("from")), parse_point(op.get("to"))) else {
                    continue;
                };
                let Some(color) = parse_color(op.get("color"), dark) else { continue };
                if points_used.saturating_add(2) > MAX_CANVAS_POINTS { break; }
                let width = as_f32(op.get("width")).unwrap_or(1.0).max(0.0);
                points_used += 2;
                shape = if let Some(style) = parse_stroke_style(op) {
                    shape.stroke_styled(vec![from, to], false, width, style, color)
                } else {
                    shape.segment(from, to, width, parse_cap(op.get("cap")), color)
                };
            }
            "polyline" => {
                let Data::List(raw_pts) = op.get("points") else { continue };
                let Some(color) = parse_color(op.get("color"), dark) else { continue };
                let budget = MAX_CANVAS_POINTS.saturating_sub(points_used);
                let pts: Vec<[f32; 2]> = raw_pts.iter().take(budget).filter_map(parse_point).collect();
                if pts.len() < 2 {
                    continue;
                }
                points_used = points_used.saturating_add(pts.len());
                let closed = op.get("closed").as_bool() == Some(true);
                let width = as_f32(op.get("width")).unwrap_or(1.0).max(0.0);
                shape = if let Some(style) = parse_stroke_style(op) {
                    shape.stroke_styled(pts, closed, width, style, color)
                } else {
                    shape.stroke_with(pts, closed, width, parse_cap(op.get("cap")), color)
                };
            }
            "polygon" => {
                let Data::List(raw_pts) = op.get("points") else { continue };
                let budget = MAX_CANVAS_POINTS.saturating_sub(points_used);
                let mut pts: Vec<[f32; 2]> = raw_pts.iter().take(budget).filter_map(parse_point).collect();
                if pts.len() < 3 {
                    continue;
                }
                points_used = points_used.saturating_add(pts.len());
                // Parse `stroke` first (both parsers are pure and return `Option`) so `pts` moves
                // when `stroke` is absent while preserving fill-before-stroke paint order.
                let stroke = parse_color(op.get("stroke"), dark);
                if let Some(grad) = parse_gradient(op.get("gradient"), dark) {
                    let fill_pts = if stroke.is_some() { pts.clone() } else { std::mem::take(&mut pts) };
                    shape = shape.fill_gradient(fill_pts, grad);
                } else if let Some(fill) = parse_color(op.get("fill"), dark) {
                    let fill_pts = if stroke.is_some() { pts.clone() } else { std::mem::take(&mut pts) };
                    shape = if crisp { shape.fill_crisp(fill_pts, fill) } else { shape.fill(fill_pts, fill) };
                }
                if let Some(stroke) = stroke {
                    let sw = as_f32(op.get("strokeWidth")).unwrap_or(1.0).max(0.0);
                    shape = shape.stroke_with(pts, true, sw, parse_cap(op.get("cap")), stroke);
                }
            }
            "rect" => {
                let Some(rect) = parse_rect(op.get("rect")) else { continue };
                if points_used.saturating_add(4) > MAX_CANVAS_POINTS { break; }
                points_used += 4;
                let radii = match op.get("radius") {
                    Data::List(r) if r.len() >= 4 => [
                        as_f32(&r[0]).unwrap_or(0.0),
                        as_f32(&r[1]).unwrap_or(0.0),
                        as_f32(&r[2]).unwrap_or(0.0),
                        as_f32(&r[3]).unwrap_or(0.0),
                    ],
                    other => {
                        let v = as_f32(other).unwrap_or(0.0);
                        [v; 4]
                    }
                };
                if let Some(grad) = parse_gradient(op.get("gradient"), dark) {
                    shape = shape.rounded_rect_corners_gradient(rect, radii, grad);
                } else if let Some(fill) = parse_color(op.get("fill"), dark) {
                    shape = shape.rounded_rect_corners(rect, radii, fill);
                }
                if let Some(stroke) = parse_color(op.get("stroke"), dark) {
                    let sw = as_f32(op.get("strokeWidth")).unwrap_or(1.0).max(0.0);
                    let pts = rune::shape::rounded_rect_points(rect, radii);
                    shape = shape.stroke_with(pts, true, sw, parse_cap(op.get("cap")), stroke);
                }
            }
            "circle" | "arc" => {
                let Some(center) = parse_point(op.get("center")) else { continue };
                let Some(radius) = as_f32(op.get("radius")).filter(|r| *r > 0.0) else { continue };
                let start = as_f32(op.get("startAngle")).unwrap_or(0.0);
                let end = as_f32(op.get("endAngle")).unwrap_or(std::f32::consts::TAU);
                let full_circle = kind == "circle" || (end - start).abs() >= std::f32::consts::TAU - 1e-4;
                // Fixed complexity budget of 32 units per arc/circle (not exact triangulated vertex count).
                if points_used.saturating_add(32) > MAX_CANVAS_POINTS { break; }
                points_used += 32;
                let mut path = Path::arc(center, radius, start, end);
                if full_circle {
                    path = path.close();
                }
                if let Some(grad) = parse_gradient(op.get("gradient"), dark) {
                    shape = shape.fill_path_gradient(&path, grad);
                } else if let Some(fill) = parse_color(op.get("fill"), dark) {
                    shape = if crisp { shape.fill_path_crisp(&path, fill) } else { shape.fill_path(&path, fill) };
                }
                if let Some(stroke) = parse_color(op.get("stroke"), dark) {
                    let sw = as_f32(op.get("strokeWidth")).unwrap_or(1.0).max(0.0);
                    shape = if let Some(style) = parse_stroke_style(op) {
                        shape.stroke_path_styled(&path, sw, &style, stroke)
                    } else {
                        shape.stroke_path(&path, sw, parse_cap(op.get("cap")), stroke)
                    };
                }
            }
            "path" => {
                let Some(d) = op.get("d").as_str().filter(|s| !s.is_empty() && s.len() <= MAX_SVG_PATH_BYTES) else {
                    continue;
                };
                // Complexity budget estimate (d.len() / 8, min 8) reserved before parsing SVG path data.
                let cost = (d.len() / 8).max(8);
                if points_used.saturating_add(cost) > MAX_CANVAS_POINTS { break; }
                points_used += cost;
                if !render_started { render_started = true; begin_path_render(); }
                shape = with_cached_svg_path(d, |path| {
                    let mut s = shape;
                    let rule = parse_fill_rule(op.get("fillRule"));
                    if let Some(grad) = parse_gradient(op.get("gradient"), dark) {
                        s = s.fill_path_gradient_with(path, rule, grad);
                    } else if let Some(fill) = parse_color(op.get("fill"), dark) {
                        s = if crisp { s.fill_path_crisp_with(path, rule, fill) } else { s.fill_path_with(path, rule, fill) };
                    }
                    if let Some(stroke) = parse_color(op.get("stroke"), dark) {
                        let sw = as_f32(op.get("strokeWidth")).unwrap_or(1.0).max(0.0);
                        s = if let Some(style) = parse_stroke_style(op) {
                            s.stroke_path_styled(path, sw, &style, stroke)
                        } else {
                            s.stroke_path(path, sw, parse_cap(op.get("cap")), stroke)
                        };
                    }
                    s
                });
            }
            _ => {}
        }
    }
    shape
}

pub fn node(a: &mut NodeArgs) -> Result<El, String> {
    split::node(a)
}

fn node_impl(a: &mut NodeArgs) -> Result<El, String> {
    let shape = build_shape(a);
    let children = std::mem::take(&mut a.children);
    let mut out = el().role("img").shape(shape).children(children);
    let on_down = press_if_present(a, "onPointerDown");
    let on_move = press_if_present(a, "onPointerMove");
    let on_up = press_if_present(a, "onPointerUp");
    let on_scroll = press_if_present(a, "onScroll");
    let has_drag = on_down.is_some() || on_up.is_some() || on_move.is_some();
    if has_drag {
        let down_cb = on_down.clone();
        let move_cb = on_move.clone();
        let up_cb = on_up.clone();
        out = out
            .pointer_buttons([PointerButton::Secondary, PointerButton::Middle])
            .drag_threshold(0.0)
            .on_drag(move |app: &mut App, d: &mut Drag, tx: &mut Tx| {
                let (btn, mask) = button_info(tx.button());
                let mods = tx.mods();
                let target = match d.phase {
                    Phase::Down => down_cb.as_ref().map(|cb| ("pointer-down", cb, mask)),
                    Phase::Move => move_cb.as_ref().map(|cb| ("pointer-move", cb, mask)),
                    Phase::Up => up_cb.as_ref().map(|cb| ("pointer-up", cb, 0)),
                };
                if let Some((kind, cb, m)) = target {
                    cb.run(app, tx, pointer_fields(kind, d.x, d.y, d.w, d.h, None, FitMode::Fill, btn, m, mods));
                }
            });
    }
    if let Some(hover_move) = on_move {
        out = out.on_pointer_move_local(move |app: &mut App, ev: PointerEvent, tx: &mut Tx| {
            if has_drag && ev.pressing {
                tx.live_only();
                return;
            }
            let mods = tx.mods();
            hover_move.run(app, tx, pointer_fields("pointer-move", ev.x, ev.y, ev.w, ev.h, None, FitMode::Fill, "none", 0, mods));
        });
    }
    if let Some(scroll_cb) = on_scroll {
        let drawn = rune::Live::new([0.0_f32; 4]);
        out = out
            .drawn_rect_into(&drawn)
            .on_wheel(move |app: &mut App, ev: WheelEvent, tx: &mut Tx| {
                let [_, _, w, h] = drawn.get();
                scroll_cb.run(app, tx, scroll_fields(ev, [w, h], None, FitMode::Fill));
                true
            });
    }
    Ok(out)
}