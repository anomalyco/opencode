//! `ui.surface`: interactive GPU media/framebuffer surface for live `Images:UpdateRgba` streams
//! (iOS Simulator, VNC, screen capture, custom renderers) with exact logical + content-rect
//! normalized `[0..1]` pointer, scroll, and keyboard events.

use rune::{
    Drag, El, Key, KeyEvent, MediaKey, Modifier, Mods, Phase, PointerButton, PointerEvent, SurfaceFit, Transition, Tx,
    WheelEvent, el,
};
use rune_psychoscript::{Data, NodeArgs, Press, Prop};

use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::images::load::Load;
use crate::plugin_host::services::images::load_src;

/// Resolves a press handler without calling `NodeArgs::press_later` (which eagerly allocates `key`
/// as `Option<Rc<str>>`) when the prop is absent or not a JS function.
#[inline]
pub(super) fn press_if_present(a: &NodeArgs, name: &str) -> Option<Press> {
    if matches!(a.get(name), Some(Prop::Function(_))) { a.press_later(name) } else { None }
}

#[derive(Clone, Copy)]
pub(super) enum FitMode {
    Contain,
    Cover,
    Fill,
}

/// Computes `(nx, ny, inside)` against the fitted image content rect inside a `[w, h]` box.
fn map_content_coords(x: f32, y: f32, w: f32, h: f32, image_size: Option<[u32; 2]>, fit: FitMode) -> (f64, f64, bool) {
    if w <= 0.0 || h <= 0.0 || !x.is_finite() || !y.is_finite() {
        return (0.0, 0.0, false);
    }
    let (ox, oy, dw, dh) = match (fit, image_size) {
        (FitMode::Fill, _) | (_, None) => (0.0, 0.0, w, h),
        (FitMode::Contain, Some([iw, ih])) if iw > 0 && ih > 0 => {
            let (iw, ih) = (iw as f32, ih as f32);
            let scale = (w / iw).min(h / ih);
            let (dw, dh) = (iw * scale, ih * scale);
            ((w - dw) * 0.5, (h - dh) * 0.5, dw, dh)
        }
        (FitMode::Cover, Some([iw, ih])) if iw > 0 && ih > 0 => {
            let (iw, ih) = (iw as f32, ih as f32);
            let scale = (w / iw).max(h / ih);
            let (dw, dh) = (iw * scale, ih * scale);
            ((w - dw) * 0.5, (h - dh) * 0.5, dw, dh)
        }
        _ => (0.0, 0.0, w, h),
    };
    if dw <= 0.0 || dh <= 0.0 {
        return (0.0, 0.0, false);
    }
    let raw_nx = (x - ox) / dw;
    let raw_ny = (y - oy) / dh;
    let inside = (0.0..=1.0).contains(&raw_nx) && (0.0..=1.0).contains(&raw_ny) && (0.0..=w).contains(&x) && (0.0..=h).contains(&y);
    (f64::from(raw_nx.clamp(0.0, 1.0)), f64::from(raw_ny.clamp(0.0, 1.0)), inside)
}

