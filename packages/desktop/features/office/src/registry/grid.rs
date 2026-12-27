//! Spreadsheet sheet-switching, viewport framing, pointer, keyboard, link, and clipboard operations
//! on top of the Office document registry.

use std::sync::Arc;

use office_protocol::{HyperlinkRegion, Request, SheetLayout};

use super::{REGISTRY, Sheet, SheetFrame, State, Target, UI};
use crate::engine;
use crate::sheet::pointer::PointerEvent;
use crate::sheet::select::{self, Cell, Selection};
use crate::sheet::state::{Ask, Grid, UiEffect};

/// Soft pixel ceiling for overscanned sheet frames (~24 MiB RGBA8) so wide sidebars stay buffered
/// without bloating memory or stdio traffic on 4K displays.
const MAX_OVERSCAN_PIXELS: f64 = 6_000_000.0;
/// Maximum rasterized edge dimension, matching the sidecar's ceiling.
const MAX_OVERSCAN_DIM: f64 = 4096.0;

pub fn set_sheet(id: u64, sheet: usize) {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        if sheet >= open.sheets.len() || open.sheet.index == sheet {
            return;
        }
        let ticket = open.sheet.ticket;
        open.sheet = Sheet { index: sheet, ticket, shown_ticket: ticket, ratio: open.sheet.ratio, ..Sheet::default() };
        engine::send(Request::Layout { doc_id: id, sheet }, None);
        doc.version += 1;
    });
}

pub fn show_sheet(id: u64, viewport: [f64; 4]) {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        let visible = viewport.map(f64::round);
        if !visible.iter().all(|v| v.is_finite()) || visible[2] < 1.0 || visible[3] < 1.0 {
            return;
        }
        let ratio = if open.sheet.ratio > 0.0 { open.sheet.ratio } else { 1.0 };
        let prev_scroll = open.sheet.last_scroll;
        open.sheet.last_scroll = [visible[0], visible[1]];
        let Some(target) = buffered_viewport(visible, prev_scroll, open.sheet.asked, open.sheet.layout.as_deref(), ratio) else {
            return;
        };
        open.sheet.asked = Some(target);
        open.sheet.ticket += 1;
        let pw = (target[2] * ratio).round().max(1.0) as u32;
        let ph = (target[3] * ratio).round().max(1.0) as u32;
        engine::send(
            Request::RenderFrame {
                doc_id: id,
                sheet: open.sheet.index,
                viewport: target,
                ratio,
                pixel_width: pw,
                pixel_height: ph,
                ticket: open.sheet.ticket,
            },
            None,
        );
    });
}

