//! Native portion of the device preview (`#63819`, `viewport-layout.ts`, `viewport-handles.tsx`,
//! `bar.css:172-282`). CEF receives the displayed surface's actual window-point bounds; the
//! requested CSS dimensions travel separately in the protocol (`HostMsg::Emulate`).
use super::{App, Dep, El, NodeArgs, col, cx, later, p as pal_of, scope, with_app};
use browser_pane::device::{Device, Profile};
use opencode_plugin_runtime::js::{HostCtx, JsError, JsResult, Val, arg_val, method, record};
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Elevate as _;
use rune::{Cursor, Drag, Phase, Tx, el};

/// Grip gutter around the fixed viewport frame (`--viewport-grip: 14px`).
const GRIP: f32 = 14.0;

pub(super) fn methods(ctx: &mut HostCtx<'_>, obj: Val, id: u64) -> JsResult<()> {
    method(ctx, obj, "Viewport", move |ctx, _| {
        cx::read(Dep::Browser);
        let scope = scope::TabScope::capture(ctx);
        let device = with_app("BrowserTab.Viewport", |app| {
            scope.check_tab(app, id, false).map_err(JsError::runtime)?;
            Ok(app.workspace_panes.browser.host.tab(id).and_then(|t| t.device.clone()))
        })?;
        let Some(d) = device else {
            return Ok(Val::NULL);
        };
        Ok(record(ctx, 5, |o| {
            o.int("width", i64::from(d.width));
            o.int("height", i64::from(d.height));
            if let Some(scale) = d.scale {
                o.num("scale", f64::from(scale));
            }
            o.opt_str("preset", d.preset.as_deref());
            o.str(
                "profile",
                match d.profile {
                    Profile::Phone => "phone",
                    Profile::Tablet => "tablet",
                    Profile::WindowsTablet => "windows_tablet",
                    Profile::Desktop => "desktop",
                },
            );
        }))
    });
    method(ctx, obj, "SetViewport", move |ctx, args| {
        // The channels the browser plugin offers the device toolbar in (`App.Channel` local or
        // dev, which an unnamed channel such as a PR build's maps to).
        if !matches!(
            crate::plugin_host::services::app::channel(),
            opencode_plugin_spec::Channel::Local | opencode_plugin_spec::Channel::Dev
        ) {
            return Err(JsError::runtime("device previews require a development build"));
        }
        let raw = arg_val(args, 0);
        let device = if raw.is_nullish() { None } else { Some(decode(ctx, raw)?) };
        later(ctx, id, "BrowserTab:SetViewport", move |s, id, _| {
            if device.is_none()
                || s.workspace_panes
                    .browser
                    .host
                    .tab(id)
                    .is_some_and(|t| (t.zoom - 1.0).abs() < 0.001)
            {
                s.workspace_panes.browser.host.set_device(id, device);
                if s.workspace_panes.browser.host.tab(id).is_some_and(|t| t.residency().is_hibernated()) {
                    s.wake_browser_tab(id, s.active_browser_tab_id() == Some(id));
                }
            }
        })?;
        Ok(Val::UNDEFINED)
    });
    Ok(())
}

