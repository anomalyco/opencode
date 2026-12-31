//! Mobile terminal extra-key touch bar (`touch_controls()` only) and explicit [`CtrlLatch`]
//! modifier state machine.
//!
//! Renders a horizontally scrollable `>= 44 pt` key strip at the foot of the narrow terminal
//! view so touchscreens without hardware `Esc`, `Tab`, `Ctrl`, or arrow keys can drive shells,
//! editors, and TUIs without dismissing the OS soft keyboard.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::time::Duration;

use opencode_ui::palette::Pal;
use rune::machine::Effects;
use rune::time::Instant;
use rune::{El, TextStyle, Tx, el, row, text};
use terminal::{GhosttyKey, KeyInput};

use crate::{TerminalSurfaceHost, input, ops};

/// Double-tap window that promotes a one-shot `Ctrl` latch into sticky [`CtrlLatch::Locked`].
pub const CTRL_DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(350);

/// Mono keycap label for word and chord pills (`Esc`, `Tab`, `Ctrl`, `^C`).
const KEY_LABEL: TextStyle = TextStyle::new(13.0, 530.0).mono().lh(20.0).tracking(-0.02);
/// Mono keycap glyph for arrow and punctuation pills (`↑`, `↓`, `←`, `→`, `/`, `-`, `|`, `~`).
const KEY_SYMBOL: TextStyle = TextStyle::new(15.0, 440.0).mono().lh(20.0);

/// Strip outer height: 1 pt top divider + 4 pt top + 44 pt touch target + 4 pt bottom.
const STRIP_H: f32 = 53.0;
const KEY_H: f32 = 44.0;

/// Explicit `Ctrl` modifier latch state machine for the mobile terminal extra-key bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CtrlLatch {
    #[default]
    Off,
    /// Latched for the next keystroke; a second tap within [`CTRL_DOUBLE_TAP_WINDOW`] locks it.
    OneShot { at: Instant },
    /// Sticky `Ctrl` across keystrokes until tapped again, blurred, or switched away.
    Locked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtrlEvent {
    Tap { now: Instant },
    Consume,
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtrlEffect {
    /// Visual latch state (`Off` / `OneShot` / `Locked`) changed; redraw the accessory bar.
    Changed,
}

impl CtrlLatch {
    /// Whether `Ctrl` is currently latched (`OneShot` or `Locked`).
    #[inline]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Whether `Ctrl` is locked across multiple keystrokes.
    #[inline]
    pub const fn is_locked(self) -> bool {
        matches!(self, Self::Locked)
    }

    /// Discriminant tag for view/cache hashing (excludes `OneShot`'s `Instant` timestamp).
    #[inline]
    pub const fn visual_tag(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::OneShot { .. } => 1,
            Self::Locked => 2,
        }
    }

    pub fn step(&mut self, event: CtrlEvent) -> Effects<CtrlEffect> {
        let before = self.visual_tag();
        *self = match (*self, event) {
            (Self::Off, CtrlEvent::Tap { now }) => Self::OneShot { at: now },
            (Self::OneShot { at }, CtrlEvent::Tap { now })
                if now.saturating_duration_since(at) <= CTRL_DOUBLE_TAP_WINDOW =>
            {
                Self::Locked
            }
            (Self::OneShot { .. } | Self::Locked, CtrlEvent::Tap { .. }) => Self::Off,
            (Self::OneShot { .. }, CtrlEvent::Consume) => Self::Off,
            (Self::Locked, CtrlEvent::Consume) => Self::Locked,
            (Self::Off, CtrlEvent::Consume) => Self::Off,
            (_, CtrlEvent::Reset) => Self::Off,
        };
        if self.visual_tag() != before {
            Effects::one(CtrlEffect::Changed)
        } else {
            Effects::none()
        }
    }
}

/// Whether the mobile extra-key bar is currently active (`touch_controls()` and live narrow
/// terminal view), so rotating narrow->wide or switching touch->mouse never leaves a hidden
/// `Ctrl` latch active.
#[inline]
pub(crate) fn is_bar_active(host: &dyn TerminalSurfaceHost) -> bool {
    opencode_ui::style::touch_controls() && host.narrow_terminal_active()
}

