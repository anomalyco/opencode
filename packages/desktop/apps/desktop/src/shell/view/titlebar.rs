//! The titlebar row (`titlebar.tsx`): Desktop's `titlebar-v2` header across the window's top.
//! Top tabs put the app menu (off macOS), Search sessions, Automations, Settings, the tab strip and `+` in it;
//! side tabs and the inbox, on Windows, only the app menu and the sidebar toggle. Its gaps, the
//! bands above and below the controls and the stretch after `+` move the window, double-click
//! to maximize it and, on Windows, right-click for the window menu.

use rune_kit::shell::{TabOrientation, TabOverflow, WindowTitlebar};

pub(super) mod band;
#[cfg(target_os = "linux")]
pub(super) mod controls;

use super::*;
use crate::layout_state::TabLayout;
use opencode_i18n::t;

/// The tab strip's key, whose width at the last layout the tabs share.
const STRIP: &str = "tab-strip";

/// Floor step (pt) for overflowing strip widths so most 1 pt resize ticks relayout without rebuilding.
const STRIP_BUCKET_PT: f32 = 8.0;

/// The width Desktop keeps for the traffic lights before top tabs (`macTrafficLightsBaseWidth`).
const LIGHTS_W: f32 = 74.0;

/// Matched-flight ids for the controls that move between the titlebar and the sidebar.
pub(crate) const NAV_HOME: &str = "shell-nav-home";
pub(crate) const NAV_SEARCH: &str = "shell-nav-search";
pub(crate) const NAV_NEW: &str = "shell-nav-new";
pub(crate) const NAV_AUTOMATIONS: &str = "shell-nav-automations";

/// Memoized narrow titlebar tabs trigger while the tabs drawer is closed, keyed on active tab
/// identity/title/status/avatar, Home state, visible tab count, palette, readability, scale, touch, and locale.
fn narrow_tabs_trigger(s: &App, p: &Pal) -> El {
    use crate::narrow::NarrowHost as _;
    use std::hash::{DefaultHasher, Hash, Hasher};

    if s.narrow_state().tabs.is_open() {
        return crate::narrow::tabs::trigger(s, p);
    }
    let _ = &*s.appearance_state.icons;
    let current = s.current_tab();
    let home = current.is_none() && s.home_shown();
    let count = s.tab_count();
    let mut h = DefaultHasher::new();
    (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        opencode_ui::scroller::device_scale().to_bits(),
        opencode_ui::style::touch_controls(),
        (
            rune::Tracked::id(&s.appearance_state.icons),
            rune::Tracked::version(&s.appearance_state.icons),
        ),
        count,
        current.as_deref(),
        home,
    )
        .hash(&mut h);
    if let Some(t) = current.as_deref().and_then(|uid| s.tab(uid)) {
        let face = super::tab_strip::face(s, t);
        let status = if t.is_draft() { s.tab_status(&t.id) } else { s.tab_status_of(t) };
        (
            t.is_draft(),
            face.title.as_str(),
            status,
            face.dir,
            face.project.map(|pr| {
                (
                    pr.id.as_str(),
                    pr.name.as_str(),
                    pr.directory.as_str(),
                    pr.icon.url.as_str(),
                    pr.icon.override_url.as_str(),
                    pr.icon.color.as_str(),
                )
            }),
        )
            .hash(&mut h);
    }
    rune::memo("narrow-tabs-trigger", h.finish(), || crate::narrow::tabs::trigger(s, p))
}

