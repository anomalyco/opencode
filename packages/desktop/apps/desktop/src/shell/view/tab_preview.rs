//! Desktop host adapter for `opencode-feature-tab-preview` (`features/tab-preview`).
//!
//! Keeps existing `crate::view::tab_preview::*` paths, kernel slot ownership, `Feature<App>`
//! registration, and `App` forwarding methods in `apps/desktop` over the decoupled feature crate.

#![forbid(unsafe_code)]

mod adapter;

use std::sync::Arc;

use opencode_feature_tab_preview::preview;
use opencode_ui::palette::Pal;
use rune::{Cx, El, Tx};

use crate::App;

#[cfg(feature = "perf-monitor")]
pub(crate) use adapter::estimated_bytes;
pub(crate) use adapter::{TabPreviewFeature, on_visibility, trim_idle, wake_epoch};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use adapter::{install, on_frame_drawn, on_window_focus};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use opencode_feature_tab_preview::floating::PopupBridge;
pub(crate) use opencode_feature_tab_preview::preview::Preview;
#[cfg(feature = "knobs")]
pub(crate) use opencode_feature_tab_preview::preview::{TAB_PREVIEW_KNOBS, TAB_PREVIEW_SURFACE};

/// `poll`: the warm streak ends, a card's opening comes due, blocks come and go, and native
/// `PopupHost` configure/retry/fallback events drain.
pub(crate) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    preview::poll(s, now, tx)
}

/// The card, floating natively via passive `PopupHost` when available or anchored at the window's
/// root on fallback (`tab-popover.tsx`, `tab-popover.css`).
pub(crate) fn view(s: &App, p: &Arc<Pal>, cx: &mut Cx<App>) -> Option<El> {
    preview::view(s, p, cx)
}
