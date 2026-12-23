//! Tabs mode's pinned area (`packages/app/src/shell/titlebar/pinned-area.tsx`, `pinned-area.css`,
//! #64668): loose pinned sessions and accordion-collapsible colored pin groups, rendered vertically
//! in side tabs and horizontally as icon-only pinned tabs in top tabs.
//!
//! On split `wasm32` builds (`all(target_arch = "wasm32", rune_wasm_split)`), the vertical/horizontal
//! view builders, group chrome, and context menus in [`split`] sit behind
//! `#[rune::split("pinned_tabs")]`, while [`SESSIONS_STACK`], [`SHORTCUT_LIMIT`],
//! [`has_visible_items`], and [`take_shortcut_uids`] stay eager so Frame 0 with zero visible pins
//! triggers no chunk load and preserves reactive subscriptions. While visible pins wait on the
//! chunk (or after a retryable/stale load failure), [`vertical`], [`vertical_with_nav`], and
//! [`horizontal`] return a compact placeholder or retry/reload control instead of `None` so side
//! tabs never show a false empty state or strand pinned navigation.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod split;

use rune::{El, Icon};

use crate::App;
use crate::palette::Pal;
use crate::tabs::pins::{self, PinColor, PinItem};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
macro_rules! split_call {
    ($fn:ident $(, $arg:expr)*) => {
        lazy::$fn($($arg),*)
    };
}
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
macro_rules! split_call {
    ($fn:ident $(, $arg:expr)*) => {
        split::$fn($($arg),*)
    };
}

/// `sessions-stack` (`packages/ui/src/icons/catalog.ts:393`): Home's glyph in every layout
/// (`packages/app/src/shell/titlebar/titlebar.tsx:427,438`, `opencode#66594`).
pub(crate) static SESSIONS_STACK: Icon = Icon {
    name: "sessions-stack",
    view: 16.0,
    body: r#"<path d="M3.5 3.5H12.5M1.5 5.5V12.5H14.5V5.5H12.5H3.5H1.5Z" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Maximum number of keyboard-shortcut badges (`⌘1–9`) resolved for pinned sessions.
pub(crate) const SHORTCUT_LIMIT: usize = 9;

/// Allocation-free check matching [`pins::visible_items`]: whether any pinned item is visible
/// (subscribes to `PINS`, server visibility, and Recent's hide preferences identically).
pub(crate) fn has_visible_items(s: &App) -> bool {
    pins::state(s).doc.items.iter().any(|item| match item {
        PinItem::Session(r) => pins::ref_visible(s, r),
        PinItem::Group(g) => g.sessions.iter().any(|r| pins::ref_visible(s, r)),
    })
}

/// Writes up to [`SHORTCUT_LIMIT`] non-closing UIDs from `order` into `out`, filtering before
/// truncating so a pending close in the top 9 promotes the next item identically to
/// `App::nav_order().iter().take(9)`.
pub(crate) fn take_shortcut_uids<'a>(s: &App, order: &'a [String], out: &mut [&'a str; SHORTCUT_LIMIT]) -> usize {
    let _ = s.kernel.slots.get(&crate::tabs::strip_motion::STRIP_MOTION);
    let mut len = 0;
    for uid in order {
        if !crate::tabs::strip_motion::closing_uid(s, uid) {
            out[len] = uid.as_str();
            len += 1;
            if len == out.len() {
                break;
            }
        }
    }
    len
}

/// 10×10 rounded-2 colored square (`[data-slot="pinned-group-rect"]`).
pub(crate) fn group_square(c: PinColor, dark: bool) -> El {
    split_call!(group_square, c, dark)
}

/// Vertical `PinnedArea` for side tabs, with a divider below it when `divider`.
pub(crate) fn vertical(s: &App, p: &Pal, divider: bool) -> Option<El> {
    if !has_visible_items(s) {
        return None;
    }
    split_call!(vertical, s, p, divider)
}

/// Vertical `PinnedArea` using a caller-supplied `nav_order` (only the first `SHORTCUT_LIMIT`
/// non-closing UIDs are inspected, and only while shortcut hints are active).
pub(crate) fn vertical_with_nav(s: &App, p: &Pal, divider: bool, nav_order: &[&str]) -> Option<El> {
    if !has_visible_items(s) {
        return None;
    }
    split_call!(vertical_with_nav, s, p, divider, nav_order)
}

/// Horizontal `PinnedArea` for top tabs (`pinned-area.tsx`, `orientation="horizontal"`):
/// leading divider, icon-only pinned sessions and outlined groups, trailing divider.
pub(crate) fn horizontal(s: &App, p: &Pal) -> Option<El> {
    if !has_visible_items(s) {
        return None;
    }
    split_call!(horizontal, s, p)
}

/// A header's chevron that shows immediately with the pointer over the header's row or with the
/// keyboard's focus on its toggle (the ancestor keyed `toggle`), and always where the pointer
/// cannot hover (`pinned-area.tsx:376`, `recent-sessions.tsx:1222-1225`, opencode#66265).
/// It rotates over 150 ms when toggled.
pub(super) fn group_chevron(p: &Pal, open: bool, toggle: &str) -> El {
    split_call!(group_chevron, p, open, toggle)
}

/// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn setup_waker(s: &mut App, waker: rune::Waker) {
    lazy::setup_waker(s, waker);
}

