//! Keycap chip helpers backed by [`crate::keycap`] (Compact Square).

use rune::{El, TextStyle};

use crate::keycap::{self, LABEL_MD, Size, Tone};
use crate::palette::Pal;

use super::Bind;

/// Default label style (`11 pt`, `530`, tabular/lining figures).
pub const LABEL: TextStyle = LABEL_MD;

/// A command's chord as Compact Square keycap chips. Empty when unbound on this platform.
pub fn keycaps(p: &Pal, bind: Bind) -> El {
    chips(p, bind.keycaps())
}

/// Neutral resting Compact Square keycap chips (`Size::Md`, `Tone::Row`).
pub fn chips(p: &Pal, caps: Vec<String>) -> El {
    keycap::chord(p, caps, Size::Md, Tone::Row)
}

/// Compact Square keycap chips at a specific [`Size`] and [`Tone`].
pub fn chips_with<I, S>(p: &Pal, caps: I, size: Size, tone: Tone) -> El
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    keycap::chord(p, caps, size, tone)
}