fn decode(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<Device> {
    if !ctx.is_object(obj) {
        return Err(JsError::type_error("viewport must be an object"));
    }
    let get = |ctx: &mut HostCtx<'_>, name: &str| -> Val {
        let k = ctx.key(name);
        ctx.obj_get(obj, k).unwrap_or(Val::UNDEFINED)
    };
    let dimension = |ctx: &mut HostCtx<'_>, axis: &str| -> JsResult<u16> {
        let n = get(ctx, axis)
            .as_f64()
            .ok_or_else(|| JsError::runtime("invalid viewport dimension"))?;
        if !(1.0..=4096.0).contains(&n) || n.fract() != 0.0 {
            return Err(JsError::runtime("invalid viewport dimension"));
        }
        Ok(n as u16)
    };
    let width = dimension(ctx, "width")?;
    let height = dimension(ctx, "height")?;
    let prof_val = get(ctx, "profile");
    let prof_str = ctx
        .as_str(prof_val)
        .ok_or_else(|| JsError::runtime("invalid device profile"))?;
    let profile = match prof_str.as_str() {
        "phone" => Profile::Phone,
        "tablet" => Profile::Tablet,
        "windows_tablet" => Profile::WindowsTablet,
        "desktop" => Profile::Desktop,
        _ => return Err(JsError::runtime("invalid device profile")),
    };
    let scale_val = get(ctx, "scale");
    let scale = if scale_val.is_nullish() {
        None
    } else {
        let s = scale_val
            .as_f64()
            .ok_or_else(|| JsError::runtime("invalid preview scale"))? as f32;
        if ![0.5, 0.75, 1.0, 1.25, 1.5, 2.0].contains(&s) {
            return Err(JsError::runtime("invalid preview scale"));
        }
        Some(s)
    };
    let preset_val = get(ctx, "preset");
    let preset = if preset_val.is_nullish() {
        None
    } else {
        ctx.as_str(preset_val)
    };
    Ok(Device { width, height, scale, profile, preset })
}

#[derive(Clone, Copy)]
enum GripAxis {
    Width,
    Height,
    Corner,
}