pub(super) fn button_info(button: PointerButton) -> (&'static str, i64) {
    match button {
        PointerButton::Primary => ("left", 1),
        PointerButton::Secondary => ("right", 2),
        PointerButton::Middle => ("middle", 4),
        PointerButton::Back => ("back", 8),
        PointerButton::Forward => ("forward", 16),
        _ => ("other", 32),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pointer_fields(
    kind: &'static str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    image_size: Option<[u32; 2]>,
    fit: FitMode,
    button: &'static str,
    buttons: i64,
    mods: Mods,
) -> Vec<(&'static str, Data)> {
    let (nx, ny, inside) = map_content_coords(x, y, w, h, image_size, fit);
    vec![
        ("kind", Data::String(kind.into())),
        ("x", Data::Number(f64::from(x))),
        ("y", Data::Number(f64::from(y))),
        ("nx", Data::Number(nx)),
        ("ny", Data::Number(ny)),
        ("inside", Data::Bool(inside)),
        ("width", Data::Number(f64::from(w))),
        ("height", Data::Number(f64::from(h))),
        ("button", Data::String(button.into())),
        ("buttons", Data::Integer(buttons)),
        ("shift", Data::Bool(mods.shift)),
        ("ctrl", Data::Bool(mods.ctrl)),
        ("alt", Data::Bool(mods.alt)),
        ("meta", Data::Bool(mods.logo)),
        ("mod", Data::Bool(mods.cmd)),
    ]
}

pub(super) fn scroll_fields(ev: WheelEvent, size: [f32; 2], image_size: Option<[u32; 2]>, fit: FitMode) -> Vec<(&'static str, Data)> {
    let [w, h] = size;
    let (nx, ny, inside) = map_content_coords(ev.x, ev.y, w, h, image_size, fit);
    vec![
        ("kind", Data::String("scroll".into())),
        ("x", Data::Number(f64::from(ev.x))),
        ("y", Data::Number(f64::from(ev.y))),
        ("nx", Data::Number(nx)),
        ("ny", Data::Number(ny)),
        ("inside", Data::Bool(inside)),
        ("width", Data::Number(f64::from(w))),
        ("height", Data::Number(f64::from(h))),
        ("dx", Data::Number(f64::from(ev.dx))),
        ("dy", Data::Number(f64::from(ev.dy))),
        ("precise", Data::Bool(ev.precise)),
        ("shift", Data::Bool(ev.mods.shift)),
        ("ctrl", Data::Bool(ev.mods.ctrl)),
        ("alt", Data::Bool(ev.mods.alt)),
        ("meta", Data::Bool(ev.mods.logo)),
        ("mod", Data::Bool(ev.mods.cmd)),
    ]
}

fn modifier_name(m: Modifier) -> &'static str {
    match m {
        Modifier::ShiftLeft | Modifier::ShiftRight => "Shift",
        Modifier::ControlLeft | Modifier::ControlRight => "Control",
        Modifier::AltLeft | Modifier::AltRight => "Alt",
        Modifier::SuperLeft | Modifier::SuperRight => "Meta",
        Modifier::Fn => "Fn",
        _ => "Unidentified",
    }
}

fn media_key_name(m: MediaKey) -> &'static str {
    match m {
        MediaKey::PlayPause => "MediaPlayPause",
        MediaKey::Play => "MediaPlay",
        MediaKey::Pause => "MediaPause",
        MediaKey::Next => "MediaTrackNext",
        MediaKey::Previous => "MediaTrackPrevious",
        MediaKey::Stop => "MediaStop",
        MediaKey::FastForward => "MediaFastForward",
        MediaKey::Rewind => "MediaRewind",
        _ => "Unidentified",
    }
}

fn key_name_and_text(ev: &KeyEvent) -> (String, Option<String>) {
    match &ev.key {
        Key::Text(t) => (t.clone(), Some(t.clone())),
        Key::Enter => ("Enter".into(), None),
        Key::Backspace => ("Backspace".into(), None),
        Key::Delete => ("Delete".into(), None),
        Key::Left => ("ArrowLeft".into(), None),
        Key::Right => ("ArrowRight".into(), None),
        Key::Up => ("ArrowUp".into(), None),
        Key::Down => ("ArrowDown".into(), None),
        Key::Home => ("Home".into(), None),
        Key::End => ("End".into(), None),
        Key::PageUp => ("PageUp".into(), None),
        Key::PageDown => ("PageDown".into(), None),
        Key::Insert => ("Insert".into(), None),
        Key::PrintScreen => ("PrintScreen".into(), None),
        Key::ScrollLock => ("ScrollLock".into(), None),
        Key::Pause => ("Pause".into(), None),
        Key::Escape => ("Escape".into(), None),
        Key::Tab => ("Tab".into(), None),
        Key::Command(c) => (c.to_string(), None),
        Key::Function(n) => (format!("F{n}"), None),
        Key::ContextMenu => ("ContextMenu".into(), None),
        Key::Modifier { modifier, .. } => (modifier_name(*modifier).into(), None),
        Key::Media(m) => (media_key_name(*m).into(), None),
        _ => ("Unidentified".into(), None),
    }
}

