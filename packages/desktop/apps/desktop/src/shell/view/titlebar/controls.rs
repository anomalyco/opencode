//! Borderless Linux own-frame window controls (minimize, maximize/restore, close)
//! rendered inside the single titlebar row with zero resting background fill.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use rune::{Color, El, LineCap, Shape, Tx, canvas, el, row};

use crate::App;

const BTN_W: f32 = 34.0;
const BTN_H: f32 = 28.0;
const BTN_RADIUS: f32 = 6.0;
const GAP: f32 = 2.0;
const PAD_END: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Minimize,
    Maximize,
    Close,
}

/// Renders the borderless minimize, maximize/restore, and close buttons.
pub(in crate::shell::view) fn render(p: &Pal, maximized: bool) -> El {
    row()
        .key("linux-window-controls")
        .dir(rune::Direction::Ltr)
        .gap(GAP)
        .pr(PAD_END)
        .center_y()
        .no_window_drag()
        .child(button(p, Action::Minimize, maximized))
        .child(button(p, Action::Maximize, maximized))
        .child(button(p, Action::Close, maximized))
}

fn button(p: &Pal, action: Action, maximized: bool) -> El {
    let (key, label, hover_bg, press_bg) = match action {
        Action::Minimize => ("win-min", t!("desktop.menu.minimize"), p.hover, p.pressed),
        Action::Maximize => ("win-max", t!("desktop.menu.maximize"), p.hover, p.pressed),
        Action::Close => (
            "win-close",
            t!("common.close"),
            Color::srgba_u8(0xE8, 0x11, 0x23, 0xE6),
            Color::srgba_u8(0xC5, 0x0F, 0x1F, 0xF2),
        ),
    };
    let ink = p.icon_muted;
    let mut b = row()
        .key(key)
        .role("button")
        .label_static(label)
        .size(BTN_W, BTN_H)
        .radius(BTN_RADIUS)
        .focus_inset(p)
        .center()
        .no_window_drag()
        .hover(hover_bg)
        .press(press_bg);
    if action == Action::Close {
        b = b.hover_group().child(
            el().size(10.0, 10.0)
                .a11y_hidden()
                .child(
                    canvas(glyph(action, maximized, ink))
                        .absolute(0.0, 0.0)
                        .size(10.0, 10.0)
                        .group_opacity(1.0, 0.0),
                )
                .child(
                    canvas(glyph(action, maximized, Color::WHITE))
                        .absolute(0.0, 0.0)
                        .size(10.0, 10.0)
                        .group_opacity(0.0, 1.0),
                ),
        );
    } else {
        b = b.child(canvas(glyph(action, maximized, ink)).size(10.0, 10.0).a11y_hidden());
    }
    match action {
        Action::Minimize => b.on_press(|_: &mut App, tx: &mut Tx| tx.minimize()),
        Action::Maximize => b.on_press(|_: &mut App, tx: &mut Tx| tx.toggle_maximized()),
        Action::Close => b.on_press(|_: &mut App, tx: &mut Tx| tx.close_window()),
    }
}

fn glyph(action: Action, maximized: bool, ink: Color) -> Shape {
    let s = 1.1;
    match action {
        Action::Minimize => Shape::new().line([0.5, 5.0], [9.5, 5.0], s, LineCap::Round, ink),
        Action::Maximize if maximized => Shape::new()
            .line([1.0, 2.8], [7.2, 2.8], s, LineCap::Round, ink)
            .line([7.2, 2.8], [7.2, 9.0], s, LineCap::Round, ink)
            .line([7.2, 9.0], [1.0, 9.0], s, LineCap::Round, ink)
            .line([1.0, 9.0], [1.0, 2.8], s, LineCap::Round, ink)
            .line([2.8, 2.8], [2.8, 1.0], s, LineCap::Round, ink)
            .line([2.8, 1.0], [9.0, 1.0], s, LineCap::Round, ink)
            .line([9.0, 1.0], [9.0, 7.2], s, LineCap::Round, ink)
            .line([9.0, 7.2], [7.2, 7.2], s, LineCap::Round, ink),
        Action::Maximize => Shape::new()
            .line([1.0, 1.0], [9.0, 1.0], s, LineCap::Round, ink)
            .line([9.0, 1.0], [9.0, 9.0], s, LineCap::Round, ink)
            .line([9.0, 9.0], [1.0, 9.0], s, LineCap::Round, ink)
            .line([1.0, 9.0], [1.0, 1.0], s, LineCap::Round, ink),
        Action::Close => Shape::new()
            .line([1.2, 1.2], [8.8, 8.8], s, LineCap::Round, ink)
            .line([8.8, 1.2], [1.2, 8.8], s, LineCap::Round, ink),
    }
}
