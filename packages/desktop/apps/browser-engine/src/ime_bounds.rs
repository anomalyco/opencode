//! Translates windowless CEF's `OnImeCompositionRangeChanged` bounds into `EngineMsg::ImeCursor`.

use std::sync::{Arc, Mutex};

use cef::Rect;

use crate::handlers::ViewRectState;
use crate::output::Output;
use crate::wire::EngineMsg;

/// Picks the trailing positive-height character box (or collapsed caret rect) from CEF's
/// `character_bounds`, clamps it to the tab's view rect (window points), and emits
/// `EngineMsg::ImeCursor`. Empty slices and zero-height entries are ignored so committing or
/// cancelling a composition leaves the host's last valid caret rect intact until the next click
/// or composition update.
pub(crate) fn emit(
    tab_id: u64,
    view_state: &Arc<Mutex<ViewRectState>>,
    out_tx: &Output,
    character_bounds: Option<&[Rect]>,
) {
    let Some(bounds) = character_bounds else { return };
    let Some(tail) = bounds.iter().rev().find(|r| r.height > 0) else { return };
    let (view_w, view_h) = {
        let v = view_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (v.width_pt.round().max(1.0) as i32, v.height_pt.round().max(1.0) as i32)
    };
    let w = tail.width.clamp(0, view_w);
    let h = tail.height.clamp(1, view_h);
    let x = tail.x.clamp(0, (view_w - w).max(0));
    let y = tail.y.clamp(0, (view_h - h).max(0));
    let _ = out_tx.send(EngineMsg::ImeCursor {
        tab_id,
        x,
        y,
        width: w as u32,
        height: h as u32,
    });
}
