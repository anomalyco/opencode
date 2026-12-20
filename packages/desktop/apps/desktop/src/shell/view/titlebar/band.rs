//! Cached `"titlebar"` band region wrapper extracted from `shell/view/mod.rs`.

use rune::{Cx, El, el};

use crate::App;
use crate::layout_state::TabLayout;
use crate::palette::Pal;
use super::super::chrome::chrome;
use super::super::tab_strip;

/// Builds the pinned `"titlebar-band"` wrapping the cached `"titlebar"` region.
///
/// The titlebar rebuilds only when what it shows changed: the `Tracked` state it reads (the tabs,
/// the route when showing top/narrow/closed-sidebar tabs, menus, drag), and what isn't tracked as
/// explicit inputs (palette, chrome, locale, zoom, and tear-out / tab-hint / plugin surface state).
///
/// Skips `open_tabs_sessions_stamp` (and top-tabs-only stamps) whenever
/// `!top && !chrome_now.narrow && *s.sidebar_open`, where the titlebar renders only the app menu
/// and the open-sidebar toggle.
pub(in crate::shell::view) fn titlebar_band(
    s: &App,
    p: &Pal,
    cx: &mut Cx<App>,
    inset_l: f32,
    inset_r: f32,
) -> Option<El> {
    let chrome_now = chrome();
    if chrome_now.row_h <= 0.0 {
        return None;
    }
    let insets = cx.chrome_insets();
    let top = chrome_now.layout == TabLayout::Horizontal;
    let sidebar_open = *s.sidebar_open;
    let horizontal = top || chrome_now.narrow;
    let show_tabs_stamp = horizontal || !sidebar_open;
    let persistent_items = !horizontal && crate::plugin_host::ui::slots::pills::has_persistent_titlebar_items(s);
    let show_titlebar_items = horizontal || persistent_items;
    let include_pins = top && !chrome_now.narrow;
    #[cfg(target_os = "linux")]
    let linux_ctrl_stamp = chrome_now.caption_row.then(|| {
        (cx.is_maximized(), cx.is_full_screen())
    });
    #[cfg(not(target_os = "linux"))]
    let linux_ctrl_stamp = ();
    let bar_inputs = (
        (p.theme, p.generation, p.dark),
        chrome_now,
        linux_ctrl_stamp,
        [
            insets.leading.to_bits(),
            insets.trailing.to_bits(),
            insets.height.to_bits(),
            insets.top.to_bits(),
        ],
        (
            opencode_i18n::locale().id(),
            s.effective_zoom_for(cx.system_text_scale()).to_bits(),
            sidebar_open,
            top.then(|| s.can_tear()),
            top.then(|| crate::tab_hints::shown(s)),
        ),
        (
            show_tabs_stamp.then(|| tab_strip::open_tabs_sessions_stamp(s, include_pins)),
            show_tabs_stamp.then(|| s.browser_heard_stamp()),
            top.then(|| super::super::sidebar::pins::draft_stamp(s)),
            show_titlebar_items.then(|| crate::plugin_host::titlebar_surfaces_version(s, true)),
            show_titlebar_items.then(|| crate::plugin_host::ui::tooltip::slot_version_any(s, &["titlebar:"])),
            (!horizontal).then(crate::keymap::overrides::version),
        ),
    );
    let bar = rune::region_with("titlebar", bar_inputs, || {
        super::titlebar(s, p, cx).unwrap_or_else(el)
    });
    // Settings › Bottom navigation moves a narrow window's row to its foot (`order-last`).
    let band = el()
        .key("titlebar-band")
        .role("banner")
        .h(chrome_now.row_h)
        .pl(inset_l)
        .pr(inset_r)
        .transition(rune::Transition::none())
        .child(bar);
    Some(if chrome_now.bottom {
        band.pin(Some(0.0), None, Some(0.0), Some(0.0))
    } else {
        band.pin(Some(0.0), Some(0.0), Some(0.0), None)
    })
}