/// Resets [`CtrlLatch`] to [`CtrlLatch::Off`] if active, returning `true` when state changed.
pub(crate) fn reset_ctrl_latch(host: &mut dyn TerminalSurfaceHost) -> bool {
    if !host.terminal_untracked().ctrl_latch.is_active() {
        return false;
    }
    let mut changed = false;
    for effect in host.terminal_mut().ctrl_latch.step(CtrlEvent::Reset) {
        match effect {
            CtrlEffect::Changed => changed = true,
        }
    }
    changed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TouchKey {
    Esc,
    Tab,
    CtrlC,
    Up,
    Down,
    Left,
    Right,
    Slash,
    Minus,
    Pipe,
    Tilde,
}

impl TouchKey {
    const fn key_id(self) -> &'static str {
        match self {
            Self::Esc => "touch-key-esc",
            Self::Tab => "touch-key-tab",
            Self::CtrlC => "touch-key-ctrl-c",
            Self::Up => "touch-key-up",
            Self::Down => "touch-key-down",
            Self::Left => "touch-key-left",
            Self::Right => "touch-key-right",
            Self::Slash => "touch-key-slash",
            Self::Minus => "touch-key-minus",
            Self::Pipe => "touch-key-pipe",
            Self::Tilde => "touch-key-tilde",
        }
    }

    const fn display(self) -> &'static str {
        match self {
            Self::Esc => "Esc",
            Self::Tab => "Tab",
            Self::CtrlC => "^C",
            Self::Up => "↑",
            Self::Down => "↓",
            Self::Left => "←",
            Self::Right => "→",
            Self::Slash => "/",
            Self::Minus => "-",
            Self::Pipe => "|",
            Self::Tilde => "~",
        }
    }

    const fn a11y_label(self) -> &'static str {
        match self {
            Self::Esc => "Escape",
            Self::Tab => "Tab",
            Self::CtrlC => "Ctrl+C",
            Self::Up => "Up arrow",
            Self::Down => "Down arrow",
            Self::Left => "Left arrow",
            Self::Right => "Right arrow",
            Self::Slash => "Slash",
            Self::Minus => "Hyphen",
            Self::Pipe => "Pipe",
            Self::Tilde => "Tilde",
        }
    }

    const fn is_word(self) -> bool {
        matches!(self, Self::Esc | Self::Tab | Self::CtrlC)
    }

    fn to_key_input(self, ctrl: bool) -> KeyInput {
        match self {
            Self::Esc => KeyInput {
                unshifted_codepoint: Some(0x1b),
                ..KeyInput::press(GhosttyKey::Escape)
            },
            Self::Tab => KeyInput {
                ctrl,
                unshifted_codepoint: Some('\t' as u32),
                ..KeyInput::press(GhosttyKey::Tab)
            },
            Self::CtrlC => KeyInput {
                ctrl: true,
                unshifted_codepoint: Some('c' as u32),
                ..KeyInput::press(GhosttyKey::C)
            },
            Self::Up => KeyInput {
                ctrl,
                ..KeyInput::press(GhosttyKey::ArrowUp)
            },
            Self::Down => KeyInput {
                ctrl,
                ..KeyInput::press(GhosttyKey::ArrowDown)
            },
            Self::Left => KeyInput {
                ctrl,
                ..KeyInput::press(GhosttyKey::ArrowLeft)
            },
            Self::Right => KeyInput {
                ctrl,
                ..KeyInput::press(GhosttyKey::ArrowRight)
            },
            Self::Slash => KeyInput {
                ctrl,
                text: (!ctrl).then(|| "/".to_owned()),
                unshifted_codepoint: Some('/' as u32),
                ..KeyInput::press(GhosttyKey::Slash)
            },
            Self::Minus => KeyInput {
                ctrl,
                text: (!ctrl).then(|| "-".to_owned()),
                unshifted_codepoint: Some('-' as u32),
                ..KeyInput::press(GhosttyKey::Minus)
            },
            Self::Pipe => KeyInput {
                shift: !ctrl,
                ctrl,
                text: (!ctrl).then(|| "|".to_owned()),
                unshifted_codepoint: Some('\\' as u32),
                ..KeyInput::press(GhosttyKey::Backslash)
            },
            Self::Tilde => KeyInput {
                shift: !ctrl,
                ctrl,
                text: (!ctrl).then(|| "~".to_owned()),
                unshifted_codepoint: Some('`' as u32),
                ..KeyInput::press(GhosttyKey::Backquote)
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TouchItem {
    Key(TouchKey),
    Ctrl,
}

const ITEMS: [TouchItem; 12] = [
    TouchItem::Key(TouchKey::Esc),
    TouchItem::Key(TouchKey::Tab),
    TouchItem::Ctrl,
    TouchItem::Key(TouchKey::CtrlC),
    TouchItem::Key(TouchKey::Up),
    TouchItem::Key(TouchKey::Down),
    TouchItem::Key(TouchKey::Left),
    TouchItem::Key(TouchKey::Right),
    TouchItem::Key(TouchKey::Slash),
    TouchItem::Key(TouchKey::Minus),
    TouchItem::Key(TouchKey::Pipe),
    TouchItem::Key(TouchKey::Tilde),
];

fn tap_ctrl(host: &mut dyn TerminalSurfaceHost, tx: &mut Tx) {
    tx.instant();
    if !host.allows_terminal_input() || !is_bar_active(host) {
        let _ = reset_ctrl_latch(host);
        return;
    }
    let now = Instant::now();
    drop(host.terminal_mut().ctrl_latch.step(CtrlEvent::Tap { now }));
}

pub(crate) fn send_key_core(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tab_id: &str,
    key: KeyInput,
) -> Option<bool> {
    let echo = key.text.clone();
    let tab = ops::terminal_tab_untracked(host, wk, tab_id)?;
    tab.session.interact();
    input::reset_view(&tab.session);
    tab.session.send_key(key);
    if let Some(txt) = echo.as_deref()
        && let Some(st) = tab.backend.fixture_stream()
    {
        st.feed(txt.as_bytes());
    }
    Some(!tab.session.is_attached() || tab.session.wants_reattach())
}

fn press_key(
    host: &mut dyn TerminalSurfaceHost,
    wk: &str,
    tab_id: &str,
    key: TouchKey,
    tx: &mut Tx,
) {
    tx.instant();
    if !host.allows_terminal_input() || !is_bar_active(host) {
        let _ = reset_ctrl_latch(host);
        return;
    }
    let ctrl = host.terminal_untracked().ctrl_latch.is_active();
    let ki = key.to_key_input(ctrl);
    #[cfg(target_arch = "wasm32")]
    let Some(mut needs_wake) = crate::split_bridge::core_ops::touch_send_key(host, wk, tab_id, ki) else {
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    let Some(mut needs_wake) = send_key_core(host, wk, tab_id, ki) else {
        return;
    };
    host.speech_terminal_key(wk, tab_id);
    let now = host.clock();
    if ctrl {
        let pane = host.terminal_mut();
        drop(pane.ctrl_latch.step(CtrlEvent::Consume));
        pane.reset_blink(now);
    } else {
        let pane = host.terminal_untracked();
        needs_wake |= !pane.cursor_lit(now);
        pane.reset_blink_untracked(now);
    }
    if needs_wake {
        #[cfg(target_arch = "wasm32")]
        crate::split_bridge::core_ops::wake_terminal(host);
        #[cfg(not(target_arch = "wasm32"))]
        ops::terminal_waker(host)();
    }
}

/// Horizontally scrollable `>= 44 pt` extra-key bar for the narrow mobile terminal view.
pub fn bar<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, wk: &str, tab_id: &str) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        crate::split_bridge::touch_keys_bar(s, p, wk, tab_id)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        bar_impl(s, p, wk, tab_id)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn bar_any<H: 'static>(host: &dyn Any, p: &Pal, wk: &str, tab_id: &str) -> El {
    bar_with_wiring(
        crate::split_bridge::core_ops::ctrl_latch(host),
        p,
        wk,
        tab_id,
        |pill| {
            pill.on_press(|s: &mut H, tx: &mut Tx| {
                crate::split_bridge::core_ops::with_host_mut(s, |h| tap_ctrl(h, tx));
            })
        },
        |pill, wk, tid, key| {
            pill.on_press(move |s: &mut H, tx: &mut Tx| {
                crate::split_bridge::core_ops::with_host_mut(s, |h| press_key(h, &wk, &tid, key, tx));
            })
        },
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn bar_impl<H: TerminalSurfaceHost + 'static>(s: &H, p: &Pal, wk: &str, tab_id: &str) -> El {
    bar_with_wiring(
        s.terminal().ctrl_latch,
        p,
        wk,
        tab_id,
        |pill| pill.on_press(|s: &mut H, tx: &mut Tx| tap_ctrl(s, tx)),
        |pill, wk, tid, key| {
            pill.on_press(move |s: &mut H, tx: &mut Tx| press_key(s, &wk, &tid, key, tx))
        },
    )
}

fn bar_with_wiring(
    latch: CtrlLatch,
    p: &Pal,
    wk: &str,
    tab_id: &str,
    wire_ctrl: fn(El) -> El,
    wire_key: fn(El, String, String, TouchKey) -> El,
) -> El {
    let keys = ITEMS.iter().fold(
        row()
            .key("narrow-terminal-touch-keys-scroll")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .px(8.0)
            .gap(6.0)
            .center_y()
            .preserve_focus_on_press(true)
            .scroll_x(),
        |strip, &item| match item {
            TouchItem::Ctrl => strip.child(wire_ctrl(ctrl_pill_shell(p, latch))),
            TouchItem::Key(key) => {
                strip.child(wire_key(key_pill_shell(p, key), wk.to_owned(), tab_id.to_owned(), key))
            }
        },
    );
    strip_shell(p, keys)
}

fn strip_shell(p: &Pal, keys: El) -> El {
    row()
        .key("narrow-terminal-touch-keys")
        .role("toolbar")
        .label_static("Terminal keys")
        .w_full()
        .h(STRIP_H)
        .min_h(STRIP_H)
        .pt(1.0)
        .center_y()
        .fill(p.bg_base)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.border)
        .preserve_focus_on_press(true)
        .child(keys)
}

fn key_pill_shell(p: &Pal, key: TouchKey) -> El {
    let word = key.is_word();
    let style = if word { KEY_LABEL } else { KEY_SYMBOL };
    let px = if word { 12.0 } else { 10.0 };
    row()
        .key(key.key_id())
        .role("button")
        .label_static(key.a11y_label())
        .h(KEY_H)
        .min_h(KEY_H)
        .min_w(KEY_H)
        .px(px)
        .center()
        .radius(8.0)
        .fill(p.layer1)
        .border(if p.forced { 1.0 } else { 0.5 }, p.border)
        .hover(p.hover)
        .press(p.pressed)
        .preserve_focus_on_press(true)
        .child(text(key.display()).font(style).color(p.text))
}

fn ctrl_pill_shell(p: &Pal, latch: CtrlLatch) -> El {
    let (a11y, fill, border_w, border_c, hover, press, ink) = match latch {
        CtrlLatch::Off => (
            "Control",
            p.layer1,
            if p.forced { 1.0 } else { 0.5 },
            p.border,
            p.hover,
            p.pressed,
            p.text,
        ),
        CtrlLatch::OneShot { .. } => {
            let tint = if p.dark { 0.18 } else { 0.14 };
            (
                "Control latched",
                p.accent.alpha(tint),
                1.0,
                p.accent,
                p.accent.alpha(tint + 0.06),
                p.accent.alpha(tint + 0.12),
                p.accent,
            )
        }
        CtrlLatch::Locked => {
            // Use the filled-control accent instead of the text accent (pastel in dark mode).
            // Light-mode `contrast_hover`/`contrast_pressed` are white overlays that drop white ink
            // on `bg_accent` below 4.5:1 (including under `prefers-contrast: more`, where `p.forced`
            // is true while normal theme colours stay), so darken with `hover`/`pressed` in light mode.
            let (hover, press) = if p.dark {
                (p.v2.contrast_hover, p.v2.contrast_pressed)
            } else {
                (p.hover, p.pressed)
            };
            (
                "Control locked",
                p.bg_accent,
                1.0,
                if p.forced { p.text } else { p.bg_accent },
                hover,
                press,
                if p.forced { p.q.contrast_text } else { p.on_fill },
            )
        }
    };
    let lock_dot = latch.is_locked().then(|| {
        el().key("ctrl-lock-dot")
            .size(4.0, 4.0)
            .radius(2.0)
            .fill(ink)
            .a11y_hidden()
    });
    row()
        .key("touch-key-ctrl")
        .role("button")
        .label_static(a11y)
        .checked(latch.is_active())
        .h(KEY_H)
        .min_h(KEY_H)
        .min_w(KEY_H)
        .px(12.0)
        .gap(5.0)
        .center()
        .radius(8.0)
        .fill(fill)
        .border(border_w, border_c)
        .hover(hover)
        .press(press)
        .preserve_focus_on_press(true)
        .child(text("Ctrl").font(KEY_LABEL).color(ink))
        .children(lock_dot)
}
