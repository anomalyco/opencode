//! Dedicated popped-out Settings window shell (`packages/app/src/shell/shell.tsx`
//! `SettingsWindowShell`, `opencode#67759`): custom drag titlebar on macOS (42 pt, centred label)
//! and Windows / Rune-framed Linux (44 pt, start-aligned label), above the raised Settings surface.

use opencode_i18n::t;
use rune::{Cx, El, TextStyle, col, el, row, text};

use crate::App;
use crate::palette::{Elevate as _, pal};
use super::{chrome, titlebar_height};

/// `settingsMacTitlebarHeight` (`shell.tsx:45`).
const MAC_TITLEBAR_H: f32 = 42.0;

/// Title text: 13 px medium, compact line-height 16 px (`shell.tsx:120`).
const TITLE: TextStyle = TextStyle::new(13.0, 500.0).lh(16.0);

/// Localized OS window title for the popped-out Settings window (`shell.tsx:99`).
pub(crate) fn window_title() -> String {
    [t!("sidebar.settings"), " \u{00b7} OpenCode"].concat()
}

/// Dedicated Settings window layout (`SettingsWindowShell`).
pub(super) fn shell(s: &App, cx: &mut Cx<App>) -> El {
    let p = &pal(s.dark(cx));
    cx.time_scale(crate::knobs::time_scale(s));
    cx.reduced_motion(s.effective_reduced_motion(cx.system_reduced_motion()));
    let zoom = s.effective_zoom_for(cx.system_text_scale()).clamp(0.25, 4.0);
    let mac = cfg!(target_os = "macos");
    let custom_titlebar = mac || chrome().caption_row;
    let titlebar = custom_titlebar.then(|| {
        let label = text(t!("sidebar.settings")).font(TITLE).color(p.muted).truncate();
        if mac {
            row()
                .key("settings-window-titlebar")
                .role("banner")
                .w_full()
                .h(MAC_TITLEBAR_H / zoom)
                .px(96.0)
                .center()
                .fill(p.bg_deep)
                .window_drag_thresholded()
                .child(label)
        } else {
            let h = titlebar_height(zoom) / zoom;
            #[cfg(target_os = "linux")]
            let ctrl = (chrome().caption_row && !cx.is_full_screen())
                .then(|| super::titlebar::controls::render(p, cx.is_maximized()));
            #[cfg(not(target_os = "linux"))]
            let ctrl: Option<El> = None;
            row()
                .key("settings-window-titlebar")
                .role("banner")
                .w_full()
                .h(h)
                .pl(14.0)
                .pr(chrome().caption_w)
                .center_y()
                .fill(p.bg_deep)
                .window_drag_thresholded()
                .child(label)
                .child(el().grow(1.0))
                .children(ctrl)
        }
    });
    let bar_h = if !custom_titlebar {
        0.0
    } else if mac {
        MAC_TITLEBAR_H / zoom
    } else {
        titlebar_height(zoom) / zoom
    };
    let top_inset = if custom_titlebar { 0.0 } else { 8.0 };
    let (bottom, right) = super::resolve_window_slots(s, p, cx, false, top_inset, 0.0, bar_h);
    let settings_sz = cx.layout_size("panel").map_or((0.0, 0.0), |[w, h]| (w, h));
    let panel = col()
        .key("panel")
        .role("main")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .radius(10.0)
        .fill(p.bg_base)
        .elevate(p.raised)
        .clip_soft(0.0)
        .child(super::settings_region(s, p, settings_sz));
    // Same unconditional tree shape as `shell()`: toggling `window.right` or `window.bottom`
    // never moves `window-main` under a new element path or resets scroll positions.
    // `window-main` MUST omit `.w_full()` inside the flex row so `plugin-window-right` fits.
    let body = row()
        .key("window-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(
            col()
                .key("window-main")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h_full()
                .pl(8.0)
                .pt(top_inset)
                .pr(8.0)
                .pb(8.0)
                .child(panel),
        )
        .children(right.elements);
    // Opaque ground comes from `zoom` (`view::app`); translucent plugin themes blend over black here.
    let window = col()
        .key("window-column")
        .w_full()
        .h_full()
        .children(titlebar)
        .child(body)
        .children(bottom.elements);
    if p.bg_deep.a < 1.0 { window.fill(p.bg_deep) } else { window }
}
