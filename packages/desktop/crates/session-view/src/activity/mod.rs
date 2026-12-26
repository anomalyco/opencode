//! The timeline as Desktop's New timeline draws it (Settings › Experimental › New timeline,
//! `settings.general.newTimeline`, `session-ui/src/timeline-next`), which is Rune's only
//! timeline: what each call is ([`rules`]), work that runs on as events ([`events`],
//! [`event_row`]), and a group named by what the agent did ([`label`]).

pub mod event_row;
pub mod events;
pub mod label;
pub mod notice_glyph;
pub mod rules;
pub(crate) mod script_notice;
pub(crate) mod shell_event;
pub mod tiles;

use rune::{Color, El, TextStyle, row, text};

use crate::palette::Pal;

pub const BADGE_H: f32 = 20.0;
pub const BADGE_PX: f32 = 5.0;
pub const BADGE_RADIUS: f32 = 4.0;
const TAG: TextStyle = TextStyle::new(11.0, 530.0).lh(16.0).tracking(0.04);

/// Soft borderless ~5.8% dark / ~6.5% light whisper surface tint derived from `p.text`.
pub fn whisper_tint(p: &Pal) -> Color {
    p.text.alpha(if p.dark { 0.058 } else { 0.065 })
}

/// Shared borderless whisper-tint timeline micro-badge (`20 pt` height, `5 pt` inline pad,
/// `4 pt` radius), centered inside its `center_y()` row like `opencode_ui::keycap` and adding a
/// high-contrast edge only when `p.forced`.
#[inline]
pub fn micro_badge(p: &Pal, key: impl Into<String>, fill: Color, forced_ring: Color, child: El) -> El {
    micro_badge_inner(p, key.into(), fill, forced_ring, child)
}

#[inline(never)]
fn micro_badge_inner(p: &Pal, key: String, fill: Color, forced_ring: Color, child: El) -> El {
    let mut b = row()
        .key(key)
        .h(BADGE_H)
        .px(BADGE_PX)
        .center()
        .radius(BADGE_RADIUS)
        .fill(fill)
        .child(child);
    if p.forced {
        b = b.box_shadow(Pal::ring_in(forced_ring));
    }
    b
}

pub(crate) fn tag_width(label: &str) -> f32 {
    rune::text::measure(label, &[], TAG, None).0 + 2.0 * BADGE_PX
}

/// Desktop's `Badge` after a row's words: "Failed", "Exit 1", "Stopped". `danger` in the
/// danger state's colours, else neutral whisper tint.
pub fn tag(p: &Pal, label: &str, danger: bool) -> El {
    let (fill, ring, ink) = if danger {
        (p.danger_bg, p.danger_border, p.danger)
    } else {
        (whisper_tint(p), p.border, p.muted)
    };
    micro_badge_inner(p, ["tag-", label].concat(), fill, ring, text(label).font(TAG).color(ink))
}
