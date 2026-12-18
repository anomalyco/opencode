//! Zoom and pan of the viewer's picture (`packages/tui/src/component/media/zoom.ts`): which source pixels show, and
//! where, in a stage of terminal cells. Pure, so it is compared with TypeScript over generated inputs.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// The source shown in a stage of cells, each `cell_aspect` times taller than wide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub source: Size,
    pub stage: Size,
    pub cell_aspect: f64,
}

/// Zoom 1 fits the whole source in the stage; `x` and `y` are the source pixel at the center of the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub zoom: f64,
    pub x: f64,
    pub y: f64,
}

/// `crop` is whole source pixels inside the source; `rect` the cells it covers; `scale` columns per source pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub view: View,
    pub crop: Region,
    pub rect: Region,
    pub scale: f64,
}

const MAX_ZOOM: f64 = 32.0;

pub fn initial_view(source: Size) -> View {
    View { zoom: 1.0, x: source.width / 2.0, y: source.height / 2.0 }
}

/// `layoutView`: the zoom clamped, the center moved so the crop stays inside the source, the crop in whole pixels,
/// and the cells it fills. Zooming past the fitted size first grows the image to fill the stage, then crops it.
pub fn layout_view(geometry: Geometry, view: View) -> Layout {
    let source = geometry.source;
    let zoom = clamp(view.zoom, 1.0, MAX_ZOOM);
    let scale = fit_scale(geometry) * zoom;
    // The source pixels the stage shows: all of the source until it outgrows the stage.
    let exact = Size {
        width: source.width.min(geometry.stage.width / scale),
        height: source.height.min(geometry.stage.height * geometry.cell_aspect / scale),
    };
    let x = clamp(view.x, exact.width / 2.0, source.width - exact.width / 2.0);
    let y = clamp(view.y, exact.height / 2.0, source.height - exact.height / 2.0);
    let width = clamp(round(exact.width), 1.0, source.width);
    let height = clamp(round(exact.height), 1.0, source.height);
    let crop = Region {
        left: clamp(round(x - width / 2.0), 0.0, source.width - width),
        top: clamp(round(y - height / 2.0), 0.0, source.height - height),
        width,
        height,
    };
    Layout { view: View { zoom, x, y }, crop, rect: fitted_rect(geometry.stage, crop, geometry.cell_aspect), scale }
}

/// `zoomAt`: multiplies the zoom, keeping the source pixel under `point` (stage cells, default its center) where it
/// is. Steps that multiply back to 1 within rounding land on the fit.
pub fn zoom_at(geometry: Geometry, view: View, factor: f64, point: Option<Point>) -> View {
    let current = layout_view(geometry, view);
    let pointer = point.unwrap_or(Point { x: geometry.stage.width / 2.0, y: geometry.stage.height / 2.0 });
    let anchor = source_point(&current, pointer, geometry.source);
    let product = current.view.zoom * factor;
    let zoom = clamp(if (product - 1.0).abs() < 1e-9 { 1.0 } else { product }, 1.0, MAX_ZOOM);
    let scale = fit_scale(geometry) * zoom;
    // The view's center is drawn at the stage's center, so the anchor sits as far from it as the pointer.
    let x = anchor.x - (pointer.x + 0.5 - geometry.stage.width / 2.0) / scale;
    let y = anchor.y - (pointer.y + 0.5 - geometry.stage.height / 2.0) * geometry.cell_aspect / scale;
    layout_view(geometry, View { zoom, x, y }).view
}

/// `panBy`: moves the image by whole cells, as dragging it does: a positive `dx` shows more of its left side.
pub fn pan_by(geometry: Geometry, view: View, dx: f64, dy: f64) -> View {
    let current = layout_view(geometry, view);
    let x = current.view.x - dx / current.scale;
    let y = current.view.y - dy * geometry.cell_aspect / current.scale;
    layout_view(geometry, View { zoom: current.view.zoom, x, y }).view
}

/// `fillZoom`: the zoom at which the source covers the whole stage.
pub fn fill_zoom(geometry: Geometry) -> f64 {
    let columns = geometry.stage.width / geometry.source.width;
    let rows = geometry.stage.height * geometry.cell_aspect / geometry.source.height;
    clamp(columns.max(rows) / columns.min(rows), 1.0, MAX_ZOOM)
}

/// `actualZoom`: the zoom that shows one source pixel per terminal pixel, given the pixels across a cell.
pub fn actual_zoom(geometry: Geometry, cell_pixels: f64) -> f64 {
    clamp(1.0 / cell_pixels / fit_scale(geometry), 1.0, MAX_ZOOM)
}

/// `sourcePoint`: the source pixel drawn at a stage cell, clamped into the source.
pub fn source_point(layout: &Layout, point: Point, source: Size) -> Point {
    let (rect, crop) = (layout.rect, layout.crop);
    Point {
        x: clamp(crop.left + (point.x + 0.5 - rect.left) / rect.width * crop.width, 0.0, source.width),
        y: clamp(crop.top + (point.y + 0.5 - rect.top) / rect.height * crop.height, 0.0, source.height),
    }
}

/// The cells a source region of this size takes in the stage, as OpenTUI's fit sizes and centers it.
fn fitted_rect(stage: Size, region: Region, cell_aspect: f64) -> Region {
    let aspect = region.width / region.height * cell_aspect;
    let rows = (stage.width / aspect).min(stage.height);
    let width = round(aspect * rows).max(1.0);
    let height = round(rows).max(1.0);
    Region { left: ((stage.width - width) / 2.0).floor(), top: ((stage.height - height) / 2.0).floor(), width, height }
}

/// Columns per source pixel at zoom 1.
fn fit_scale(geometry: Geometry) -> f64 {
    (geometry.stage.width / geometry.source.width)
        .min(geometry.stage.height * geometry.cell_aspect / geometry.source.height)
}

/// `Math.min(max, Math.max(min, value))`, which gives `max` when the bounds cross.
fn clamp(value: f64, min: f64, max: f64) -> f64 {
    max.min(min.max(value))
}

/// `Math.round`: the nearest integer, halves up.
fn round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}
