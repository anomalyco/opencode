//! Keep the pre-drag gain across live player updates. At zero the player is
//! muted and its volume holds the level the speaker button should restore.
use std::cell::Cell;
use rune::{El, Icon, Player, Tx};
use rune_kit::{ControlSize, Slider};

use crate::palette::{Pal, kit};

#[derive(Clone, Copy, Default)]
pub enum State {
    #[default]
    Idle,
    Dragging { restore: f32 },
}

impl State {
    fn step(self, volume: f32, value: f32, committed: bool) -> (Self, f32) {
        let restore = match self {
            Self::Idle => volume,
            Self::Dragging { restore } => restore,
        };
        let next = if committed { Self::Idle } else { Self::Dragging { restore } };
        (next, if value > 0.0 { value } else { restore })
    }
}

pub fn set_volume(player: &Player, state: &Cell<State>, value: f32, committed: bool) {
    let (next, gain) = state.get().step(player.volume(), value, committed);
    state.set(next);
    if value <= 0.0 { player.set_muted(true); }
    player.set_volume(gain);
    if value > 0.0 { player.set_muted(false); }
}

pub fn slider<H: 'static>(p: &Pal, player: &Player, change: impl Fn(&mut H, f32, bool, &mut Tx) + 'static) -> El {
    let value = if player.muted() { 0.0 } else { player.volume() };
    // The default slider rail is almost invisible on the audio bar's layer.
    // Match the seek track without changing other controls in the theme.
    let mut style = kit(p).as_ref().clone();
    style.c.layer_03 = p.q.border_strong;
    style.c.bg_accent = super::progress(p, player);
    style.c.knob = style.c.bg_accent;
    Slider::new("media-volume", value)
        .range(0.0..=1.0).step(0.01).keyboard_step(0.05)
        .value_text(format!("{:.0}%", value * 100.0))
        .control_size(ControlSize::Small).width(68.0).hide_label()
        .disabled(player.has_sound() == Some(false))
        .on_change_tx(change)
        .build(&style)
        .label_static(opencode_i18n::t!("rune.video.volume"))
}

pub static SOUND: Icon = Icon {
    name: "media-sound",
    view: 24.0,
    body: r#"<path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77s-2.99-7.86-7-8.77z" fill="currentColor"/>"#,
};
pub static MUTED: Icon = Icon {
    name: "media-muted",
    view: 24.0,
    body: r#"<path d="M16.5 12c0-1.77-1.02-3.29-2.5-4.03v2.21l2.45 2.45c.03-.2.05-.41.05-.63zm2.5 0c0 .94-.2 1.82-.54 2.64l1.51 1.51C20.63 14.91 21 13.5 21 12c0-4.28-2.99-7.86-7-8.77v2.06c2.89.86 5 3.54 5 6.71zM4.27 3L3 4.27 7.73 9H3v6h4l5 5v-6.73l4.25 4.25c-.67.52-1.42.93-2.25 1.18v2.06c1.38-.31 2.63-.95 3.69-1.81L19.73 21 21 19.73l-9-9L4.27 3zM12 4L9.91 6.09 12 8.18V4z" fill="currentColor"/>"#,
};
