//! A menu button's press, as Kobalte's `Menu.Trigger` takes it (`@kobalte/core` menu trigger):
//! [`El::press_on_down`] runs its press handler as a primary mouse button goes down and swallows
//! that press's release, while keys, screen readers and taps still run it on the click. Kobalte's
//! items select on the pointer's release from any press origin (`allowsDifferentPressOrigin`), so
//! this machine keeps only whether a mouse press opened the menu, to pick the row under a release
//! away from the trigger.

use rune::{Color, Drag, El, Phase, PointerButton, Tx, el, icon};
use rune_theme_opencode::icons as ic;

use crate::focus::FocusExt;
use crate::palette::Pal;

use super::PopupHost;

/// Whether a held mouse press opened `anchor`'s drawn menu, so a release off the trigger picks the
/// row under it (`allowsDifferentPressOrigin`).
#[derive(Debug, Default, PartialEq, Eq)]
pub enum Press {
    #[default]
    Idle,
    /// A primary mouse press on the closed trigger opened `anchor`'s menu.
    Down { anchor: String },
}

pub enum Event<'a> {
    /// A primary mouse button went down on a closed trigger.
    Down { anchor: &'a str },
    /// The button came up; `on_trigger`: over the trigger.
    Up { on_trigger: bool },
    /// The press was cancelled (the window lost the pointer, a system dialog took capture): it
    /// chooses nothing and the menu stays as it is.
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// The press recorded `anchor`; its `on_press` (`El::press_on_down`) commits the open menu in
    /// the same frame.
    Armed,
    /// The release landed off the trigger: choose the menu row under it if `anchor` is still open.
    PickUnder { anchor: String },
    Nothing,
}

pub fn step(state: &mut Press, event: Event<'_>) -> Effect {
    match event {
        Event::Down { anchor } => {
            *state = Press::Down { anchor: anchor.to_owned() };
            Effect::Armed
        }
        Event::Up { on_trigger: true } | Event::Cancel => {
            *state = Press::Idle;
            Effect::Nothing
        }
        Event::Up { on_trigger: false } => match std::mem::take(state) {
            Press::Down { anchor } => Effect::PickUnder { anchor },
            Press::Idle => Effect::Nothing,
        },
    }
}

/// Square `⋯` ("More options") face: `label` names its menu for assistive technology, `open`
/// lights it while its menu is open, and `size` is its box (20, 24 or 32).
#[inline]
pub fn dots_menu_button_face(p: &Pal, anchor: &str, label: impl Into<String>, size: f32, open: bool) -> El {
    dots_menu_button_face_inner(p, anchor, label.into(), size, open)
}

#[inline(never)]
fn dots_menu_button_face_inner(p: &Pal, anchor: &str, label: String, size: f32, open: bool) -> El {
    el()
        .key(anchor.to_owned())
        .role("button")
        .label(label)
        .expanded(open)
        .size(size, size)
        .center()
        .radius(if size > 24.0 { 6.0 } else { 4.0 })
        .focus_default(p)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { p.pressed } else { p.hover })
        .press(p.pressed)
        .child(icon(&ic::OUTLINE_DOTS, 16.0).color(p.icon_muted))
}

/// Square `⋯` ("More options") popup menu trigger (`size × size`), anchored at its own key.
#[inline]
pub fn dots_menu_button<S: PopupHost + 'static>(
    p: &Pal, anchor: impl Into<String>, label: impl Into<String>, size: f32, open: bool, on_open: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let anchor = anchor.into();
    let base = dots_menu_button_base::<S>(p, &anchor, label.into(), size, open);
    attach_menu_press(base, anchor, on_open)
}

#[inline(never)]
fn dots_menu_button_base<S: PopupHost + 'static>(p: &Pal, anchor: &str, label: String, size: f32, open: bool) -> El {
    menu_button_drag::<S>(dots_menu_button_face_inner(p, anchor, label, size, open), anchor)
}

/// `el` as the menu button anchoring menus at `anchor` (its key): `open` builds and opens the
/// menu ([`super::open`]), as its `on_press` did.
#[inline]
pub fn menu_button<S: PopupHost + 'static>(el: El, anchor: impl Into<String>, open: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    menu_button_inner(el, anchor.into(), open)
}