/// Computes a direction-biased overscanned viewport around `visible`, or `None` when `asked`
/// already covers `visible` with safe hysteresis margin. Frozen axes always keep their origin
/// pinned to `visible` so frozen headers never drift off-screen.
fn buffered_viewport(
    visible: [f64; 4],
    prev_scroll: [f64; 2],
    asked: Option<[f64; 4]>,
    layout: Option<&SheetLayout>,
    ratio: f64,
) -> Option<[f64; 4]> {
    let [vx, vy, vw, vh] = [visible[0].max(0.0), visible[1].max(0.0), visible[2], visible[3]];
    let exact = [vx, vy, vw, vh];
    let Some(layout) = layout else {
        return (asked != Some(exact)).then_some(exact);
    };
    let frozen_x = layout.frozen_cols > 0;
    let frozen_y = layout.frozen_rows > 0;
    let base_pad_x = if vw >= 64.0 { (vw * 0.45).clamp(128.0, 448.0).min(vw * 0.5).round() } else { 0.0 };
    let base_pad_y = if vh >= 64.0 { (vh * 0.30).clamp(96.0, 288.0).min(vh * 0.5).round() } else { 0.0 };

    // Keep `lead + trail` constant (`1.3 * pad`) across moving and idle callbacks so the pixel-
    // budget scaling factor `s` does not oscillate when scroll settles.
    let split = |pad: f64, delta: f64, frozen: bool| -> (f64, f64) {
        if pad < 1.0 {
            (0.0, 0.0)
        } else if frozen {
            (0.0, (pad * 0.5).round())
        } else if delta > 0.0 {
            ((pad * 0.30).round(), pad)
        } else if delta < 0.0 {
            (pad, (pad * 0.30).round())
        } else {
            ((pad * 0.45).round(), (pad * 0.85).round())
        }
    };
    let (mut lx, mut tx) = split(base_pad_x, vx - prev_scroll[0], frozen_x);
    let (mut ly, mut ty) = split(base_pad_y, vy - prev_scroll[1], frozen_y);

    // Clamp overscan to the single-texture dimension and soft pixel budgets.
    let inv_r = 1.0 / ratio.max(0.1);
    let max_ex = (MAX_OVERSCAN_DIM * inv_r - vw).max(0.0);
    let max_ey = (MAX_OVERSCAN_DIM * inv_r - vh).max(0.0);
    if lx + tx > max_ex && lx + tx > 0.0 {
        let s = max_ex / (lx + tx);
        lx = (lx * s).floor();
        tx = (tx * s).floor();
    }
    if ly + ty > max_ey && ly + ty > 0.0 {
        let s = max_ey / (ly + ty);
        ly = (ly * s).floor();
        ty = (ty * s).floor();
    }
    let max_css_area = MAX_OVERSCAN_PIXELS * inv_r * inv_r;
    let base_area = vw * vh;
    let total_area = (vw + lx + tx) * (vh + ly + ty);
    if total_area > max_css_area {
        let s = if base_area >= max_css_area || total_area <= base_area {
            0.0
        } else {
            ((max_css_area - base_area) / (total_area - base_area)).clamp(0.0, 1.0)
        };
        lx = (lx * s).floor();
        tx = (tx * s).floor();
        ly = (ly * s).floor();
        ty = (ty * s).floor();
    }
    if !frozen_x && lx.min(tx) < 2.0 {
        (lx, tx) = (0.0, 0.0);
    }
    if !frozen_y && ly.min(ty) < 2.0 {
        (ly, ty) = (0.0, 0.0);
    }

    let covered = |v: f64, dim: f64, a: f64, adim: f64, lead: f64, trail: f64, base_pad: f64, frozen: bool| -> bool {
        let size_ok = adim <= dim + base_pad * 1.5 + 64.0;
        if frozen {
            return (v - a).abs() < 0.5 && adim + 0.5 >= dim && size_ok;
        }
        let min_pad = lead.min(trail);
        if min_pad < 2.0 {
            return v >= a && v + dim <= a + adim && size_ok;
        }
        // Strictly smaller than `min_pad` so a freshly requested buffer never re-triggers immediately.
        let trigger = (base_pad * 0.20).min((min_pad * 0.5).floor()).max(0.0);
        let left_ok = if a <= 0.0 { v >= 0.0 } else { v >= a + trigger };
        let right_ok = v + dim <= a + adim - trigger;
        left_ok && right_ok && size_ok
    };

    if let Some([ax, ay, aw, ah]) = asked
        && covered(vx, vw, ax, aw, lx, tx, base_pad_x, frozen_x)
        && covered(vy, vh, ay, ah, ly, ty, base_pad_y, frozen_y)
    {
        return None;
    }

    let x0 = (vx - lx).max(0.0).round();
    let y0 = (vy - ly).max(0.0).round();
    let bw = ((vx + vw + tx) - x0).max(vw).round();
    let bh = ((vy + vh + ty) - y0).max(vh).round();
    let target = [x0, y0, bw, bh];
    (asked != Some(target)).then_some(target)
}

