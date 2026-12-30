//! Top-level shell cached regions (`sidebar`, `home`, `draft`, `automations`, `settings`) and
//! main-column pinning helpers, extracted from `shell/view/mod.rs` to keep the root shell file
//! well under the file-size cap.

use super::safe_area::{Insets, ShellBleed};
use super::*;

/// The sidebar as a region: a keystroke elsewhere builds none of it. Everything it shows is
/// `Tracked` state it reads, but the palette, the chrome, the language (its direction) and the
/// plugins' sidebar items and measured scrollbar gutters, which are shared with its inner regions.
pub(super) fn sidebar_region(s: &App, p: &Pal) -> El {
    let perf_spans = crate::shell::perf::active_span_handle(s);
    crate::shell::perf::spans::record_opt(
        perf_spans.as_ref(),
        crate::shell::perf::spans::VIEW_SIDEBAR,
        Some("view.sidebar"),
        || {
            let inputs = sidebar::region_inputs(s, p);
            rune::region_with("sidebar", inputs, || sidebar(s, p))
        },
    )
}

pub(super) fn pin_to_main(
    s: &App,
    node: El,
    live_resize: bool,
    measured_w: f32,
    sidebar_w: f32,
    top: Option<f32>,
    bottom: f32,
) -> El {
    if sidebar::docked_flight(s) && measured_w > 0.0 {
        let lv = s.kernel.slots.untracked(&sidebar::SIDEBAR_LIVE);
        // The window can resize while the cached sidebar never rebuilds. Seed the
        // outgoing geometry until its layout callback starts all tracks together.
        if sidebar::dock_arming(s) {
            let from = if *s.sidebar_open { 0.0 } else { sidebar_w };
            lv.bottom_dock_w.snap((measured_w - from).max(0.0));
        } else {
            lv.bottom_dock_w.set((measured_w - s.sidebar_shown_w()).max(0.0));
        }
        node.pin(None, top, Some(0.0), Some(bottom)).live_width(lv.bottom_dock_w.smooth(sidebar::SIDEBAR_SPRING))
    } else if live_resize {
        let dock_w = (measured_w - sidebar_w).max(0.0);
        let lv = s.kernel.slots.untracked(&sidebar::SIDEBAR_LIVE);
        lv.bottom_dock_w.snap(dock_w);
        node.pin(None, top, Some(0.0), Some(bottom)).w(dock_w).live_width(&lv.bottom_dock_w)
    } else {
        node.pin(Some(s.sidebar_shown_w()), top, Some(0.0), Some(bottom))
    }
}

/// A plugin's server cover (`PluginServerCover`) over the page's card: its host node still spans
/// `<main>` (the page and the side and bottom panels mounted under it), but it is sized to the
/// card `shell`'s `surface` draws and clipped to its corners, so the window's ground, the 10 pt
/// corners and the raised ring stay visible around it instead of a square `bg_base` slab over
/// them (the desktop's `SessionPanelFrame`).
pub(super) fn cover_frame(cover: El, sb: &ShellBleed, area: &Insets, chrome: WindowChrome) -> El {
    let body = if area.inset_l + area.inset_r + area.inset_b > 0.0 || sb.narrow_bleed_x {
        col().key("plugin-server-cover-safe").w_full().grow(1.0).pl(area.inset_l).pr(area.inset_r).pb(sb.panel_pb).child(cover)
    } else {
        cover
    };
    let card = body
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .ml(sb.panel_inset_x)
        .mr(sb.panel_inset_x)
        .mt((chrome.top() - chrome.main_top()).max(0.0))
        .mb((sb.panel_mb - chrome.foot()).max(0.0));
    let card = if sb.narrow_bleed_x {
        card.corners([10.0, 10.0, 0.0, 0.0]).clip_corners([10.0, 10.0, 0.0, 0.0])
    } else {
        card.radius(10.0).clip_corners([10.0; 4])
    };
    col().key("plugin-server-cover-frame").transition(rune::Transition::none()).child(card)
}

