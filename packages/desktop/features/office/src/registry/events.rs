//! Apply engine status changes and sidecar responses to the document registry.

use std::sync::Arc;

use office_protocol::{Kind, Request, Response};

use super::{
    Bitmap, BitmapPixels, Doc, Open, OpenAnswer, OpenedDocument, REGISTRY, Registry, SheetFrame,
    State, UI, bitmaps, gpu, next_bitmap_seq, reopen, send_asks, send_open,
};
use crate::engine::{self, EngineEvent, EngineStatus};
use crate::sheet::select::Selection;
use crate::sheet::state::{Ask, UiEffect};

/// Polls engine status changes and sidecar replies; returns true when any view should redraw.
pub fn poll() -> bool {
    let events = engine::drain_events();
    let mut changed = false;
    REGISTRY.with_borrow_mut(|r| {
        for event in events {
            changed |= match event {
                EngineEvent::Hello { gpu_lane, child_pid } => {
                    crate::gpu_lane::on_engine_hello(gpu_lane, child_pid) && gpu::invalidate_pending_in(r, false)
                }
                EngineEvent::StatusChanged(status) => on_engine_status(r, status),
                EngineEvent::Message(resp, payload) => on_message(r, *resp, payload),
            };
        }
        bitmaps::evict_idle_if_due(r);
    });
    changed
}

fn on_engine_status(r: &mut Registry, status: EngineStatus) -> bool {
    match status {
        EngineStatus::Ready => {
            let mut changed = false;
            for (id, doc) in r.docs.iter_mut() {
                match &mut doc.state {
                    State::WaitingForEngine { waiters } => {
                        let waiters = std::mem::take(waiters);
                        doc.opened_with_cjk = send_open(*id, doc.kind, &doc.bytes);
                        doc.needs_engine_reopen = false;
                        doc.state = State::Opening { waiters };
                        doc.version += 1;
                        changed = true;
                    }
                    State::Opening { .. } | State::Open(_) if doc.needs_engine_reopen => {
                        doc.opened_with_cjk = send_open(*id, doc.kind, &doc.bytes);
                        doc.needs_engine_reopen = false;
                        changed = true;
                    }
                    _ => {}
                }
            }
            changed
        }
        EngineStatus::Failed(fault) => {
            let _ = crate::gpu_lane::on_engine_stopped();
            let reason = fault.to_string();
            let mut changed = false;
            for (id, doc) in r.docs.iter_mut() {
                match &mut doc.state {
                    State::WaitingForEngine { waiters } | State::Opening { waiters } => {
                        for (done, size) in waiters.drain(..) {
                            done(OpenAnswer::placeholder(*id, doc.kind, size));
                        }
                    }
                    State::Open(_) => opencode_kernel::diag_eprintln!("office: sidecar stopped while viewing doc {id}: {reason}"),
                    State::RenderFailed(_) | State::Failed => continue,
                }
                doc.opened_with_cjk = false;
                doc.needs_engine_reopen = false;
                doc.state = State::WaitingForEngine { waiters: Vec::new() };
                doc.version += 1;
                changed = true;
            }
            changed
        }
        EngineStatus::Idle | EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Starting => r.bump_waiting(),
    }
}

fn on_message(r: &mut Registry, resp: Response, payload: Vec<u8>) -> bool {
    let resp = match resp {
        Response::Hello { .. } => return false,
        Response::GpuLane { status } => return crate::gpu_lane::on_engine_status(status) && gpu::invalidate_pending_in(r, true),
        Response::GpuSlotRegistered { slot } => return crate::gpu_lane::on_slot_registered(slot) && gpu::invalidate_pending_in(r, true),
        Response::GpuSlotRetired { epoch, slot_id, generation } => {
            let _ = crate::gpu_lane::on_slot_retired(epoch, slot_id, generation);
            return false;
        }
        other => other,
    };
    let Some(doc_id) = gpu::response_doc_id(&resp) else { return false };
    let is_opened = matches!(resp, Response::Opened { .. });
    let is_bitmap = matches!(resp, Response::Page { .. } | Response::PageGpu { .. } | Response::Frame { .. } | Response::FrameGpu { .. });
    let Some(doc) = r.docs.get_mut(&doc_id) else {
        gpu::discard_orphan_gpu(&resp);
        return false;
    };
    let changed = step_doc(doc_id, doc, resp, payload);
    if changed {
        doc.version += 1;
    }
    let needs_cjk_reload = is_opened && doc.wants_cjk && !doc.opened_with_cjk && crate::cjk::pack_dir().is_some();
    if changed && is_bitmap {
        bitmaps::enforce_global_budget(r, Some(doc_id));
    }
    if needs_cjk_reload {
        reopen::reopen_all_in(r);
    }
    changed || needs_cjk_reload
}

fn push_ui(effect: Option<UiEffect>) -> bool {
    let changed = effect.is_some();
    UI.with_borrow_mut(|ui| ui.extend(effect));
    changed
}

