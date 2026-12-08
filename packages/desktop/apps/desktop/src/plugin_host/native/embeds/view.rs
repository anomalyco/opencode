//! `ui.embed` host node rendering: live isolated browser surface (main window or auxiliary
//! window forwarding) with clean fallback status frame on unsupported / `wasm32` / error states.

#[cfg(not(target_arch = "wasm32"))]
use rune::el;
use rune::{Align, El, col, icon, text};
use rune_psychoscript::NodeArgs;
use rune_theme_opencode::icons as ic;

use super::{EMBEDS, EmbedPhase, UNAVAILABLE_MSG};
#[cfg(not(target_arch = "wasm32"))]
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::native::p;
use crate::view::{UI_MED, UI_SMALL};

/// `ui.embed` host node: renders a plugin-owned isolated web surface inside any panel, dialog,
/// slot, or floating auxiliary window.
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    let embed_id = a
        .string("embed")
        .filter(|s| !s.is_empty())
        .ok_or("ui.embed needs an `embed` id from Embeds:CreateAsync")?
        .to_owned();
    let radius = a.number("radius").map(|n| n.max(0.0) as f32).unwrap_or(0.0);
    let label = a.string("label").map(str::to_owned);
    let plugin = cx::rendering().ok_or("ui.embed draws only in a plugin render")?;
    let dark = a.dark();
    let pal = p(a);
    cx::read(Dep::Embed(plugin.clone(), embed_id.clone()));
    cx::read(Dep::EmbedEngine);
    cx::with_app(|app| {
        let embeds = app.kernel.slots.get(&EMBEDS);
        let Some(entry) = embeds.get_owned(&plugin, &embed_id) else {
            return Ok(fallback_frame(
                &pal,
                &embed_id,
                label.as_deref().unwrap_or("Web Embed"),
                "Embed closed or unavailable.",
                radius,
                pal.bg_base,
            ));
        };
        let bg = entry
            .background_color
            .map(|c| super::bridge::resolve_bg_color(c, dark))
            .unwrap_or(pal.bg_base);
        let heading = label
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (!entry.phase.title().is_empty()).then_some(entry.phase.title()))
            .or_else(|| (!entry.phase.url().is_empty()).then_some(entry.phase.url()))
            .unwrap_or("Web Embed");
        #[cfg(not(target_arch = "wasm32"))]
        {
            let engine_status = app.workspace_panes.browser.host.status();
            let engine_live = app.use_mock_browser()
                || matches!(
                    engine_status,
                    browser_pane::EngineStatus::Unchecked
                        | browser_pane::EngineStatus::Installed
                        | browser_pane::EngineStatus::Connecting
                        | browser_pane::EngineStatus::Ready
                );
            if let Some(tab_id) = entry.phase.tab_id()
                && !matches!(entry.phase, EmbedPhase::Error { .. })
                && engine_live
                && app.workspace_panes.browser.host.tab(tab_id).is_some()
            {
                super::note_embed_drawn(tab_id);
                let surface = if let Some((parent_handle, aux_waker)) = crate::plugin_host::aux_windows::aux_render_context() {
                    // Ensure NativeSurface frame pushes wake the auxiliary window at 120 Hz.
                    if let Some(waker) = aux_waker {
                        let p_wake = parent_handle.clone();
                        p_wake.update_if(move |parent: &mut App, _| {
                            parent.workspace_panes.browser.host.set_tab_aux_waker(tab_id, Some(waker));
                            false
                        });
                    }
                    aux_embed_surface(app, &embed_id, tab_id, parent_handle)
                } else {
                    let panel_sc = app.plugins.panel_scale.get();
                    let scale = if panel_sc > 1.001 { panel_sc } else { crate::windows::view_scale(app) };
                    app.workspace_panes.browser.host
                        .surface_el(
                            format!("plugin-embed-{embed_id}"),
                            tab_id,
                            scale / *app.zoom,
                            *app.zoom,
                            |s: &mut App| &mut s.workspace_panes.browser.host,
                            |s: &mut App, tid: u64| {
                                s.kernel.slots.get_mut(&EMBEDS).focused_embed_tab = Some(tid);
                                s.workspace_panes.browser.host.focus_embed_tab(tid);
                            },
                        )
                        .chain_on_focus_change(move |s: &mut App, focused: bool, _| {
                            let embeds = s.kernel.slots.get_mut(&EMBEDS);
                            if focused {
                                embeds.focused_embed_tab = Some(tab_id);
                            } else if embeds.focused_embed_tab == Some(tab_id) {
                                embeds.focused_embed_tab = None;
                            }
                        })
                };
                let mut frame = col()
                    .key(format!("plugin-embed-wrap-{embed_id}"))
                    .grow(1.0)
                    .min_h(0.0)
                    .w_full()
                    .fill(bg);
                if let Some(lbl) = label {
                    frame = frame.label(lbl);
                }
                if radius > 0.0 {
                    frame = frame.radius(radius).clip_rounded(radius);
                }
                return Ok(frame.child(surface));
            }
            if !engine_live {
                let detail = match &engine_status {
                    browser_pane::EngineStatus::Downloading { .. } => "Downloading browser engine…",
                    browser_pane::EngineStatus::Verifying => "Verifying browser engine…",
                    browser_pane::EngineStatus::NotInstalled => "Browser engine is not installed yet.",
                    browser_pane::EngineStatus::Paused(_) => "Browser engine download paused.",
                    browser_pane::EngineStatus::Failed(_) => "Browser engine failed to start.",
                    _ => UNAVAILABLE_MSG,
                };
                return Ok(fallback_frame(&pal, &embed_id, heading, detail, radius, bg));
            }
        }
        let detail = entry.phase.error().unwrap_or(match entry.phase {
            EmbedPhase::Unavailable { .. } => UNAVAILABLE_MSG,
            EmbedPhase::Closed => "Embed closed.",
            EmbedPhase::Loading { .. } => "Loading embedded surface…",
            _ => "Embedded web surface unavailable.",
        });
        Ok(fallback_frame(&pal, &embed_id, heading, detail, radius, bg))
    })
    .ok_or_else(|| "ui.embed draws only in a render".to_owned())?
}