/// Untracked inputs shared across top-level shell panel cached regions.
pub(super) fn shell_region_stamp(p: &Pal) -> impl std::hash::Hash {
    (
        (p.theme, p.generation, p.dark, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        chrome(),
        (
            session_view::scroller::device_scale().to_bits(),
            session_view::style::hover_none(),
            session_view::style::touch_controls(),
        ),
        crate::keymap::overrides::version(),
        (
            crate::servers::version(),
            crate::servers::runtime::version(),
            crate::servers::health::version(),
            crate::servers::runtime::sidecar_stamp(),
        ),
    )
}

pub(super) fn project_servers_stamp() -> impl std::hash::Hash {
    (crate::plugin_host::server_sources::version(), opencode_kit::model::project_sandboxes_version())
}

/// Top-level Home cached region (tracks all `Tracked` / `StateSlots` reads automatically).
pub(super) fn home_region(s: &App, p: &Pal, panel_sz: [f32; 2], win_sz: [f32; 2]) -> El {
    let inputs = (
        home::shared_stamp(s, p),
        [panel_sz[0].to_bits(), panel_sz[1].to_bits(), win_sz[0].to_bits(), win_sz[1].to_bits()],
        s.effective_zoom().to_bits(),
        session_view::scroller::gutter("home") > 0.0,
    );
    rune::region_with("home-region", inputs, || {
        col().key("home-region").grow(1.0).w_full().min_h(0.0).child(home(s, p, panel_sz, win_sz))
    })
}

/// Top-level `Route::Draft` cached region.
pub(super) fn draft_region(s: &App, p: &Pal, panel_sz: (f32, f32)) -> El {
    let inputs = (
        draft::composer_stamp(s, p),
        [panel_sz.0.to_bits(), panel_sz.1.to_bits()],
        crate::plugin_host::ui::slots::slot_surfaces_version(s, opencode_plugin_spec::SlotName::NewSessionComposerAfter),
        crate::plugin_host::ui::slots::slot_surfaces_version(s, opencode_plugin_spec::SlotName::ComposerBefore),
    );
    let page = rune::region_with("draft", inputs, || draft_page(s, p, panel_sz));
    if *s.diag.debug {
        col()
            .key("draft-debug-wrap")
            .paint_order(-1)
            .transition(rune::Transition::none())
            .grow(1.0)
            .w_full()
            .min_h(0.0)
            .child(page)
            .child(status_bar(s, p, None))
    } else {
        page
    }
}

/// Top-level `Route::Automations` cached region.
pub(super) fn automations_region(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
    let inputs = (
        shell_region_stamp(p),
        [panel_sz[0].to_bits(), panel_sz[1].to_bits()],
        session_view::scroller::gutter("auto-failure-output") > 0.0,
    );
    rune::region_with("automations-panel", inputs, || crate::automations::view::page(s, p, panel_sz))
}

/// Inline `Route::Settings` and popped-out Settings window cached region.
pub(super) fn settings_region(s: &App, p: &Pal, settings_sz: (f32, f32)) -> El {
    // Sync thread-local `ROWS_WRAP` / `COMPACT` before checking the cache so multi-window hits
    // (main vs. popped-out Settings) always keep this window's own panel layout width.
    let narrow = settings_sz.0 > 0.0 && settings_sz.0 < 800.0;
    crate::settings::note_panel_width(if narrow { settings_sz.0 - 8.0 } else { 0.0 }, s.layout.narrow.sm());
    let pages = s.kernel.slots.untracked(&crate::settings::SETTINGS_PAGES);
    let active_page = &pages.page;
    // Only General (Updates fallback) and About
    // (display version / GitHub contributors) read updater revision or contributor counts; gating
    // here keeps background updater ticks from invalidating heavy native pages like Models or Shortcuts.
    let updater_rev = matches!(
        active_page,
        crate::settings::pages::Page::General | crate::settings::pages::Page::About
    )
        // Settings › System › Updates also says how far a check someone waits on is.
        .then(|| (crate::updater::revision_untracked(s), crate::updater::progress_revision_untracked(s)));
    let about_others = matches!(active_page, crate::settings::pages::Page::About)
        .then(crate::settings::about_others);
    let shortcuts_ver = matches!(
        active_page,
        crate::settings::pages::Page::Shortcuts | crate::settings::pages::Page::Terminal
    )
        .then(crate::plugin_host::contrib::epoch);
    let active_renderer = matches!(active_page, crate::settings::pages::Page::Appearance)
        .then(|| (s.active_renderer(), s.render_tier(), s.hardware_gpu()));
    let inputs = (
        shell_region_stamp(p),
        [settings_sz.0.to_bits(), settings_sz.1.to_bits()],
        crate::speech::listening(s),
        (updater_rev, about_others, shortcuts_ver, active_renderer, project_servers_stamp()),
        crate::plugin_host::ui::view::settings_surfaces_version(s),
        s.kernel.slots.version(&crate::settings::SETTINGS_SPLIT),
        [
            "settings",
            "settings-nav-groups",
            "settings-about-notices",
            "settings-theme-picker-scroll",
            "settings-results-scroll",
        ]
        .map(|k| opencode_ui::scroller::gutter(k) > 0.0),
    );
    rune::region_with("settings-page", inputs, || crate::settings::render_page_lazy(s, p, settings_sz))
}

/// Key of the currently active visible main tab for `panel-body`'s `aria-labelledby`.
pub(super) fn active_main_tab_key(s: &App) -> Option<String> {
    if s.settings_open() || s.narrow() {
        return None;
    }
    let side = s.shows_sidebar();
    if side
        && ((!*s.sidebar_open && !s.peek_state().open())
            || s.nav_surface() != crate::tabs::actions::NavSurface::Tabs)
    {
        return None;
    }
    if let Route::Session { server, id } = &*s.route {
        let root = s.root_of(id);
        if crate::tabs::pins::is_visible_pin(s, server, root) {
            let prefix = if side { "pin-" } else { "pin-h-" };
            return Some(format!("{prefix}{}\0{root}", server.as_str()));
        }
    }
    let uid = s.current_tab_str()?;
    if side {
        crate::tabs::sections::is_tab_visible(s, uid).then(|| format!("sec-tab-{uid}"))
    } else {
        Some(format!("t-{uid}/pill"))
    }
}