/// Clears pending pinned-tabs split requests and disarms wake timers on window close.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn on_close(s: &mut App) {
    lazy::on_close(s);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy {
    use std::cell::Cell;

    use opencode_i18n::t;
    use opencode_kernel::Slot;
    use opencode_ui::focus::FocusExt as _;
    use rune::{El, Tx, WakeKey, Waker, col, el, row, spacer, text};
    use session_view::style::UI;

    use super::split;
    use crate::App;
    use crate::palette::Pal;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };
    use crate::tabs::pins::{self, PinColor};

    /// Unique even ASCII `WakeKey` (`b"pin_tab0"`, LSB `0`, disjoint from all other split keys).
    const PINNED_TABS_WAKE_KEY: WakeKey = WakeKey::new(0x7069_6e5f_7461_6230);
    const SURFACE_NAME: &str = "pinned tabs";

    /// Per-window lazy split slot (`0` new `App` fields; populated on first visible pin demand).
    static PINNED_TABS_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum BridgeState {
        #[default]
        Idle,
        Requested { retry: bool },
        Loading,
        Failed { stale: bool },
        Ready,
    }

    /// `Copy` vtable of plain function pointers installed when `#[rune::split("pinned_tabs")]` loads.
    #[derive(Clone, Copy)]
    struct PinnedTabsModule {
        vertical: fn(&App, &Pal, bool) -> Option<El>,
        vertical_with_nav: fn(&App, &Pal, bool, &[&str]) -> Option<El>,
        horizontal: fn(&App, &Pal) -> Option<El>,
        group_square: fn(PinColor, bool) -> El,
        group_chevron: fn(&Pal, bool, &str) -> El,
    }

    thread_local! {
        static LOCAL: HookSplitLocal = const { HookSplitLocal::new() };
        static MODULE: Cell<Option<PinnedTabsModule>> = const { Cell::new(None) };
        static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
        static DEFERRED: Cell<bool> = const { Cell::new(false) };
        static CLOSED: Cell<bool> = const { Cell::new(false) };
    }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &PINNED_TABS_SPLIT,
        local: &LOCAL,
        wake_key: PINNED_TABS_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || {},
        has_request,
        take_requests,
        set_loading,
        set_failed,
        on_close_discard: Some(reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|s, tx, changed| {
                if changed && DEFERRED.get() {
                    repaint(s, tx);
                }
            }),
            on_retry_pending: Some(|s, tx| {
                if DEFERRED.get() {
                    repaint(s, tx);
                }
            }),
        },
    };

    fn repaint(s: &App, tx: &mut Tx) {
        if s.kernel.slots.try_untracked(&pins::PINS).is_some() {
            s.kernel.slots.touch(&pins::PINS);
        }
        invalidate_instant(tx);
    }

    #[inline(never)]
    fn install_hooks(s: &mut App, tx: &mut Tx) {
        MODULE.set(Some(PinnedTabsModule {
            vertical: split::vertical,
            vertical_with_nav: split::vertical_with_nav,
            horizontal: split::horizontal,
            group_square: split::group_square,
            group_chevron: split::group_chevron,
        }));
        STATE.set(BridgeState::Ready);
        if DEFERRED.replace(false) {
            repaint(s, tx);
        }
        tx.instant();
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("pinned_tabs")]
        pub(super) async fn load_pinned_tabs_module() -> HookModule {
            HookModule(install_hooks)
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(loader::load_pinned_tabs_module())
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        SPEC.poll(s, tx)
    }

    fn has_request() -> bool {
        matches!(STATE.get(), BridgeState::Requested { .. })
    }

    fn take_requests() -> (bool, bool) {
        match STATE.get() {
            BridgeState::Requested { retry } => {
                STATE.set(BridgeState::Loading);
                (true, retry)
            }
            BridgeState::Idle
            | BridgeState::Loading
            | BridgeState::Failed { .. }
            | BridgeState::Ready => (false, false),
        }
    }

    fn set_loading() {
        if !matches!(
            STATE.get(),
            BridgeState::Ready | BridgeState::Failed { stale: true } | BridgeState::Requested { .. }
        ) {
            STATE.set(BridgeState::Loading);
        }
    }

    fn set_failed(stale: bool) {
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Failed { stale });
        }
    }

    fn reset_on_close() {
        DEFERRED.set(false);
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Idle);
        }
    }

    fn request_load() {
        if CLOSED.get() {
            return;
        }
        match STATE.get() {
            BridgeState::Idle => {
                DEFERRED.set(true);
                STATE.set(BridgeState::Requested { retry: false });
                SPEC.wake();
            }
            BridgeState::Requested { .. }
            | BridgeState::Loading
            | BridgeState::Failed { .. } => {
                DEFERRED.set(true);
            }
            BridgeState::Ready => {}
        }
    }

    fn request_retry(s: &mut App, tx: &mut Tx) {
        if CLOSED.get() || !matches!(STATE.get(), BridgeState::Failed { stale: false }) {
            return;
        }
        DEFERRED.set(true);
        STATE.set(BridgeState::Requested { retry: true });
        repaint(s, tx);
        SPEC.wake();
    }

    fn loaded() -> Option<PinnedTabsModule> {
        if let Some(module) = MODULE.get() {
            return Some(module);
        }
        request_load();
        None
    }

    fn retry_button(p: &Pal, stale: bool) -> El {
        let label = if stale { t!("rune.plugins.reload") } else { t!("common.retry") };
        row()
            .key("pinned-area-action")
            .role("button")
            .label_static(label)
            .h(20.0)
            .px(6.0)
            .center()
            .radius(4.0)
            .hover(p.hover)
            .press(p.pressed)
            .focus_inset(p)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                if stale {
                    reload_or_toast(s, SURFACE_NAME);
                    return;
                }
                request_retry(s, tx);
            })
            .child(text(label).font(UI).color(p.text))
    }

    fn placeholder_vertical(p: &Pal, divider: bool) -> El {
        let base = row()
            .key("pinned-area-status")
            .w_full()
            .h(28.0)
            .px(8.0)
            .center_y()
            .gap(8.0)
            .radius(6.0)
            .fill(p.layer1)
            .box_shadow(Pal::ring_in(p.border_muted))
            .child(text(t!("sidebar.recent.pinned")).key("title").font(UI).color(p.muted));
        let bar = if let BridgeState::Failed { stale } = STATE.get() {
            base.child(spacer()).child(retry_button(p, stale))
        } else {
            let loading = t!("common.loading");
            base.role("status")
                .label_static(loading)
                .child(text(loading).key("status").font(UI).color(p.faint))
        };
        let mut area = col()
            .key("pinned-area")
            .role("group")
            .label_static(t!("sidebar.recent.pinned"))
            .w_full()
            .child(bar);
        if !divider {
            area = area.pb(super::super::section_head::GROUP_GAP);
        }
        area
    }

    fn placeholder_horizontal(p: &Pal) -> El {
        let sep = |key: &'static str| {
            el().key(key).mx(4.0).w(1.0).h(16.0).fill(p.border_muted).a11y_hidden()
        };
        let chip = if let BridgeState::Failed { stale } = STATE.get() {
            row()
                .key("pinned-area-status")
                .h(28.0)
                .pl(8.0)
                .pr(4.0)
                .center_y()
                .gap(4.0)
                .radius(6.0)
                .fill(p.layer1)
                .box_shadow(Pal::ring_in(p.border_muted))
                .child(text(t!("sidebar.recent.pinned")).key("title").font(UI).color(p.muted))
                .child(retry_button(p, stale))
        } else {
            let loading = t!("common.loading");
            el().key("pinned-area-status")
                .role("status")
                .label_static(loading)
                .size(28.0, 28.0)
                .radius(6.0)
                .fill(p.border_muted.alpha(0.35))
        };
        row()
            .key("pinned-area-horizontal")
            .role("group")
            .label_static(t!("sidebar.recent.pinned"))
            .gap(4.0)
            .center_y()
            .child(sep("pinned-sep-start"))
            .child(chip)
            .child(sep("pinned-sep-end"))
    }

    pub(super) fn setup_waker(s: &mut App, waker: Waker) {
        CLOSED.set(false);
        SPEC.setup_waker(s, waker);
    }

    pub(super) fn on_close(s: &mut App) {
        CLOSED.set(true);
        SPEC.on_close(s);
    }

    pub(super) fn vertical(s: &App, p: &Pal, divider: bool) -> Option<El> {
        match loaded() {
            Some(module) => (module.vertical)(s, p, divider),
            None => Some(placeholder_vertical(p, divider)),
        }
    }

    pub(super) fn vertical_with_nav(s: &App, p: &Pal, divider: bool, nav_order: &[&str]) -> Option<El> {
        match loaded() {
            Some(module) => (module.vertical_with_nav)(s, p, divider, nav_order),
            None => Some(placeholder_vertical(p, divider)),
        }
    }

    pub(super) fn horizontal(s: &App, p: &Pal) -> Option<El> {
        match loaded() {
            Some(module) => (module.horizontal)(s, p),
            None => Some(placeholder_horizontal(p)),
        }
    }

    pub(super) fn group_square(c: PinColor, dark: bool) -> El {
        match loaded() {
            Some(module) => (module.group_square)(c, dark),
            None => el().key("group-square").size(10.0, 10.0).radius(2.0).a11y_hidden(),
        }
    }

    pub(super) fn group_chevron(p: &Pal, open: bool, toggle: &str) -> El {
        match loaded() {
            Some(module) => (module.group_chevron)(p, open, toggle),
            None => el().size(14.0, 14.0).a11y_hidden(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn seed_tabs_scene(s: &mut App, side: bool) {
    use crate::settings::new_navigation::{NavMode, SidebarSort};
    use crate::tabs::pins::PinRef;
    crate::scenes::open_scene(s);
    s.finish_stream();
    s.settings.new_navigation.mode = if side { NavMode::Sessions } else { NavMode::Tabs };
    s.settings.new_navigation.sidebar_sort = SidebarSort::Manual;
    *s.layout = crate::layout_state::Shell::at_rest(s.settings.effective_tab_layout());
    let server = crate::servers::runtime::active(s).clone();
    let ids: Vec<String> = s.sessions.iter().filter(|i| i.parent.is_none()).take(3).map(|i| i.id.to_string()).collect();
    if let Some(first) = ids.first() { pins::update(s, |d| d.pin(PinRef::new(server.clone(), first))); }
    if let Some(second) = ids.get(1) { pins::update(s, |d| d.create_group(PinRef::new(server.clone(), second), "g1".into(), "Focus".into(), PinColor::Blue)); }
    if let Some(third) = ids.get(2) { pins::update(s, |d| d.move_to_group(PinRef::new(server.clone(), third), "g1")); }
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    // Tabs at the side: one loose pinned session + one colored pin group (2 sessions).
    ("tabs-pins-side", |s| seed_tabs_scene(s, true)),
    // Tabs at the top with the horizontal pinned area & group outline.
    ("tabs-pins-top", |s| seed_tabs_scene(s, false)),
]);
