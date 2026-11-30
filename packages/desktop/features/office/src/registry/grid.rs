//! Spreadsheet sheet-switching, viewport framing, pointer, keyboard, link, and clipboard operations
//! on top of the Office document registry.

use std::sync::Arc;

use office_protocol::{HyperlinkRegion, Request, SheetLayout};

use super::{REGISTRY, Sheet, SheetFrame, State, Target, UI};
use crate::engine;
use crate::sheet::pointer::PointerEvent;
use crate::sheet::select::{self, Cell, Selection};
use crate::sheet::state::{Ask, Grid, UiEffect};

pub fn set_sheet(id: u64, sheet: usize) {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        if open.sheet.index == sheet {
            return;
        }
        open.sheet = Sheet { index: sheet, ticket: open.sheet.ticket, ratio: open.sheet.ratio, ..Sheet::default() };
        engine::send(Request::Layout { doc_id: id, sheet }, Vec::new());
        doc.version += 1;
    });
}

pub fn show_sheet(id: u64, viewport: [f64; 4]) {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        let rounded = viewport.map(f64::round);
        if open.sheet.asked == Some(rounded) || rounded[2] < 1.0 || rounded[3] < 1.0 {
            return;
        }
        open.sheet.asked = Some(rounded);
        open.sheet.ticket += 1;
        let ratio = if open.sheet.ratio > 0.0 { open.sheet.ratio } else { 1.0 };
        let pw = (rounded[2] * ratio).round().max(1.0) as u32;
        let ph = (rounded[3] * ratio).round().max(1.0) as u32;
        engine::send(
            Request::RenderFrame {
                doc_id: id,
                sheet: open.sheet.index,
                viewport: rounded,
                ratio,
                pixel_width: pw,
                pixel_height: ph,
                ticket: open.sheet.ticket,
            },
            Vec::new(),
        );
    });
}

pub fn drawn_at(mark: u32, ratio: f64) {
    REGISTRY.with_borrow_mut(|r| {
        let Some((id, Target::Sheet)) = r.marks.get(&mark).copied() else { return };
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        if (open.sheet.ratio - ratio).abs() < 0.001 {
            return;
        }
        open.sheet.ratio = ratio;
        let Some(viewport) = open.sheet.asked else { return };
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
            Vec::new(),
        );
    });
}

pub(super) fn send_asks(doc_id: u64, sheet: usize, asks: Vec<Ask>) {
    for ask in asks {
        let req = match ask {
            Ask::Cells { range, ticket, purpose } => Request::Cells { doc_id, sheet, range, ticket, purpose },
            Ask::Position { cell, ticket } => Request::Position { doc_id, sheet, cell, ticket },
        };
        engine::send(req, Vec::new());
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
        let index = open.sheets.iter().position(|s| s.to_lowercase() == sheet.to_lowercase())?;
        *changed = true;
        doc.version += 1;
        if index == open.sheet.index {
            let asks = open.sheet.grid.go_to(target, &layout);
            send_asks(id, index, asks);
            return None;
        }
        open.sheet = Sheet { index, ticket: open.sheet.ticket, ratio: open.sheet.ratio, target: Some(target), ..Sheet::default() };
        engine::send(Request::Layout { doc_id: id, sheet: index }, Vec::new());
        None
    })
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
