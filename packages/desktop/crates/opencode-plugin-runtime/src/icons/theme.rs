#![forbid(unsafe_code)]
//! Static theme and fallback icon resolution for [`super::resolve`].
//!
//! On `wasm32`, keeps a small Frame-0 match table of host-chrome and dormant built-in plugin
//! icons eager while deferring the full `rune_theme_opencode::icons::ALL` map behind a one-shot
//! hook (`register_theme_icon_lookup`) and an on-miss waker (`register_theme_icon_waker`).

use std::collections::HashMap;
use std::sync::OnceLock;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicU8, Ordering};

use rune::Icon;
use rune_theme_opencode::icons as ic;

/// Desktop's `clock` icon (`packages/ui/src/icons/catalog.ts`), as the Automations page draws it.
pub static CLOCK_ICON: Icon = Icon {
    name: "clock",
    view: 16.0,
    body: r#"<path d="M14.5 8C14.5 11.5899 11.5899 14.5 8 14.5C4.41015 14.5 1.5 11.5899 1.5 8C1.5 4.41015 4.41015 1.5 8 1.5C11.5899 1.5 14.5 4.41015 14.5 8Z" stroke="currentColor"/><path d="M8 4.5V8L10.5 9.75" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Desktop's `terminal` icon (`additional-icons.ts`): a prompt in a box.
pub static TERMINAL_ICON: Icon = Icon {
    name: "terminal-tab",
    view: 20.0,
    body: r#"<path d="M6.5 8L8.64286 10L6.5 12M10.9286 12H13.5M2 18H18V2H2V18Z" stroke="currentColor" stroke-linecap="square" fill="none"/>"#,
};

/// Explicit load lifecycle for the deferred `rune_theme_opencode::icons::ALL` lookup on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeIconLoadState { Idle, Requested, Loading, Loaded, Failed { stale: bool } }

#[cfg(target_arch = "wasm32")]
impl ThemeIconLoadState {
    const fn to_u8(self) -> u8 {
        match self {
            Self::Idle => 0, Self::Requested => 1, Self::Loading => 2,
            Self::Loaded => 3, Self::Failed { stale: false } => 4, Self::Failed { stale: true } => 5,
        }
    }
}

#[cfg(target_arch = "wasm32")]
static THEME_LOOKUP: OnceLock<fn(&str) -> Option<&'static Icon>> = OnceLock::new();
#[cfg(target_arch = "wasm32")]
static THEME_WAKER: OnceLock<fn()> = OnceLock::new();
#[cfg(target_arch = "wasm32")]
static LOAD_STATE: AtomicU8 = AtomicU8::new(ThemeIconLoadState::Idle.to_u8());

#[cfg(target_arch = "wasm32")]
fn transition(from: ThemeIconLoadState, to: ThemeIconLoadState) -> bool {
    LOAD_STATE.compare_exchange(from.to_u8(), to.to_u8(), Ordering::AcqRel, Ordering::Acquire).is_ok()
}

/// Installs the full `rune_theme_opencode::icons::ALL` lookup on `wasm32` (idempotent) and
/// bumps the icon-pool generation so cached TLS fallback hits clear before the next resolution.
#[cfg(target_arch = "wasm32")]
pub fn register_theme_icon_lookup(lookup: fn(&str) -> Option<&'static Icon>) {
    if THEME_LOOKUP.set(lookup).is_ok() {
        LOAD_STATE.store(ThemeIconLoadState::Loaded.to_u8(), Ordering::Release);
        super::NAMED.fetch_add(1, Ordering::Release);
        super::clear_tls_resolved();
    }
}

/// Registers the one-shot host waker notified when a `wasm32` lookup misses the eager table.
#[cfg(target_arch = "wasm32")] #[doc(hidden)]
pub fn register_theme_icon_waker(wake: fn()) { let _registered = THEME_WAKER.set(wake); }

/// Returns `true` once the deferred full theme icon lookup has been installed on `wasm32`.
#[cfg(target_arch = "wasm32")] #[doc(hidden)]
pub fn has_theme_icon_lookup() -> bool { THEME_LOOKUP.get().is_some() }

/// Returns `true` when an on-miss load request is waiting for the host loader on `wasm32`.
#[cfg(target_arch = "wasm32")] #[doc(hidden)]
pub fn has_theme_icon_request() -> bool { LOAD_STATE.load(Ordering::Acquire) == ThemeIconLoadState::Requested.to_u8() }

/// Claims a pending on-miss load request on `wasm32`, transitioning `Requested -> Loading`.
#[cfg(target_arch = "wasm32")] #[doc(hidden)]
pub fn take_theme_icon_request() -> bool { transition(ThemeIconLoadState::Requested, ThemeIconLoadState::Loading) }

/// Records the host loader's current [`ThemeIconLoadState`] on `wasm32`.
#[cfg(target_arch = "wasm32")] #[doc(hidden)]
pub fn set_theme_icon_load_state(state: ThemeIconLoadState) { LOAD_STATE.store(state.to_u8(), Ordering::Release); }

/// Looks up `name` across the full `rune_theme_opencode::icons::ALL` catalog, indexing it on
/// first use.
#[cfg_attr(target_arch = "wasm32", inline(never))]
pub fn lookup_all_theme_icons(name: &str) -> Option<&'static Icon> {
    static BY_NAME: OnceLock<HashMap<&'static str, &'static Icon>> = OnceLock::new();
    BY_NAME.get_or_init(|| ic::ALL.iter().rev().map(|i| (i.name, *i)).collect()).get(name).copied()
}