/// Keys that must keep propagating to the host shell (focus traversal, dialog dismiss, and
/// platform shortcuts like Cmd/Ctrl+W/Q/K) so a focused surface never traps keyboard navigation.
fn is_os_quit(ev: &KeyEvent) -> bool {
    let cmd_q = matches!(ev.key, Key::Command('q' | 'Q'))
        || (ev.mods.cmd && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("q")));
    let alt_f4 = ev.mods.alt && matches!(ev.key, Key::Function(4));
    cmd_q || alt_f4
}

fn should_pass_through(ev: &KeyEvent, capture_keys: bool) -> bool {
    if capture_keys {
        return is_os_quit(ev);
    }
    matches!(ev.key, Key::Tab | Key::Escape | Key::Command(_)) || ev.mods.cmd
}

fn key_fields(kind: &'static str, ev: &KeyEvent) -> Vec<(&'static str, Data)> {
    let (key, text) = key_name_and_text(ev);
    let mut fields = vec![
        ("kind", Data::String(kind.into())),
        ("key", Data::String(key)),
        ("shift", Data::Bool(ev.mods.shift)),
        ("ctrl", Data::Bool(ev.mods.ctrl)),
        ("alt", Data::Bool(ev.mods.alt)),
        ("meta", Data::Bool(ev.mods.logo)),
        ("mod", Data::Bool(ev.mods.cmd)),
    ];
    if let Some(t) = text {
        fields.push(("text", Data::String(t)));
    }
    fields
}

