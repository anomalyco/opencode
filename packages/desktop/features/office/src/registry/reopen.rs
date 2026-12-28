//! CJK font-pack reload and sidecar recycle coordination for open Office documents.
//!
//! When the optional CJK font pack finishes downloading while one or more documents that requested
//! CJK scripts are already open, recycles the `opencode-office-engine` sidecar so every document
//! reopens with a clean engine process and complete font pack while preserving user scroll, zoom,
//! active sheet, and spreadsheet cell selection.

use office_protocol::{Kind, Opened, Request};

use super::{Open, REGISTRY, Registry, State, gpu, now_serial};
use crate::engine::{self, EngineStatus};

/// Triggers a clean sidecar recycle (or in-place reopen fallback) whenever any open document
/// requires CJK scripts and was opened before the CJK font pack finished downloading.
pub(super) fn reopen_all_in(r: &mut Registry) {
    let Some(cjk_dir) = crate::cjk::pack_dir().map(|p| p.to_string_lossy().into_owned()) else {
        return;
    };
    let needs_cjk = r
        .docs
        .values()
        .any(|d| matches!(d.state, State::Open(_)) && d.wants_cjk && !d.opened_with_cjk);
    if !needs_cjk {
        return;
    }
    for doc in r.docs.values_mut() {
        if matches!(doc.state, State::Open(_) | State::Opening { .. }) {
            doc.needs_engine_reopen = true;
        }
    }
    if engine::restart() {
        let _ = gpu::invalidate_pending_in(r, false);
        return;
    }
    if engine::status() == EngineStatus::Ready {
        for (id, doc) in r.docs.iter_mut() {
            if matches!(doc.state, State::Open(_)) && doc.needs_engine_reopen {
                doc.needs_engine_reopen = false;
                doc.opened_with_cjk = true;
                engine::send(
                    Request::Reopen {
                        doc_id: *id,
                        cjk_dir: Some(cjk_dir.clone()),
                        now_serial: now_serial(),
                    },
                    None,
                );
            }
        }
    }
}

/// Reopens any open CJK documents after the optional CJK font pack finishes installing.
pub fn reopen_all() {
    REGISTRY.with_borrow_mut(reopen_all_in);
}

/// Applies a fresh `Response::Opened` payload to an already-open document (after a CJK reload or
/// sidecar restart), invalidating stale rendered bitmaps while preserving scroll, zoom, active
/// sheet, layout, and cell selection.
pub(super) fn apply_reopened(
    id: u64,
    kind: Kind,
    wants_cjk: &mut bool,
    open: &mut Open,
    opened: Opened,
) -> bool {
    *wants_cjk = opened.wants_cjk;
    if opened.wants_cjk {
        crate::cjk::want();
    }
    open.pages = std::sync::Arc::from(opened.pages);
    open.sheets = std::sync::Arc::from(opened.sheets);
    #[cfg(target_os = "macos")]
    if open.bitmaps.values().any(|s| {
        s.bitmap.as_ref().is_some_and(|b| {
            matches!(b.pixels, super::BitmapPixels::GpuPending(_) | super::BitmapPixels::GpuImported { .. })
        })
    }) {
        super::bitmaps::note_mac_gpu_evicted();
    }
    open.bitmaps.clear();
    open.anchor_page = None;
    open.painted_range = None;
    open.paint_epoch = 0;
    // Reject any in-flight frame rendered before this reopen (e.g. before CJK fonts arrived).
    open.sheet.shown_ticket = open.sheet.ticket;
    if kind == Kind::Spreadsheet && !open.sheets.is_empty() {
        if open.sheet.index >= open.sheets.len() {
            open.sheet.index = 0;
            open.sheet.layout = None;
        }
        if open.sheet.layout.is_none() {
            engine::send(Request::Layout { doc_id: id, sheet: open.sheet.index }, None);
        }
        if let Some(viewport) = open.sheet.asked {
            open.sheet.ticket += 1;
            let ratio = if open.sheet.ratio > 0.0 { open.sheet.ratio } else { 1.0 };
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
        } else {
            open.sheet.frame = None;
        }
    } else {
        open.sheet.frame = None;
        open.sheet.asked = None;
    }
    true
}