/// Renders an embedded `NativeSurface` inside a plugin auxiliary window, forwarding layout,
/// pointer, right-click, wheel, keyboard, clipboard paste, and IME focus back to the parent.
#[cfg(not(target_arch = "wasm32"))]
fn aux_embed_surface(
    app: &App,
    embed_id: &str,
    tab_id: u64,
    parent: rune::AppHandle<App>,
) -> El {
    let Some(tab) = app.workspace_panes.browser.host.tab(tab_id) else {
        return el().key(format!("plugin-embed-aux-{embed_id}"));
    };
    let p_layout = parent.clone();
    let p_move = parent.clone();
    let p_hover = parent.clone();
    let p_drag = parent.clone();
    let p_sec = parent.clone();
    let p_wheel = parent.clone();
    let p_key_down = parent.clone();
    let p_key_up = parent;
    el().key(format!("plugin-embed-aux-{embed_id}"))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .w_full()
        .focusable(true)
        .native_surface(&tab.surface, rune::SurfaceFit::Fill)
        .surface_anchor(Align::Start, Align::Start)
        .surface_unscaled(true)
        .on_layout_tx(move |aux: &mut App, [_, _, w, h], tx| {
            let live_scale = crate::plugin_host::aux_windows::aux_live_scale(aux);
            p_layout.update_if(move |parent_app, _| {
                parent_app.workspace_panes.browser.host.embed_resize(tab_id, w, h, live_scale);
                false
            });
            tx.live_only();
        })
        .on_pointer_move_local(move |_: &mut App, pt: rune::PointerEvent, tx| {
            let mods = tx.mods();
            p_move.update_if(move |parent_app, _| {
                parent_app.workspace_panes.browser.host.embed_mouse_move(tab_id, pt.x, pt.y, mods, false);
                false
            });
            tx.live_only();
        })
        .on_hover_change(move |_: &mut App, inside: bool, tx| {
            if !inside {
                let mods = tx.mods();
                p_hover.update_if(move |parent_app, _| {
                    parent_app.workspace_panes.browser.host.embed_mouse_move(tab_id, -1.0, -1.0, mods, true);
                    false
                });
            }
            tx.live_only();
        })
        .on_drag(move |aux: &mut App, d: &mut rune::Drag, tx| {
            let mods = tx.mods();
            let btn = tx.button();
            let (phase, x, y, clicks) = (d.phase, d.x, d.y, d.clicks);
            if phase == rune::Phase::Down {
                crate::plugin_host::aux_windows::set_aux_focused_embed(aux, Some(tab_id));
            }
            p_drag.update_if(move |parent_app, _| {
                let host = &mut parent_app.workspace_panes.browser.host;
                match phase {
                    rune::Phase::Down => {
                        host.focus_embed_tab(tab_id);
                        host.embed_mouse_button(tab_id, x, y, btn, false, clicks, mods);
                    }
                    rune::Phase::Move => host.embed_mouse_move(tab_id, x, y, mods, false),
                    rune::Phase::Up => host.embed_mouse_button(tab_id, x, y, btn, true, clicks, mods),
                }
                false
            });
            tx.live_only();
        })
        .on_secondary_press_local(move |aux: &mut App, pt: rune::PointerEvent, tx| {
            let mods = tx.mods();
            crate::plugin_host::aux_windows::set_aux_focused_embed(aux, Some(tab_id));
            p_sec.update_if(move |parent_app, _| {
                let host = &mut parent_app.workspace_panes.browser.host;
                host.focus_embed_tab(tab_id);
                for up in [false, true] {
                    host.embed_mouse_button(tab_id, pt.x, pt.y, rune::PointerButton::Secondary, up, 1, mods);
                }
                false
            });
            tx.live_only();
        })
        .on_wheel(move |_: &mut App, w: rune::WheelEvent, tx| {
            p_wheel.update_if(move |parent_app, _| {
                parent_app.workspace_panes.browser.host.embed_wheel(tab_id, w.x, w.y, w.dx, w.dy, w.mods);
                false
            });
            tx.live_only();
            true
        })
        .on_key(move |_: &mut App, ev: &rune::KeyEvent, tx| {
            if crate::surfaces::browser::claims_app_shortcut(ev) {
                return false;
            }
            let paste = ev.key == rune::Key::Command('v') && !ev.mods.shift && !ev.mods.alt;
            if paste {
                let p_paste = p_key_down.clone();
                tx.read_clipboard(move |_: &mut App, content, _| {
                    let text = content.text().to_owned();
                    p_paste.update_if(move |parent_app, _| {
                        parent_app.workspace_panes.browser.host.paste_host_clipboard(tab_id, &text);
                        false
                    });
                });
                tx.live_only();
                return true;
            }
            let ev = ev.clone();
            p_key_down.update_if(move |parent_app, _| {
                let _ = parent_app.workspace_panes.browser.host.embed_key(tab_id, &ev, true);
                false
            });
            tx.live_only();
            true
        })
        .on_key_up(move |_: &mut App, ev: &rune::KeyEvent, tx| {
            if crate::surfaces::browser::claims_app_shortcut(ev) {
                return false;
            }
            let ev = ev.clone();
            p_key_up.update_if(move |parent_app, _| {
                let _ = parent_app.workspace_panes.browser.host.embed_key(tab_id, &ev, false);
                false
            });
            tx.live_only();
            true
        })
}

/// Clean fallback status frame when the web embed engine is unavailable, closed, or refused.
fn fallback_frame(pal: &Pal, embed_id: &str, heading: &str, detail: &str, radius: f32, bg: rune::Color) -> El {
    let mut box_el = col()
        .key(format!("plugin-embed-fallback-{embed_id}"))
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .center()
        .padding(20.0)
        .gap(8.0)
        .fill(bg)
        .border(1.0, pal.border)
        .child(icon(&ic::GLOBE, 20.0).color(pal.icon_muted))
        .child(text(heading.to_owned()).font(UI_MED).color(pal.text).truncate())
        .child(
            text(detail.to_owned())
                .font(UI_SMALL)
                .color(pal.muted)
                .wrap()
                .align(Align::Center)
                .max_w(340.0),
        );
    if radius > 0.0 {
        box_el = box_el.radius(radius).clip_rounded(radius);
    }
    box_el
}