fn step_doc(id: u64, doc: &mut Doc, resp: Response, payload: Vec<u8>) -> bool {
    match (&mut doc.state, resp) {
        (State::Opening { waiters }, Response::Opened { opened, .. }) => {
            doc.wants_cjk = opened.wants_cjk;
            if opened.wants_cjk {
                crate::cjk::want();
            }
            let record = OpenedDocument { id, kind: doc.kind, pages: opened.pages.len(), sheets: opened.sheets.clone() };
            for (done, size) in waiters.drain(..) {
                done(OpenAnswer { size, document: Some(record.clone()), error: None });
            }
            if doc.kind == Kind::Spreadsheet && !opened.sheets.is_empty() {
                engine::send(Request::Layout { doc_id: id, sheet: 0 }, None);
            }
            doc.state = State::Open(Box::new(Open::new(opened.pages, opened.sheets)));
            true
        }
        (State::Opening { waiters }, Response::Failed { error, .. }) => {
            opencode_kernel::diag_eprintln!("office: {error}");
            if waiters.is_empty() {
                doc.state = State::RenderFailed(error);
            } else {
                for (done, size) in waiters.drain(..) {
                    done(OpenAnswer { size, document: None, error: Some(error.clone()) });
                }
                doc.state = State::Failed;
            }
            true
        }
        (State::Open(open), Response::Opened { opened, .. }) => reopen::apply_reopened(id, doc.kind, &mut doc.wants_cjk, open, opened),
        (State::Open(_), Response::Failed { error, .. }) => {
            opencode_kernel::diag_eprintln!("office: document worker failed: {error}");
            doc.state = State::RenderFailed(error);
            true
        }
        (State::Open(open), Response::Page { page, ticket, css_width, css_height, pixel_width, pixel_height, .. }) => {
            if let Some(slot) = open.bitmaps.get_mut(&page)
                && slot.ticket == ticket
            {
                slot.bitmap = Some(Arc::new(Bitmap { seq: next_bitmap_seq(), css_width, css_height, pixel_width, pixel_height, pixels: BitmapPixels::Rgba(payload) }));
                slot.failed = false;
                bitmaps::enforce_budget(open);
                return open.bitmaps.get(&page).is_some_and(|s| s.bitmap.is_some());
            }
            false
        }
        (State::Open(open), Response::PageGpu { page, ticket, css_width, css_height, frame, .. }) => {
            gpu::accept_page_gpu(id, open, page, ticket, css_width, css_height, frame, &payload)
        }
        (State::Open(open), Response::PageFailed { page, ticket, error, .. }) => {
            opencode_kernel::diag_eprintln!("office: page {page} failed: {error}");
            if let Some(slot) = open.bitmaps.get_mut(&page)
                && slot.ticket == ticket
            {
                slot.failed = true;
                return true;
            }
            false
        }
        (State::Open(open), Response::Layout { sheet, layout, .. }) if sheet == open.sheet.index => {
            open.sheet.layout = layout.ok().map(Arc::new);
            let asks: Vec<Ask> = match (open.sheet.target.take(), &open.sheet.layout) {
                (Some(cell), Some(layout)) => open.sheet.grid.go_to(cell, layout),
                _ => open.sheet.grid.select(Selection::default()).into_iter().collect(),
            };
            send_asks(id, sheet, asks);
            true
        }
        (State::Open(open), Response::Cells { sheet, range, ticket, cells, .. }) if sheet == open.sheet.index => {
            open.sheet.grid.cells_read(ticket, range, cells);
            true
        }
        (State::Open(open), Response::Copied { sheet, ticket, copy, .. }) if sheet == open.sheet.index => {
            push_ui(open.sheet.grid.copied(ticket, copy))
        }
        (State::Open(open), Response::Position { sheet, ticket, rect, .. }) if sheet == open.sheet.index => {
            let Some(layout) = &open.sheet.layout else { return false };
            push_ui(open.sheet.grid.positioned(ticket, rect, layout, &crate::sheet::scroll_key(id)))
        }
        (State::Open(open), Response::Frame { sheet, ticket, css_width, css_height, pixel_width, pixel_height, grid, links, viewport, .. })
            if sheet == open.sheet.index && ticket > open.sheet.shown_ticket && ticket <= open.sheet.ticket =>
        {
            open.sheet.shown_ticket = ticket;
            open.sheet.frame = Some(Arc::new(SheetFrame {
                bitmap: Bitmap { seq: next_bitmap_seq(), css_width, css_height, pixel_width, pixel_height, pixels: BitmapPixels::Rgba(payload) },
                grid,
                links,
                viewport,
            }));
            true
        }
        (State::Open(open), Response::FrameGpu { sheet, ticket, css_width, css_height, grid, links, viewport, frame, .. }) => {
            gpu::accept_sheet_gpu(id, open, sheet, ticket, css_width, css_height, grid, links, viewport, frame, &payload)
        }
        (State::Open(open), Response::FrameFailed { sheet, ticket, error, .. }) if sheet == open.sheet.index && ticket == open.sheet.ticket => {
            open.sheet.asked = None;
            opencode_kernel::diag_eprintln!("office: sheet frame failed: {error}");
            false
        }
        (_, other) => {
            gpu::discard_orphan_gpu(&other);
            false
        }
    }
}