#[inline]
fn menu_button_inner<S: PopupHost + 'static>(el: El, anchor: String, open: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    let el = menu_button_drag::<S>(el, &anchor);
    attach_menu_press(el, anchor, open)
}

#[inline]
fn attach_menu_press<S: PopupHost + 'static>(el: El, anchor: String, open: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    el.on_press(move |s: &mut S, tx: &mut Tx| {
        if !dismiss_if_open(s, &anchor, tx) {
            open(s, tx);
        }
    })
}

#[inline(never)]
fn dismiss_if_open<S: PopupHost + 'static>(s: &mut S, anchor: &str, tx: &mut Tx) -> bool {
    if !tx.by_keys() && s.popup().open_at(anchor) {
        super::dismiss(s, tx);
        true
    } else {
        false
    }
}

mod ops {
    use rune::Tx;

    use super::{Effect, Event, PopupHost, Press, step};

    pub(super) trait TriggerOps: 'static {
        fn open_at(&self, anchor: &str) -> bool;
        fn press_is_idle(&self) -> bool;
        fn step_press(&mut self, event: Event<'_>) -> Effect;
        fn pick_at(&mut self, at: [f32; 2], tx: &mut Tx) -> bool;
    }

    const _: Option<&dyn TriggerOps> = None;

    impl<S: PopupHost + 'static> TriggerOps for S {
        fn open_at(&self, anchor: &str) -> bool {
            self.popup().open_at(anchor)
        }
        fn press_is_idle(&self) -> bool {
            matches!(self.popup().press, Press::Idle)
        }
        fn step_press(&mut self, event: Event<'_>) -> Effect {
            step(&mut self.popup_mut().press, event)
        }
        fn pick_at(&mut self, at: [f32; 2], tx: &mut Tx) -> bool {
            super::super::state::pick_at(self, at, tx)
        }
    }
}

#[inline(never)]
fn on_menu_drag(s: &mut dyn ops::TriggerOps, pressed: &str, d: &mut Drag, tx: &mut Tx) {
    let event = match d.phase {
        Phase::Down
            if super::PRESS_ON_DOWN
                && tx.button() == PointerButton::Primary
                && !crate::style::touch_controls()
                && !s.open_at(pressed) =>
        {
            Event::Down { anchor: pressed }
        }
        Phase::Up if d.cancelled() => Event::Cancel,
        Phase::Up => Event::Up { on_trigger: (0.0..=d.w).contains(&d.x) && (0.0..=d.h).contains(&d.y) },
        _ => return tx.live_only(),
    };
    if s.press_is_idle() && !matches!(event, Event::Down { .. }) {
        return tx.live_only();
    }
    let at = d.window_point();
    match s.step_press(event) {
        Effect::Armed => {}
        Effect::PickUnder { anchor } => {
            if !s.open_at(&anchor) || !s.pick_at(at, tx) {
                tx.live_only();
            }
        }
        Effect::Nothing => tx.live_only(),
    }
}

#[inline(never)]
fn menu_button_el(el: El) -> El {
    let el = el.has_popup(rune::HasPopup::Menu);
    if super::PRESS_ON_DOWN { el.press_on_down() } else { el }
}

#[inline(never)]
fn menu_button_drag<S: PopupHost + 'static>(el: El, anchor: &str) -> El {
    let pressed = anchor.to_owned();
    menu_button_el(el).on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| on_menu_drag(s, &pressed, d, tx))
}

/// [`menu_button`] as a builder step: `.menu_button(key, open)` where a trigger had `.on_press(open)`.
pub trait MenuButton {
    fn menu_button<S: PopupHost + 'static>(self, anchor: impl Into<String>, open: impl Fn(&mut S, &mut Tx) + 'static) -> El;
}

impl MenuButton for El {
    #[inline]
    fn menu_button<S: PopupHost + 'static>(self, anchor: impl Into<String>, open: impl Fn(&mut S, &mut Tx) + 'static) -> El {
        menu_button_inner(self, anchor.into(), open)
    }
}