/// Prebaked Frame-0 theme icons for host-chrome literals and dormant built-in plugin records
/// (`16` eager; `151` of `167` deferred). `code` and `terminal` are included so they resolve to
/// `ic::CODE` and `ic::TERMINAL` instead of falling through to [`panel_icon`]'s `ic::CODE_LINES`
/// and [`TERMINAL_ICON`].
#[cfg(target_arch = "wasm32")]
fn frame0_theme_icon(name: &str) -> Option<&'static Icon> {
    Some(match name {
        "chevron-right" => &ic::CHEVRON_RIGHT,
        "code" => &ic::CODE,
        "comment" => &ic::COMMENT,
        "console" => &ic::CONSOLE,
        "file-tree" => &ic::FILE_TREE,
        "folder" => &ic::FOLDER,
        "globe" => &ic::GLOBE,
        "info" => &ic::INFO,
        "lock" => &ic::LOCK,
        "photo" => &ic::PHOTO,
        "plus" => &ic::PLUS,
        "review" => &ic::REVIEW,
        "status" => &ic::STATUS,
        "terminal" => &ic::TERMINAL,
        "warning" => &ic::WARNING,
        "window-analytics" => &ic::WINDOW_ANALYTICS,
        _ => return None,
    })
}

/// Desktop's theme icon named `name`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn theme_icon(name: &str) -> Option<&'static Icon> { lookup_all_theme_icons(name) }

/// Desktop's theme icon named `name`, checking the eager Frame-0 table before the deferred full
/// catalog hook and waking the registered host loader once on the first miss.
#[cfg(target_arch = "wasm32")]
pub(super) fn theme_icon(name: &str) -> Option<&'static Icon> {
    if let Some(icon) = frame0_theme_icon(name) { return Some(icon); }
    if let Some(lookup) = THEME_LOOKUP.get() { return lookup(name); }
    if transition(ThemeIconLoadState::Idle, ThemeIconLoadState::Requested) && let Some(&wake) = THEME_WAKER.get() { wake(); }
    None
}

/// Fallback icon lookup for standard panel icon names (matching `opencode-feature-panels`'s
/// `icon_by_name`).
pub fn panel_icon(name: &str) -> &'static Icon {
    match name {
        "globe" => &ic::GLOBE,
        // Desktop's `terminal` icon: the prompt in its box, as the terminal tabs draw it.
        "terminal" => &TERMINAL_ICON,
        "console" => &ic::CONSOLE,
        "review" => &ic::REVIEW,
        "code" => &ic::CODE_LINES,
        "file-tree" => &ic::FILE_TREE,
        "clock" => &CLOCK_ICON,
        _ => &ic::FOLDER,
    }
}