/// The row, where this layout and platform keep one.
pub(super) fn titlebar(s: &App, p: &Pal, cx: &mut Cx<App>) -> Option<El> {
    let chrome = chrome();
    if chrome.row_h == 0.0 {
        return None;
    }
    let insets = cx.chrome_insets();
    let top = chrome.layout == TabLayout::Horizontal;
    #[cfg(target_os = "linux")]
    let linux_trailing = (chrome.caption_row && !cx.is_full_screen())
        .then(|| controls::render(p, cx.is_maximized()));
    let bar = WindowTitlebar::from_insets(insets)
        .key("titlebar")
        .height(chrome.row_h)
        .top_padding(chrome.row_pad)
        .leading_padding(leading_pad(top, chrome.caption_row, insets.leading, s.effective_zoom_for(cx.system_text_scale())))
        .fill(p.bg_deep)
        // Right to left the row runs from the caption buttons, which stay on the right
        // (`titlebar.tsx:192`), as the traffic lights stay on the left.
        .direction(ui_direction());
    // Desktop's app menu is Windows' and Linux's (`windows-menu.tsx`); a browser has none.
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    let bar = bar.leading(crate::app_menu::button(s, p).motion(GLIDE));
    // A narrow window's row holds one trigger for the tabs' drawer, `px-2` (`titlebar.tsx:755`),
    // and the titlebar items' row 6 after it (`gap-1.5`).
    if chrome.narrow {
        let items = crate::plugin_host::titlebar_items(s, p);
        let trigger = narrow_tabs_trigger(s, p);
        let mut built = bar.trailing_padding(if items.is_some() { 8.0 } else { 8.0 + 6.0 }).tabs(trigger);
        if let Some(items) = items {
            built = built.trailing(items);
        }
        #[cfg(target_os = "linux")]
        if let Some(ctrl) = linux_trailing {
            built = built.trailing_padding(0.0).trailing(ctrl);
        }
        // Along the foot, its controls sit in the row's top 36, 8 clear of the window's edge.
        if chrome.bottom {
            let row = built
                .key("titlebar-foot")
                .height(chrome.row_h - 8.0)
                .top_padding(0.0)
                .build(&crate::palette::kit(p))
                .window_drag_thresholded();
            return Some(col().key("titlebar").w_full().h(chrome.row_h).child(row));
        }
        return Some(built.build(&crate::palette::kit(p)).role("group").window_drag_thresholded());
    }
    if !top {
        // Stationary titlebar toggle swaps immediately (`packages/app/src/shell/titlebar/titlebar.tsx:810`).
        let open = *s.sidebar_open;
        let toggle = if open {
            // When the sidebar is open, `toggle_button` draws no unread badge and never depends on
            // the routed session; memoizing it pauses tracked reads so `toggle_button`'s
            // `current_tab()` never poisons `"titlebar"` with `&*s.route` on Side Tabs / Inbox switches.
            let toggle_ver = (
                (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
                opencode_i18n::locale().id(),
                crate::keymap::overrides::version(),
            );
            rune::memo("sidebar-toggle", toggle_ver, || toggle_button(s, p, true, false))
        } else {
            toggle_button(s, p, false, false)
        };
        let mut built = bar.leading(toggle);
        if let Some(items) = crate::plugin_host::titlebar_items(s, p) {
            let items = match ui_direction() {
                rune::Direction::Rtl => items.ml(12.0),
                _ => items.mr(12.0),
            };
            built = built.trailing(items);
        }
        #[cfg(target_os = "linux")]
        if let Some(ctrl) = linux_trailing {
            built = built.trailing(ctrl);
        }
        return Some(built.build(&crate::palette::kit(p)).role("group").window_drag_thresholded());
    }
    // `-me-0.5`: the first tab's avatar 10 from Search, past the row's gap and the tab's own inset (#63108).
    let settings_open = s.settings_open();
    let route = rune::Tracked::untracked(&s.route);
    let home_open = *route == Route::Home && *s.gestures.home_open && !settings_open;
    let auto_open = *route == Route::Automations && !settings_open;
    let nav_ver = (
        (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        crate::keymap::overrides::version(),
        home_open,
        auto_open,
        s.search_label(),
    );
    let nav = rune::memo("titlebar-nav", nav_ver, || {
        row()
            .gap(2.0)
            .mr(-2.0)
            .center_y()
            .no_window_drag()
            .child(home_button(p, home_open))
            .child(search_button(p, s.search_label()))
            .child(automations_button(p, auto_open))
    });
    let pinned_bar = super::sidebar::pinned_area::horizontal(s, p);
    let (visible_indices, sections) = crate::shell::navigation::tabs::horizontal_strip_indices(s);
    // Floor-quantize overflowing strip widths to 8 pt steps so the budget never exceeds the
    // real width (or crowds `+` / trailing controls) and most resize ticks stay relayout-only;
    // reject negative widths, and keep width 0 as `Some(0.0)` so tabs shrink instead of jumping to full width.
    // A divider takes its point and one more gap of the row.
    let fits = full_strip_w(visible_indices.len()) + sections.breaks.len() as f32 * 7.0;
    let viewport = cx.layout_with(STRIP, move |r| {
        let w = r[2];
        (w.is_finite() && w >= 0.0 && w < fits).then(|| if w >= STRIP_BUCKET_PT { (w / STRIP_BUCKET_PT).floor() * STRIP_BUCKET_PT } else { 0.0 })
    }).flatten();
    let strip = super::tab_strip::tab_strip_filtered(s, p, STRIP, TabOrientation::Horizontal, viewport, Some(new_button(p)), &visible_indices, sections);
    let bar = bar.leading(nav);
    let mut bar = match pinned_bar {
        Some(pins) => bar.leading(pins.no_window_drag()),
        None => bar,
    };
    if let Some(items) = crate::plugin_host::titlebar_items(s, p) {
        let items = match ui_direction() {
            rune::Direction::Rtl => items.ml(12.0),
            _ => items.mr(12.0),
        };
        bar = bar.trailing(items);
    }
    #[cfg(target_os = "linux")]
    if let Some(ctrl) = linux_trailing {
        bar = bar.trailing(ctrl);
    }
    Some(bar.tabs(strip).build(&crate::palette::kit(p)).role("group").window_drag_thresholded())
}

/// Points before the row's first control: `ps-3.5` on Windows, `ps-[sidebar-inset - 2]` beside
/// side tabs (so the menu's glyph lines up with the sidebar's icons), past the traffic lights'
/// 74pt and `pl-2.5` on macOS, and `px-2` elsewhere and in full screen. Linux's row under Rune's
/// own frame (`caption_row`) is Windows'.
fn leading_pad(top: bool, caption_row: bool, lights: f32, zoom: f32) -> f32 {
    match () {
        _ if caption_row && top => 14.0,
        _ if caption_row => INSET_START - 2.0,
        // `WindowTitlebar` already keeps the lights' own width clear; `lights` is in the
        // view's points, the lights' 74 in the window's.
        _ if lights > 0.0 => (LIGHTS_W / zoom - lights).max(0.0) + 10.0,
        _ => 8.0,
    }
}

/// A titlebar icon button (`IconButton` ghost-muted large, `!w-9`): 36 × 28, the hover wash,
/// a press brightening the icon to base ink, and the pressed wash with base ink while `pressed`.
fn nav_button(p: &Pal, key: &str, label: &str, glyph: &'static Icon, pressed: bool) -> El {
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .size(36.0, 28.0)
        .radius(6.0)
        .focus_inset(p)
        .center()
        .hover(if pressed { rune::Color::TRANSPARENT } else { p.hover })
        // `ghost-muted`'s `:active` brightens the icon to `icon-base`; its pressed wash loses to the
        // hover rule, whose `:not([data-expanded])` makes it the more specific, so the hover wash stays.
        .press_color(p.icon)
        .child(icon(glyph, 16.0).color(if pressed { p.icon } else { p.icon_muted }));
    if pressed { b.fill(p.pressed) } else { b }
}

fn automations_button(p: &Pal, open: bool) -> El {
    nav_button(p, "automations", t!("automations.title"), &crate::automations::CLOCK, open)
        .help(t!("automations.title"))
        .matched(NAV_AUTOMATIONS).matched_crop().motion(GLIDE)
        .on_press(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx))
}

fn home_button(p: &Pal, open: bool) -> El {
    let label = t!("home.title");
    nav_button(p, "home", label, &super::sidebar::pinned_area::SESSIONS_STACK, open)
        .help(label).help_keys(crate::keymap::Bind::Home.keycaps())
        .matched(NAV_HOME).matched_crop().motion(GLIDE)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.toggle_home(tx);
        })
}

