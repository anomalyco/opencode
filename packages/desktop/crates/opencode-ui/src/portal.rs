//! Canonical same-window [`OverlayTarget`] host layers and default [`EscapeBand`] ranks for
//! inline [`El::portal`] placement.
//!
//! Triggers inside clipped or scrollable regions (including inside modal dialogs) attach overlays
//! via `.portal(portal::POPOVERS, content)` while each window shell mounts [`host_layers`] once
//! after its `opencode_kernel::OverlayDispatcher` layers.
//!
//! Host containers intentionally stay transparent, unraised, and role-less so empty layers add
//! zero pointer/wheel hit-testing overhead (`hit/register.rs`) and zero AccessKit wrapper noise.
//! When a portal's logical owner sits inside a `.raise()`d modal subtree, Rune lifts the relocated
//! portal above its owner automatically (`runtime/paint/state.rs`) and includes the portal subtree
//! in the enclosing modal's live surface (`runtime/input/focus/mod.rs`).

use rune::{El, EscapeBand, OverlayTarget, el};

/// Same-window host layer for portaled modal dialogs (default dismissal band: [`EscapeBand::MODAL`]).
pub const MODALS: OverlayTarget = OverlayTarget::new("opencode.modals");

/// Same-window host layer for portaled popovers, menus, and listboxes above dialogs
/// (default dismissal band: [`EscapeBand::POPOVER`]).
pub const POPOVERS: OverlayTarget = OverlayTarget::new("opencode.popovers");

/// Same-window host layer for portaled tooltips and transient hover chrome above popovers
/// (default dismissal band: [`EscapeBand::TOOLTIP`]).
pub const TOOLTIPS: OverlayTarget = OverlayTarget::new("opencode.tooltips");

/// Builds a full-window, click-through [`El::overlay_target`] container carrying a default
/// [`EscapeBand`] inherited by surfaces portaled into `target`.
pub fn host(key: &'static str, target: OverlayTarget, band: EscapeBand) -> El {
    el().key(key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .escape_band(band)
        .overlay_target(target)
}

/// Active same-window overlay host layers mounted by each window shell.
///
/// Currently mounts only `POPOVERS` so unused `MODALS` and `TOOLTIPS` host elements are not
/// allocated every frame; those constants remain available via [`host`] when inline modal or
/// tooltip callers adopt them.
pub fn host_layers() -> [El; 1] {
    [host("overlay-target-popovers", POPOVERS, EscapeBand::POPOVER)]
}