pub fn drawn_at(mark: u32, ratio: f64) {
    REGISTRY.with_borrow_mut(|r| {
        let Some((id, Target::Sheet)) = r.marks.get(&mark).copied() else { return };
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        let css_w = open.sheet.frame.as_ref().map_or(1000.0, |f| f.bitmap.css_width).max(1.0);
        let tol = (1.0 / css_w).max(0.001);
        if !ratio.is_finite() || ratio <= 0.0 || (open.sheet.ratio - ratio).abs() < tol {
            return;
        }
        open.sheet.ratio = ratio;
        let Some(existing) = open.sheet.asked else { return };
        let view = open.sheet.grid.view;
        let visible = [
            f64::from(view.scroll[0]),
            f64::from(view.scroll[1]),
            f64::from(view.size[0] - view.header_w),
            f64::from(view.size[1] - crate::sheet::HEADER_H),
        ]
        .map(f64::round);
        // Re-clamp overscan at the new DPR so a 1x -> HiDPI upgrade cannot exceed texture/pixel budgets.
        let viewport = if visible.iter().all(|v| v.is_finite()) && visible[2] >= 1.0 && visible[3] >= 1.0 {
            buffered_viewport(visible, open.sheet.last_scroll, None, open.sheet.layout.as_deref(), ratio)
                .unwrap_or(existing)
        } else {
            existing
        };
        open.sheet.asked = Some(viewport);
        open.sheet.ticket += 1;
        let pw = (viewport[2] * ratio).round().max(1.0) as u32;
        let ph = (viewport[3] * ratio).round().max(1.0) as u32;
        engine::send(
            Request::RenderFrame {
                doc_id: id,
                sheet: open.sheet.index,
                viewport,
                ratio,
                pixel_width: pw,
                pixel_height: ph,
                ticket: open.sheet.ticket,
            },
            None,
        );
    });
}

pub(super) fn send_asks(doc_id: u64, sheet: usize, asks: Vec<Ask>) {
    for ask in asks {
        let req = match ask {
            Ask::Cells { range, ticket, purpose } => Request::Cells { doc_id, sheet, range, ticket, purpose },
            Ask::Position { cell, ticket } => Request::Position { doc_id, sheet, cell, ticket },
        };
        engine::send(req, None);
    }
}

fn with_grid<R>(id: u64, f: impl FnOnce(&mut Grid, &SheetLayout) -> (R, Vec<Ask>)) -> Option<R> {
    REGISTRY.with_borrow_mut(|r| {
        let doc = r.docs.get_mut(&id)?;
        let State::Open(open) = &mut doc.state else { return None };
        let layout = open.sheet.layout.clone()?;
        let before = open.sheet.grid.selection;
        let (out, asks) = f(&mut open.sheet.grid, &layout);
        send_asks(id, open.sheet.index, asks);
        if open.sheet.grid.selection != before {
            doc.version += 1;
        }
        Some(out)
    })
}

pub fn scrolled(id: u64, scroll: [f32; 2], size: [f32; 2], header_w: f32, frozen: [f32; 2]) {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        let grid = &mut open.sheet.grid;
        let resized = grid.view.size != size || grid.view.header_w != header_w;
        grid.view = crate::sheet::state::View { scroll, size, header_w, frozen };
        let cells = [size[0] - header_w, size[1] - crate::sheet::HEADER_H];
        let layout = open.sheet.layout.as_ref().map_or([0.0; 2], |l| [l.width as f32, l.height as f32]);
        let near = (0..2).any(|i| scroll[i] + cells[i] > layout[i].max(grid.reach[i]) + cells[i] / 2.0);
        if near {
            grid.reach = [grid.reach[0].max(scroll[0] + cells[0]), grid.reach[1].max(scroll[1] + cells[1])];
        }
        if near || resized {
            doc.version += 1;
        }
    });
    let (w, h) = (size[0] - header_w, size[1] - crate::sheet::HEADER_H);
    show_sheet(id, [f64::from(scroll[0]), f64::from(scroll[1]), f64::from(w), f64::from(h)]);
}

pub fn pointer(id: u64, event: PointerEvent) -> (bool, Option<UiEffect>) {
    let (follow, mut changed) = with_grid(id, |grid, layout| {
        let before = grid.selection;
        let (asks, follow) = grid.pointer(event, layout);
        ((follow, grid.selection != before), asks)
    })
    .unwrap_or((None, false));
    let effect = follow.and_then(|cell| follow_link(id, cell, &mut changed));
    (changed, effect)
}

