//! Virtual-list scroll slot retained for kernel registration and lifecycle cleanup.
//!
//! `rune-psychoscript`'s built-in `ui.virtualList` natively handles 0-based `renderRow`,
//! `rowKey`, `onVisibleRows`, and `scrollToIndex` inside its per-VM `ScrollState` (cleared
//! automatically on VM swap/reload), so no host wrapper around `@rune/ui` is required.

use opencode_kernel::Slot;

use crate::App;

/// Per-window virtual-list scroll slot (kept registered for kernel slot compatibility).
#[derive(Default)]
pub struct VirtualListScroll;

/// Kernel-registered slot for plugin virtual-list scroll state.
pub(crate) static VIRTUAL_LIST_SCROLL: Slot<VirtualListScroll> = Slot::new();

/// Lifecycle cleanup hook for `plugin` on stop or reload (per-VM `scrollToIndex` state is owned
/// and cleared by `rune-psychoscript` itself).
pub fn clear_plugin(_app: &mut App, _plugin: &str) {}