pub(super) fn frame(a: &NodeArgs, app: &App, id: u64, surface: El) -> El {
    let device = app.workspace_panes.browser.host.tab(id).and_then(|t| t.device.as_ref());
    let Some(area_w) = a.number("areaWidth").map(|n| n as f32) else {
        return surface;
    };
    let area_h = a.number("areaHeight").unwrap_or(1.0) as f32;
    let p = pal_of(a);
    let zoom = app.effective_zoom();

    let make_grip = |axis: GripAxis,
                     base_device: Device,
                     frame_w: f32,
                     frame_h: f32,
                     scale: f32,
                     centered_w: bool,
                     centered_h: bool| {
        let base = el().role("separator").focusable(true).focus_inset(&p).center();
        let face = match axis {
            GripAxis::Width => base
                .key("browser-device-width-grip")
                .label_static(opencode_i18n::t!("plugin.browser.viewport.resizeWidth"))
                .w(GRIP)
                .h(44.0_f32.min(frame_h))
                .pin(None, Some(((frame_h - 44.0_f32.min(frame_h)) * 0.5).max(0.0)), Some(-GRIP), None)
                .cursor(Cursor::ResizeEw)
                .child(el().w(3.0).h(24.0_f32.min(frame_h * 0.75)).radius(1.5).fill(p.icon_faint)),
            GripAxis::Height => base
                .key("browser-device-height-grip")
                .label_static(opencode_i18n::t!("plugin.browser.viewport.resizeHeight"))
                .w(44.0_f32.min(frame_w))
                .h(GRIP)
                .pin(Some(((frame_w - 44.0_f32.min(frame_w)) * 0.5).max(0.0)), None, None, Some(-GRIP))
                .cursor(Cursor::ResizeNs)
                .child(el().w(24.0_f32.min(frame_w * 0.75)).h(3.0).radius(1.5).fill(p.icon_faint)),
            GripAxis::Corner => base
                .key("browser-device-corner-grip")
                .label_static(opencode_i18n::t!("plugin.browser.viewport.dimensions"))
                .size(GRIP, GRIP)
                .pin(None, None, Some(-GRIP), Some(-GRIP))
                // `nwse-resize`, `nesw-resize` right to left (`packages/gui-plugins/src/browser/bar.css:268-271`).
                .cursor(match opencode_i18n::direction() {
                    opencode_i18n::Direction::Ltr => Cursor::ResizeNwse,
                    opencode_i18n::Direction::Rtl => Cursor::ResizeNesw,
                })
                .child(
                    el().size(7.0, 7.0)
                        .child(el().pin(None, Some(0.0), Some(0.0), Some(0.0)).w(2.0).fill(p.icon_faint))
                        .child(el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(2.0).fill(p.icon_faint)),
                ),
        };
        let drag_start = std::rc::Rc::new(std::cell::Cell::new((base_device.width, base_device.height)));
        face.on_drag(move |s: &mut App, drag: &mut Drag, _: &mut Tx| match drag.phase {
            Phase::Down => {
                drag_start.set((base_device.width, base_device.height));
            }
            Phase::Move | Phase::Up if !drag.cancelled() => {
                let (w0, h0) = drag_start.get();
                let mut next = base_device.clone();
                if matches!(axis, GripAxis::Width | GripAxis::Corner) {
                    let mult = if centered_w { 2.0 } else { 1.0 };
                    next.width = (w0 as f32 + drag.dx / scale * mult).round().clamp(1.0, 4096.0) as u16;
                }
                if matches!(axis, GripAxis::Height | GripAxis::Corner) {
                    let mult = if centered_h { 2.0 } else { 1.0 };
                    next.height = (h0 as f32 + drag.dy / scale * mult).round().clamp(1.0, 4096.0) as u16;
                }
                next.profile = Profile::Desktop;
                next.preset = None;
                s.workspace_panes.browser.host.set_device(id, Some(next));
            }
            _ => (),
        })
    };

    // Responsive mode (`bar.css:195-204` `[data-resizable]`): 14 pt right + bottom gutters with
    // interactive width/height/corner drag handles around the auto-sized viewport.
    let Some(d) = device else {
        let resp_w = (area_w - GRIP).max(1.0);
        let resp_h = (area_h - GRIP).max(1.0);
        let seed = Device {
            width: resp_w.floor().clamp(1.0, 4096.0) as u16,
            height: resp_h.floor().clamp(1.0, 4096.0) as u16,
            scale: None,
            profile: Profile::Desktop,
            preset: None,
        };
        let page = col()
            .key("browser-device-frame")
            .grow(1.0)
            .w_full()
            .min_h(0.0)
            .fill(p.bg_base)
            .child(surface)
            .child(make_grip(GripAxis::Width, seed.clone(), resp_w, resp_h, 1.0, false, false))
            .child(make_grip(GripAxis::Height, seed.clone(), resp_w, resp_h, 1.0, false, false))
            .child(make_grip(GripAxis::Corner, seed, resp_w, resp_h, 1.0, false, false));
        return col()
            .key("browser-device-backdrop")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .pr(GRIP)
            .pb(GRIP)
            .fill(p.layer1)
            .child(page)
            .on_magnify(|_: &mut App, _: rune::MagnifyEvent, tx: &mut rune::Tx| {
                tx.live_only();
                true
            });
    };

    let area = [area_w, area_h];
    let scale = d.fit(area.map(|n| (n - GRIP * 2.0).max(1.0) * zoom));
    let width = (d.width as f32 * scale).ceil() / zoom;
    let height = (d.height as f32 * scale).ceil() / zoom;
    let centered_w = width <= area[0] - GRIP * 2.0;
    let centered_h = height <= area[1] - GRIP * 2.0;

    let page = col()
        .key("browser-device-frame")
        .w(width)
        .h(height)
        .fill(p.bg_base)
        .elevate(p.raised)
        .child(surface)
        .child(make_grip(GripAxis::Width, d.clone(), width, height, scale, centered_w, centered_h))
        .child(make_grip(GripAxis::Height, d.clone(), width, height, scale, centered_w, centered_h))
        .child(make_grip(GripAxis::Corner, d.clone(), width, height, scale, centered_w, centered_h));

    col()
        .key("browser-device-backdrop")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .fill(p.layer1)
        .scroll_xy()
        .child(
            col()
                .min_w(area[0])
                .min_h(area[1])
                .pt(4.0)
                .pr(GRIP)
                .pb(GRIP)
                .pl(GRIP)
                .center()
                .child(page),
        )
        .on_magnify(|_: &mut App, _: rune::MagnifyEvent, tx: &mut rune::Tx| {
            tx.live_only();
            true
        })
}