fn follow_link(id: u64, cell: Cell, changed: &mut bool) -> Option<UiEffect> {
    REGISTRY.with_borrow_mut(|r| {
        let doc = r.docs.get_mut(&id)?;
        let State::Open(open) = &mut doc.state else { return None };
        let layout = open.sheet.layout.clone()?;
        let name = open.sheets.get(open.sheet.index).cloned().unwrap_or_default();
        let frame = open.sheet.frame.clone()?;
        let link = link_at(&frame, &layout, &name, cell)?;
        if let Some(url) = office_protocol::link_url(link) {
            return Some(UiEffect::Open(url));
        }
        let (sheet, target) = office_protocol::link_location(link.location.as_deref()?, &name)?;
        let index = open.sheets.iter().position(|s| same_sheet_name(s, &sheet))?;
        *changed = true;
        doc.version += 1;
        if index == open.sheet.index {
            let asks = open.sheet.grid.go_to(target, &layout);
            send_asks(id, index, asks);
            return None;
        }
        let ticket = open.sheet.ticket;
        open.sheet = Sheet { index, ticket, shown_ticket: ticket, ratio: open.sheet.ratio, target: Some(target), ..Sheet::default() };
        engine::send(Request::Layout { doc_id: id, sheet: index }, None);
        None
    })
}

/// Whether sheet names `a` and `b` match case-insensitively (`to_lowercase` equality). Two
/// ASCII names compare in place; only a non-ASCII name pays for the Unicode lowercase copies.
fn same_sheet_name(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() { a.eq_ignore_ascii_case(b) } else { a.to_lowercase() == b.to_lowercase() }
}

pub fn link_at<'a>(frame: &'a SheetFrame, layout: &SheetLayout, sheet: &str, cell: Cell) -> Option<&'a HyperlinkRegion> {
    let [row, col] = select::at_cell(cell, &layout.merges).anchor;
    let link = frame.links.iter().find(|l| row >= l.top && row <= l.bottom && col >= l.left && col <= l.right)?;
    let follows = office_protocol::link_url(link).is_some()
        || link.location.as_deref().is_some_and(|l| office_protocol::link_location(l, sheet).is_some());
    follows.then_some(link)
}

pub fn sheet(id: u64) -> usize {
    REGISTRY.with_borrow(|r| match r.docs.get(&id).map(|d| &d.state) {
        Some(State::Open(open)) => open.sheet.index,
        _ => 0,
    })
}

pub fn drag_axis(id: u64) -> Option<crate::sheet::pointer::Axis> {
    REGISTRY.with_borrow(|r| match &r.docs.get(&id)?.state {
        State::Open(open) => open.sheet.grid.axis(),
        _ => None,
    })
}

pub fn key(id: u64, key: &rune::Key, mods: rune::Mods) -> (bool, Option<UiEffect>) {
    if matches!(key, rune::Key::Enter) && !mods.shift && !mods.alt && !mods.cmd && !mods.ctrl {
        let anchor = REGISTRY.with_borrow(|r| {
            let State::Open(open) = &r.docs.get(&id)?.state else { return None };
            let anchor = open.sheet.grid.selection.anchor;
            let name = open.sheets.get(open.sheet.index).map_or("", String::as_str);
            link_at(open.sheet.frame.as_deref()?, open.sheet.layout.as_ref()?, name, anchor).map(|_| anchor)
        });
        if let Some(cell) = anchor {
            let mut changed = false;
            return (true, follow_link(id, cell, &mut changed));
        }
    }
    let taken = with_grid(id, |grid, layout| match grid.key(key, mods, layout) {
        Some(asks) => (true, asks),
        None => (false, Vec::new()),
    })
    .unwrap_or(false);
    (taken, None)
}

pub fn copy(id: u64, too_large: &str, failed: &str) -> Option<UiEffect> {
    with_grid(id, |grid, layout| match grid.copy(layout, too_large, failed) {
        Ok(ask) => (None, vec![ask]),
        Err(toast) => (Some(toast), Vec::new()),
    })
    .flatten()
}

pub fn take_ui() -> Vec<UiEffect> {
    UI.with_borrow_mut(std::mem::take)
}

pub fn hit_target(id: u64) -> Option<(Arc<SheetFrame>, crate::sheet::state::View, Selection)> {
    REGISTRY.with_borrow(|r| {
        let State::Open(open) = &r.docs.get(&id)?.state else { return None };
        Some((open.sheet.frame.clone()?, open.sheet.grid.view, open.sheet.grid.selection))
    })
}
