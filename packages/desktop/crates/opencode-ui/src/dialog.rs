//! Desktop's four dialog sizes (`overlays/dialog/dialog.css`, `dialog.tsx`; anomalyco/opencode
//! #63432, #64206, #64882, #66339). Every dialog takes one; none sets its own width or height (`scripts/dialog-size.sh`).
//!
//! - `Normal`: 480 wide, 368 tall, for confirmations, sign-ins and small forms.
//! - `Tall`: 480 × 600, for a short form that reveals a list under a choice (`dialog.css:163-180`).
//! - `Large`: 680 × 600, for palettes, pickers and lists.
//! - `XLarge`: 880 × 680, for long documents and settings-like panels.
//!
//! Each clamps to the window. A dialog that fits its content grows up to its size's height; a
//! tall or larger one, or an anchored normal one, keeps its top edge where the full height would
//! put it, so only its bottom edge moves as the content changes.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogSize {
    #[default]
    Normal,
    Tall,
    Large,
    XLarge,
    Fullscreen,
}

impl DialogSize {
    /// `width: min(calc(100vw - 32px), …)`.
    pub fn width(self, win_w: f32) -> f32 {
        let w = match self {
            DialogSize::Normal | DialogSize::Tall => 480.0,
            DialogSize::Large => 680.0,
            DialogSize::XLarge => 880.0,
            DialogSize::Fullscreen => return (win_w - 32.0).max(0.0),
        };
        (win_w - 32.0).min(w).max(0.0)
    }

    /// `--dialog-height`: the fixed height, and the most a fitting dialog grows to.
    pub fn height(self, win_h: f32) -> f32 {
        match self {
            DialogSize::Normal => (win_h - 32.0).min(368.0),
            DialogSize::Tall | DialogSize::Large => (win_h - 96.0).min(600.0),
            DialogSize::XLarge => (win_h - 96.0).min(680.0),
            DialogSize::Fullscreen => win_h - 32.0,
        }
        .max(0.0)
    }

    /// The most a fitting dialog grows to: its height when it keeps its top edge, else the
    /// window less 32 (`max-height: calc(100vh - 32px)`).
    pub fn max_height(self, win_h: f32, anchored: bool) -> f32 {
        if anchored || self != DialogSize::Normal { self.height(win_h) } else { (win_h - 32.0).max(0.0) }
    }

    /// The kept top edge (`margin-top: calc((100vh - var(--dialog-height)) / 2)`).
    pub fn top(self, win_h: f32) -> f32 {
        ((win_h - self.height(win_h)) / 2.0).max(0.0)
    }
}

/// Dialog presence: a small centred scale with its scrim. Rune reduces this to a short
/// opacity fade when Reduce Motion is enabled (no travel or scale).
pub fn transition() -> rune::Transition {
    rune::Transition::scale(0.96).springs(rune::SpringPair::new(rune::Spring::new(0.2, 0.0), rune::Spring::new(0.15, 0.0)))
}

/// The backdrop uses the card's timing without scaling the window-sized scrim.
pub fn scrim_transition() -> rune::Transition {
    rune::Transition::opacity().springs(transition().springs)
}

/// Shared dialog heading: the calibrated medium Inter face.
pub const TITLE: rune::TextStyle = rune::TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
