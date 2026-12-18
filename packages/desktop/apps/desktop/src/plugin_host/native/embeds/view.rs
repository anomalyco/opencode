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
    let embed_id = a.string("embed").filter(|s| !s.is_empty()).ok_or("ui.embed needs an `embed` id from Embeds:CreateAsync")?.to_owned();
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
            let heading = label.as_deref().unwrap_or("Web Embed");
            return Ok(fallback_frame(&pal, &embed_id, heading, "Embed closed or unavailable.", radius, pal.bg_base));
        };
        let bg = entry.background_color.map(|c| super::bridge::resolve_bg_color(c, dark)).unwrap_or(pal.bg_base);
        let heading = label
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (!entry.phase.title().is_empty()).then_some(entry.phase.title()))
            .or_else(|| (!entry.phase.url().is_empty()).then_some(entry.phase.url()))
            .unwrap_or("Web Embed");
        #[cfg(not(target_arch = "wasm32"))]
        {
            let engine_status = app.workspace_panes.browser.host.status();
            use browser_pane::EngineStatus as Es;
            let engine_live = app.use_mock_browser() || matches!(engine_status, Es::Unchecked | Es::Installed | Es::Connecting | Es::Ready);
            if let Some(tab_id) = entry.phase.tab_id()
                && !matches!(entry.phase, EmbedPhase::Error { .. })
                && engine_live
                && app.workspace_panes.browser.host.tab(tab_id).is_some()
            {
                super::note_embed_drawn(tab_id);
                let (surface, node_key) = if let Some((parent_handle, aux_waker)) = crate::plugin_host::aux_windows::aux_render_context() {
                    // Ensure NativeSurface frame pushes wake the auxiliary window at 120 Hz.
                    if let Some(waker) = aux_waker {
                        on_parent(&parent_handle, move |host| host.set_tab_aux_waker(tab_id, Some(waker)));
                    }
                    (aux_embed_surface(app, &embed_id, tab_id, parent_handle), None)
                } else {
                    let node_key = match a.get("key") {
                        Some(rune_psychoscript::Prop::String(s)) => Some(s.clone()),
                        Some(rune_psychoscript::Prop::Number(n)) => Some(if *n == 0.0 { "0".to_owned() } else { n.to_string() }),
                        _ => None,
                    };
                    let surface_id = crate::surfaces::browser::view::surface_instance_id(1, &plugin, &embed_id, node_key.as_deref());
                    let panel_sc = rune::Tracked::untracked(&app.plugins).panel_scale.get();
                    let scale = if panel_sc > 1.001 { panel_sc } else { crate::windows::view_scale(app) };
                    let focus = |s: &mut App, tid: u64| {
                        s.kernel.slots.get_mut(&EMBEDS).focused_embed_tab = Some(tid);
                        s.workspace_panes.browser.host.focus_embed_tab(tid);
                    };
                    let (key, zoom) = (["plugin-embed-", embed_id.as_str()].concat(), app.effective_zoom());
                    let surface = app.workspace_panes.browser.host
                        .surface_el(key, surface_id, tab_id, scale / zoom, zoom, |s: &mut App| &mut s.workspace_panes.browser.host, focus)
                        .chain_on_focus_change(move |s: &mut App, focused: bool, _| {
                            let embeds = s.kernel.slots.get_mut(&EMBEDS);
                            if focused {
                                embeds.focused_embed_tab = Some(tab_id);
                            } else if embeds.focused_embed_tab == Some(tab_id) {
                                embeds.focused_embed_tab = None;
                            }
                        });
                    (surface, node_key)
                };
                let mut frame = col().key(["plugin-embed-wrap-", embed_id.as_str()].concat()).grow(1.0).min_h(0.0).w_full().fill(bg);
                if let Some(k) = node_key {
                    frame = frame.key(k);
                }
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
                    Es::Downloading { .. } => "Downloading browser engine…",
                    Es::Verifying => "Verifying browser engine…",
                    Es::NotInstalled => "Browser engine is not installed yet.",
                    Es::Paused(_) => "Browser engine download paused.",
                    Es::Failed(_) => "Browser engine failed to start.",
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

/// Runs `f` on the parent window's browser host (aux windows forward every embed input there).
#[cfg(not(target_arch = "wasm32"))]
fn on_parent(parent: &rune::AppHandle<App>, f: impl FnOnce(&mut browser_pane::BrowserHost) + Send + 'static) {
    parent.update_if(move |parent_app: &mut App, _| {
        f(&mut parent_app.workspace_panes.browser.host);
        false
    });
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// Tab whose `Ctrl+F6` key-down was forwarded from a detached auxiliary window, so releasing
    /// `Ctrl` before `F6` still forwards the matching key-up instead of letting `claims_app_shortcut`
    /// swallow the release.
    static AUX_F6_FORWARDED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Renders an embedded `NativeSurface` inside a plugin auxiliary window, forwarding layout,
/// pointer, right-click, wheel, keyboard, clipboard paste, and IME focus back to the parent.
#[cfg(not(target_arch = "wasm32"))]
fn aux_embed_surface(app: &App, embed_id: &str, tab_id: u64, parent: rune::AppHandle<App>) -> El {
    let Some(tab) = app.workspace_panes.browser.host.tab(tab_id) else {
        return el().key(["plugin-embed-aux-", embed_id].concat());
    };
    let blocked = tab.prompts.has_blocking_modal();
    let host_clipboard = app.workspace_panes.browser.host.uses_host_clipboard();
    let (p_layout, p_move, p_hover, p_drag) = (parent.clone(), parent.clone(), parent.clone(), parent.clone());
    let (p_focus, p_magnify) = (parent.clone(), parent.clone());
    let (p_sec, p_wheel, p_key_down, p_key_up) = (parent.clone(), parent.clone(), parent.clone(), parent);
    tab.surface
        .draw(
            el().key(["plugin-embed-aux-", embed_id].concat())
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .w_full()
                .focusable(true),
        )
        .surface_anchor(Align::Start, Align::Start)
        .surface_unscaled(!tab.surface.is_downscaled())
        .on_layout_tx(move |aux: &mut App, [_, _, w, h], tx| {
            let live_scale = crate::plugin_host::aux_windows::aux_live_scale(aux);
            on_parent(&p_layout, move |host| host.embed_resize(tab_id, w, h, live_scale));
            tx.live_only();
        })
        .on_pointer_move_local(move |_: &mut App, pt: rune::PointerEvent, tx| {
            let mods = tx.mods();
            on_parent(&p_move, move |host| host.embed_mouse_move(tab_id, pt.x, pt.y, mods, false));
            tx.live_only();
        })
        .on_hover_change(move |_: &mut App, inside: bool, tx| {
            if !inside {
                let mods = tx.mods();
                on_parent(&p_hover, move |host| host.embed_mouse_move(tab_id, -1.0, -1.0, mods, true));
            }
            tx.live_only();
        })
        .on_drag(move |aux: &mut App, d: &mut rune::Drag, tx| {
            let (mods, btn, phase, x, y, clicks) = (tx.mods(), tx.button(), d.phase, d.x, d.y, d.clicks);
            if phase == rune::Phase::Down {
                crate::plugin_host::aux_windows::set_aux_focused_embed(aux, Some(tab_id));
            }
            on_parent(&p_drag, move |host| match phase {
                rune::Phase::Down => {
                    host.focus_embed_tab(tab_id);
                    host.embed_mouse_button(tab_id, x, y, btn, false, clicks, mods);
                }
                rune::Phase::Move => host.embed_mouse_move(tab_id, x, y, mods, false),
                rune::Phase::Up => host.embed_mouse_button(tab_id, x, y, btn, true, clicks, mods),
            });
            tx.live_only();
        })
        .on_secondary_press_local(move |aux: &mut App, pt: rune::PointerEvent, tx| {
            let mods = tx.mods();
            crate::plugin_host::aux_windows::set_aux_focused_embed(aux, Some(tab_id));
            on_parent(&p_sec, move |host| {
                host.focus_embed_tab(tab_id);
                for up in [false, true] {
                    host.embed_mouse_button(tab_id, pt.x, pt.y, rune::PointerButton::Secondary, up, 1, mods);
                }
            });
            tx.live_only();
        })
        .on_wheel(move |_: &mut App, w: rune::WheelEvent, tx| {
            on_parent(&p_wheel, move |host| host.embed_wheel(tab_id, w));
            tx.live_only();
            true
        })
        .on_magnify(move |_: &mut App, m: rune::MagnifyEvent, tx| {
            on_parent(&p_magnify, move |host| host.embed_magnify(tab_id, m));
            tx.live_only();
            true
        })
        // Both key-down and key-up precheck `claims_app_shortcut` here because only this detached
        // key handler's `tx` carries the real `key_base`/`physical_key` for layout-aware shortcut
        // matching before forwarding; the parent `update_if` `Tx` lacks the original event context.
        .on_focus_change(move |_: &mut App, focused: bool, tx| {
            if !focused {
                if AUX_F6_FORWARDED.get() == Some(tab_id) {
                    AUX_F6_FORWARDED.set(None);
                }
                on_parent(&p_focus, |host| host.clear_suppressed_keys());
            }
            tx.live_only();
        })
        .on_key(move |s: &mut App, ev: &rune::KeyEvent, tx| {
            let pending = crate::key_sequence::is_pending(s);
            let claimed = crate::surfaces::browser::claims_app_shortcut_for(s, ev, tx);
            let outcome = browser_pane::BrowserHost::predict_embed_key(
                ev,
                true,
                blocked,
                host_clipboard,
                false,
                claimed,
                pending,
            );
            if outcome == browser_pane::EmbedKeyOutcome::Ignored {
                return false;
            }
            if browser_pane::BrowserHost::is_ctrl_f6_passthrough(ev) {
                AUX_F6_FORWARDED.set(Some(tab_id));
            }
            if outcome == browser_pane::EmbedKeyOutcome::PasteHost
                || (ev.key == rune::Key::Command('v') && !ev.mods.shift && !ev.mods.alt)
            {
                let p_paste = p_key_down.clone();
                tx.read_clipboard(move |_: &mut App, content, _| {
                    let text = content.text().to_owned();
                    on_parent(&p_paste, move |host| host.paste_host_clipboard(tab_id, &text));
                });
            } else {
                let ev = ev.clone();
                p_key_down.update_if(move |parent_app: &mut App, tx| {
                    let _ = parent_app.workspace_panes.browser.host.embed_key(tab_id, &ev, true, tx);
                    false
                });
            }
            tx.live_only();
            outcome != browser_pane::EmbedKeyOutcome::Ignored
        })
        .on_key_up(move |s: &mut App, ev: &rune::KeyEvent, tx| {
            let releasing_f6 =
                ev.key == rune::Key::Function(6) && AUX_F6_FORWARDED.get() == Some(tab_id);
            if releasing_f6 {
                AUX_F6_FORWARDED.set(None);
            }
            let pending = crate::key_sequence::is_pending(s);
            let claimed = crate::surfaces::browser::claims_app_shortcut_for(s, ev, tx);
            let outcome = browser_pane::BrowserHost::predict_embed_key(
                ev,
                false,
                blocked,
                host_clipboard,
                releasing_f6,
                claimed,
                pending,
            );
            let handled = outcome != browser_pane::EmbedKeyOutcome::Ignored;
            if handled || releasing_f6 {
                let ev = ev.clone();
                p_key_up.update_if(move |parent_app: &mut App, tx| {
                    let host = &mut parent_app.workspace_panes.browser.host;
                    let _ = host.embed_key(tab_id, &ev, false, tx);
                    false
                });
            }
            if handled {
                tx.live_only();
            }
            handled
        })
}

/// Clean fallback status frame when the web embed engine is unavailable, closed, or refused.
fn fallback_frame(pal: &Pal, embed_id: &str, heading: &str, detail: &str, radius: f32, bg: rune::Color) -> El {
    let mut box_el = col()
        .key(["plugin-embed-fallback-", embed_id].concat())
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
        .child(text(detail.to_owned()).font(UI_SMALL).color(pal.muted).wrap().align(Align::Center).max_w(340.0));
    if radius > 0.0 {
        box_el = box_el.radius(radius).clip_rounded(radius);
    }
    box_el
}
