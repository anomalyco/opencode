//! A session's title changing under you (the server's rename a few seconds into a turn): the
//! old title blurs out while the new one fades in and the row's width springs (Kit picked the
//! crossfade over swapping at once, t1137).

use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{Color, El, Spring, SpringPair, TextStyle, Transition, text};
use rune_knobs::Knobs;

/// The crossfade spring duration in seconds.
pub const TITLE_SPEED: f32 = 0.35;

/// `title`, keyed under `key`, crossfading when renamed.
pub fn title(_k: &Knobs, key: &str, title: String, font: TextStyle, color: Color) -> El {
    let spring = Spring::new(TITLE_SPEED, 0.0);
    // Keyed by the words, so a new title is a new node: the old one leaves in place while
    // the row's width springs, and the new one comes in over it.
    let tr = Transition::blur_replace().springs(SpringPair::new(spring, Spring::new(spring.duration * 0.8, 0.0)));
    with_stack_key_parts(&[key, ":", title.as_str()], |k| text(title.clone()).key(k)).font(font).color(color).truncate_fade().transition(tr)
}