/// `ui.surface(props, fallback?)`: renders an `Images` handle (including live `UpdateRgba`
/// surfaces) or `src` with interactive pointer, wheel scroll, and keyboard callbacks.
pub fn node(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        let plugin = cx::rendering().ok_or("ui.surface draws only while a plugin renders")?;
        let id = match (a.number("image"), a.string("src").map(str::to_owned)) {
            (Some(id), _) => Some(id as u32),
            (None, Some(src)) => Some(load_src(app, &plugin, &src)),
            (None, None) => None,
        };

        let (pixels, image_size) = if let Some(id) = id {
            cx::read(Dep::Image(plugin.clone(), id));
            let mut images = app.plugins.shared.images.borrow_mut();
            let state = images.get(&plugin, id);
            if matches!(state, None | Some(Load::Failed(_))) && !a.children.is_empty() {
                let mut fallback = std::mem::take(&mut a.children);
                return Ok(if fallback.len() == 1 { fallback.remove(0) } else { el().children(fallback) });
            }
            (state.and_then(Load::pixels).cloned(), state.and_then(Load::size))
        } else {
            (None, None)
        };

        let fit_mode = match a.string("fit") {
            Some("cover") => FitMode::Cover,
            Some("fill") => FitMode::Fill,
            _ => FitMode::Contain,
        };
        let draw = |pic: El, px: &rune::Pixels| match fit_mode {
            FitMode::Cover => pic.pixels_fit(px, SurfaceFit::Fill),
            FitMode::Fill => pic.pixels(px),
            FitMode::Contain => pic.pixels_fit(px, SurfaceFit::Fit),
        };
        let radius = a.number("radius").unwrap_or(0.0) as f32;
        let placeholder = a.color("placeholder");
        let on_down = press_if_present(a, "onPointerDown");
        let on_move = press_if_present(a, "onPointerMove");
        let on_up = press_if_present(a, "onPointerUp");
        let on_scroll = press_if_present(a, "onScroll");
        let on_key_down = press_if_present(a, "onKeyDown");
        let on_key_up = press_if_present(a, "onKeyUp");
        let explicit_focusable = a.flag("focusable");
        let focusable = explicit_focusable || on_key_down.is_some() || on_key_up.is_some();

        let mut out = el().role("img");
        if let Some(label) = a.string("label") {
            out = out.label(label);
        }
        if radius > 0.0 {
            out = out.radius(radius).clip_rounded(radius);
        }
        if let Some(c) = placeholder {
            out = out.fill(c);
        }
        if let Some(px) = &pixels {
            out = if placeholder.is_some() {
                out.child(draw(el().key("surface-image").w_full().h_full().transition(Transition::none()), px))
            } else {
                draw(out, px)
            };
        }
        if focusable {
            out = out.focusable(true);
        }

        let has_drag = on_down.is_some() || on_up.is_some() || on_move.is_some();
        if has_drag {
            let down_cb = on_down.clone();
            let move_cb = on_move.clone();
            let up_cb = on_up.clone();
            out = out
                .pointer_buttons([
                    PointerButton::Secondary,
                    PointerButton::Middle,
                    PointerButton::Back,
                    PointerButton::Forward,
                ])
                .drag_threshold(0.0)
                .on_drag(move |app: &mut App, d: &mut Drag, tx: &mut Tx| {
                    let (btn, mask) = button_info(tx.button());
                    let mods = tx.mods();
                    match d.phase {
                        Phase::Down => {
                            if let Some(cb) = &down_cb {
                                cb.run(
                                    app,
                                    tx,
                                    pointer_fields("pointer-down", d.x, d.y, d.w, d.h, image_size, fit_mode, btn, mask, mods),
                                );
                            }
                        }
                        Phase::Move => {
                            if let Some(cb) = &move_cb {
                                cb.run(
                                    app,
                                    tx,
                                    pointer_fields("pointer-move", d.x, d.y, d.w, d.h, image_size, fit_mode, btn, mask, mods),
                                );
                            }
                        }
                        Phase::Up => {
                            if let Some(cb) = &up_cb {
                                cb.run(
                                    app,
                                    tx,
                                    pointer_fields("pointer-up", d.x, d.y, d.w, d.h, image_size, fit_mode, btn, 0, mods),
                                );
                            }
                        }
                    }
                });
        }

        if let Some(hover_move) = on_move {
            out = out.on_pointer_move_local(move |app: &mut App, ev: PointerEvent, tx: &mut Tx| {
                // While dragging, `on_drag` already delivers the move with exact button state.
                if has_drag && ev.pressing {
                    tx.live_only();
                    return;
                }
                let mods = tx.mods();
                hover_move.run(
                    app,
                    tx,
                    pointer_fields("pointer-move", ev.x, ev.y, ev.w, ev.h, image_size, fit_mode, "none", 0, mods),
                );
            });
        }

        if let Some(scroll_cb) = on_scroll {
            let drawn = rune::Live::new([0.0_f32; 4]);
            out = out
                .drawn_rect_into(&drawn)
                .on_wheel(move |app: &mut App, ev: WheelEvent, tx: &mut Tx| {
                    let [_, _, w, h] = drawn.get();
                    scroll_cb.run(app, tx, scroll_fields(ev, [w, h], image_size, fit_mode));
                    true
                });
        }

        let capture_keys = a.flag("captureKeys");
        if let Some(key_down) = on_key_down {
            out = out.on_key(move |app: &mut App, ev: &KeyEvent, tx: &mut Tx| {
                if should_pass_through(ev, capture_keys) {
                    return false;
                }
                key_down.run(app, tx, key_fields("key-down", ev));
                true
            });
        }

        if let Some(key_up) = on_key_up {
            out = out.on_key_up(move |app: &mut App, ev: &KeyEvent, tx: &mut Tx| {
                if should_pass_through(ev, capture_keys) {
                    return false;
                }
                key_up.run(app, tx, key_fields("key-up", ev));
                true
            });
        }

        Ok(out)
    })
    .ok_or_else(|| "ui.surface draws only in a window".to_owned())?
}