fn search_button(p: &Pal, label: &'static str) -> El {
    nav_button(p, "search", label, &ic::MAGNIFYING_GLASS, false)
        .help(label).help_keys(crate::keymap::Bind::SessionSearch.keycaps())
        .matched(NAV_SEARCH).matched_crop().motion(GLIDE)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.close_settings();
            s.open_session_search(tx)
        })
}

/// `+` after the last tab (`RecentlyClosedTabsMenu`'s trigger, 28 × 28): a new session tab, and
/// on a right-click the Recently closed menu.
fn new_button(p: &Pal) -> El {
    row()
        .key("new")
        .role("button")
        .label_static(t!("command.session.new"))
        .size(28.0, 28.0)
        .radius(6.0)
        .focus_inset(p)
        .center()
        .hover(p.hover)
        // As `nav_button`: pressed, the icon brightens and the hover wash stays.
        .press_color(p.icon)
        .help(t!("command.session.new")).help_keys(crate::keymap::Bind::TabNew.keycaps())
        .matched(NAV_NEW).matched_crop().motion(GLIDE)
        .preserve_focus_on_press(true)
        .on_press(|s: &mut App, tx: &mut Tx| s.new_session(tx))
        .on_secondary_press(|s: &mut App, press: rune::PointerPress, tx: &mut Tx| crate::recently_closed::open(s, press, tx))
        .child(icon(&ic::PLUS, 16.0).color(p.icon_muted))
}

/// A width at which `tabs` titlebar tabs, the gaps between them and the + after them all fit
/// at their full width: from there up the strip's width changes nothing the view draws. It
/// errs wide (every tab unpinned, a generous gap and +), which only reads the width sooner.
fn full_strip_w(tabs: usize) -> f32 {
    let TabOverflow::ShrinkThenScroll { max_width, .. } = TabOverflow::HORIZONTAL_DEFAULT else { return f32::INFINITY };
    tabs as f32 * (max_width + 8.0) + 96.0
}
