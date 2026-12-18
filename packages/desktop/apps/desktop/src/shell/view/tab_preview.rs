//! Desktop's tab hover preview (`tab-popover.tsx`, `tab-popover-machine.ts`, `tab-popover.css`):
//! resting on a session tab for 750 ms shows a card with its project, its whole title, its
//! folder, and (when multiple servers are listed and the tab isn't on the built-in server) its
//! server name; once one has shown, the next tab's card shows at once while the pointer hops
//! across tabs within 500 ms. It comes and goes without animating, snapped under a top tab
//! (`bottom-start`, 6 away) or beside a side tab (`right-start` / `left-start` in RTL, 6 away,
//! `#63074`). A drag, a press, a rename or the tab's menu keeps it away.
//!
//! All state transitions, hover/scroll gating, card building, and floating popup coordination live
//! behind [`host::TabPreviewHost`] so the submodules are ready to extract into a standalone feature
//! crate; this module and [`adapter`] preserve existing `crate::view::tab_preview::*` paths, kernel
//! slot ownership, `Feature<App>` registration, and `App` methods for desktop callers.

#![forbid(unsafe_code)]

mod adapter;
mod card;
mod floating;
mod host;
#[cfg(not(target_arch = "wasm32"))]
mod machine;
#[cfg(not(target_arch = "wasm32"))]
mod popup_host;
mod preview;
mod scroll;

use std::sync::Arc;

use opencode_ui::palette::Pal;
use rune::{Cx, El, Tx};

use crate::App;

#[cfg(feature = "perf-monitor")]
pub(crate) use adapter::estimated_bytes;
pub(crate) use adapter::{TabPreviewFeature, on_visibility, trim_idle, wake_epoch};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use adapter::{install, on_frame_drawn, on_window_focus};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use floating::PopupBridge;
pub(crate) use preview::{Preview, TAB_PREVIEW_KNOBS, TAB_PREVIEW_SURFACE};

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
